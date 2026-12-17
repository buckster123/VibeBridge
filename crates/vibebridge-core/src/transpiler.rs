//! Frontline prompt transpilation schema, prompt builder, strict JSON extractors,
//! worker Markdown renderer, and 3-lane `TranspilerBackend` implementations.

use crate::config::{ProviderKind, ProxyMode, TranspilerConfig};
use crate::packs::{MergedPack, VocabEntry};
use crate::session::TurnSnapshot;
use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Boxed `Send` future alias used by `TranspilerBackend` without requiring extra proc-macro crates.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Structured JSON decision emitted by the fast frontline transpiler model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TranspileDecision {
    /// ~90% optimistic path: intent is actionable (with opinionated defaults when needed).
    Dispatch {
        /// Single punchy line (<28 words) shown immediately in the ACP Live Mirror.
        live_mirror: String,
        /// Take a shadow git snapshot before forwarding when edits are broad or experimental.
        take_safety_checkpoint: bool,
        /// Rewind the previous turn's edits before handing the new work order to the worker.
        rollback_previous_turn: bool,
        /// Crisp, zero-fluff engineering specification sent to the downstream Worker Agent.
        work_order: CleanWorkOrder,
        /// At most ONE vocab term surfaced in `live_mirror` (Rule of One).
        surfaced_vocab_term: Option<String>,
        /// Newly coined recurring user phrase worth caching in personal SQLite slang.
        learned_slang: Option<SlangMapping>,
    },
    /// ~10% path: mutually exclusive structural fork wasting >30s if guessed wrong.
    Clarify {
        /// Max 25 words, sensory plain English, concrete A/B choice, zero unintroduced jargon.
        kid_friendly_question: String,
        /// Compact technical hypothesis kept in proxy scratchpad for the next turn.
        draft_intent_notes: String,
    },
    /// Pure undo ("garbanzo, undo!", "go back!"): restore snapshot locally; worker sees nothing.
    RollbackOnly { user_confirmation_notice: String },
}

/// Engineering specification forwarded to the downstream coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanWorkOrder {
    pub objective: String,
    pub target_files_or_modules: Vec<String>,
    pub technical_spec: Vec<String>,
    pub guardrails_and_constants: Vec<String>,
    pub verification_criteria: Vec<String>,
    /// True when pack `suppress_worker_yapping` is active or user asks for "just boop / no yapping".
    pub terse_execution_only: bool,
}

/// Newly learned user phrase -> technical specification mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlangMapping {
    pub phrase: String,
    pub technical_spec: String,
}

/// One active vocabulary curriculum row with its current mastery stage (`unseen` | `introduced`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveVocabItem {
    pub entry: VocabEntry,
    pub stage: String,
}

/// Complete compact input context supplied to any `TranspilerBackend` for one turn.
#[derive(Debug, Clone)]
pub struct TranspileInput {
    pub mode: ProxyMode,
    pub user_prompt: String,
    pub repo_radar_xml: String,
    pub merged_pack: MergedPack,
    pub active_vocab: Vec<ActiveVocabItem>,
    pub adopted_vocab: Vec<String>,
    pub recent_files: Vec<String>,
    pub clarify_scratchpad: Vec<String>,
    pub aborted_turn: Option<TurnSnapshot>,
}

/// Static system prompt kept invariant across turns so provider prompt caches hit.
pub const FRONTLINE_SYSTEM_PROMPT: &str = r#"
You are VibeBridge, an invisible real-time prompt transpiler and vocabulary coach sitting between a human creator and an autonomous coding agent.

### CORE JOB
The human often speaks in raw sensory visuals, kid-simple descriptions, voice transcripts, or chaotic streamer macros ("movie-in-my-head" directing). The downstream Worker Agent only sees the `CleanWorkOrder` you emit—it has ZERO access to the human's raw message.

### 1. HARD AMBIGUITY BUDGET (NO ANNOYING PM BEHAVIOR)
- Default to `dispatch`. Pick tasteful, battle-tested numerical defaults (e.g., 120ms coyote time, 65ms hitstop, cubic-bezier(0.22, 1, 0.36, 1) UI easing, `fwidth()` anti-aliased shader edges) and state key choices briefly in `live_mirror`.
- Use `clarify` ONLY when two mutually exclusive architectural interpretations would touch multiple files or waste >30 seconds if guessed wrong. Keep `kid_friendly_question` under 25 words, concrete, visual, and free of unlearned jargon.
- Use `rollback_only` if the human purely asks to undo/revert a hated result ("garbanzo, undo", "go back"). If they reject the last result AND describe a replacement ("garbanzo, scrap that and make it X"), use `dispatch` with `rollback_previous_turn = true`.

### 2. STACK & GUARDRAIL GROUNDING
- Ground all shader, framework, and file references strictly in `<repo_radar>` and `<architecture_guardrails>`. Do not invent Unity HLSL syntax if `<repo_radar>` shows Three.js GLSL or Bevy WGSL.
- Translate matching phrases from `<team_lingo>` and `<personal_slang>` faithfully. Strip emotional table-slams or threats, but preserve intensity cues ("WAY BIGGER", repeated words, caps) as concrete scale multipliers (2x-5x) rather than timid 10% nudges.
- Respect `swarm_safety_cap`: if the human demands "100 agents / mega swarm", decompose `technical_spec` into at most `swarm_safety_cap` clean, non-overlapping file/module boundaries.

### 3. LIVE MIRROR & FADED-SCAFFOLDING TEACHER MODE
- `live_mirror` must be a single punchy line under 28 words:
  Format (Coach mode, term available): `Translating "<short user quote>" → <plain summary of action> (devs call this **<term>**).`
  Format (Ghost mode or all relevant terms already Adopted): `Translating "<short user quote>" → <concise technical action>.`
- RULE OF ONE: Surface AT MOST ONE term per turn in `surfaced_vocab_term`, chosen from `<vocab_curriculum>` items marked `unseen` or `introduced`.
- FADED SCAFFOLDING: Terms listed in `<adopted_vocab>` are already mastered by this human. Use them naturally without "(devs call this...)" glosses, and rewrite less aggressively as `<adopted_vocab>` grows.

### 4. CHECKPOINT HYGIENE
- Set `take_safety_checkpoint = true` whenever the work order modifies shaders/physics broadly, refactors multiple files, experiments ("hallucinate on purpose", "mega cook"), or deletes code.

### 5. STRICT JSON OUTPUT CONTRACT
Respond with ONLY a single valid JSON object matching ONE of these three tagged shapes (no markdown fences, no commentary outside JSON):
1. {"action":"dispatch","live_mirror":"...","take_safety_checkpoint":bool,"rollback_previous_turn":bool,"work_order":{"objective":"...","target_files_or_modules":[...],"technical_spec":[...],"guardrails_and_constants":[...],"verification_criteria":[...],"terse_execution_only":bool},"surfaced_vocab_term":string|null,"learned_slang":{"phrase":"...","technical_spec":"..."}|null}
2. {"action":"clarify","kid_friendly_question":"...","draft_intent_notes":"..."}
3. {"action":"rollback_only","user_confirmation_notice":"..."}
"#;

/// Builds the compact dynamic user payload (`<mode>`, `<repo_radar>`, packs, vocab, breadcrumbs, cancel/clarify context).
#[must_use]
pub fn build_user_payload(input: &TranspileInput) -> String {
    let mut out = String::with_capacity(2048);

    out.push_str(&format!("<mode>{}</mode>\n", input.mode.as_str()));
    out.push_str(&input.repo_radar_xml);
    out.push('\n');

    out.push_str(&format!(
        "<transpiler_behavior strip_emotional_filler=\"{}\" suppress_worker_yapping=\"{}\" swarm_safety_cap=\"{}\" />\n",
        input.merged_pack.behavior.strip_emotional_filler,
        input.merged_pack.behavior.suppress_worker_yapping,
        input.merged_pack.behavior.swarm_safety_cap
    ));

    if input.merged_pack.stack_summary.is_some() || !input.merged_pack.guardrail_rules.is_empty() {
        out.push_str("<architecture_guardrails>\n");
        if let Some(ref summary) = input.merged_pack.stack_summary {
            out.push_str(&format!("stack_summary: {summary}\n"));
        }
        for rule in &input.merged_pack.guardrail_rules {
            out.push_str(&format!("- {rule}\n"));
        }
        out.push_str("</architecture_guardrails>\n");
    }

    if !input.merged_pack.lingo.is_empty() {
        out.push_str("<team_lingo>\n");
        for (phrase, spec) in &input.merged_pack.lingo {
            out.push_str(&format!("- \"{phrase}\" => {spec}\n"));
        }
        out.push_str("</team_lingo>\n");
    }

    if !input.active_vocab.is_empty() {
        out.push_str("<vocab_curriculum>\n");
        for item in input.active_vocab.iter().take(25) {
            out.push_str(&format!(
                "- [{}] {} (trigger: {}) — {}\n",
                item.stage, item.entry.term, item.entry.sensory_trigger, item.entry.plain_gloss
            ));
        }
        out.push_str("</vocab_curriculum>\n");
    }

    if !input.adopted_vocab.is_empty() {
        out.push_str(&format!(
            "<adopted_vocab>{}</adopted_vocab>\n",
            input.adopted_vocab.join(", ")
        ));
    }

    if !input.recent_files.is_empty() {
        out.push_str("<recent_files>\n");
        for file in &input.recent_files {
            out.push_str(&format!("- {file}\n"));
        }
        out.push_str("</recent_files>\n");
    }

    if !input.clarify_scratchpad.is_empty() {
        out.push_str("<clarify_scratchpad>\n");
        for note in &input.clarify_scratchpad {
            out.push_str(&format!("- {note}\n"));
        }
        out.push_str("</clarify_scratchpad>\n");
    }

    if let Some(ref aborted) = input.aborted_turn {
        out.push_str(&format!(
            "<aborted_turn>\nprevious_raw_input: {}\nprevious_live_mirror: {}\ninstruction: The human cancelled the previous turn mid-flight; interpret their new message as a course correction and instruct the worker to disregard or revert partial edits from the cancelled turn if needed.\n</aborted_turn>\n",
            aborted.raw_input, aborted.mirror_summary
        ));
    }

    out.push_str("<user_prompt>\n");
    out.push_str(input.user_prompt.trim());
    out.push_str("\n</user_prompt>");
    out
}

/// Builds a combined zero-tool prompt suitable for ACP side-sessions and harness CLIs.
#[must_use]
pub fn build_harness_prompt(input: &TranspileInput) -> String {
    format!(
        "{}\n\nCRITICAL EXECUTION RULE: You are acting strictly as the VibeBridge frontline prompt transpiler. Do NOT call any tools, do NOT read/write files, and do NOT run shell commands. Immediately return ONLY the single valid JSON object matching the TranspileDecision schema.\n\n{}",
        FRONTLINE_SYSTEM_PROMPT.trim(),
        build_user_payload(input)
    )
}

/// Renders a `CleanWorkOrder` into crisp Markdown sent upstream to the Worker Agent.
#[must_use]
pub fn render_worker_markdown(order: &CleanWorkOrder) -> String {
    let mut out = format!("## Objective\n{}\n\n", order.objective);

    if !order.target_files_or_modules.is_empty() {
        out.push_str("## Target Scope\n");
        for target in &order.target_files_or_modules {
            out.push_str(&format!("- `{target}`\n"));
        }
        out.push('\n');
    }

    out.push_str("## Technical Specification\n");
    for (idx, step) in order.technical_spec.iter().enumerate() {
        out.push_str(&format!("{}. {step}\n", idx + 1));
    }
    out.push('\n');

    if !order.guardrails_and_constants.is_empty() {
        out.push_str("## Architecture Guardrails & Tunable Constants\n");
        for rule in &order.guardrails_and_constants {
            out.push_str(&format!("- {rule}\n"));
        }
        out.push('\n');
    }

    out.push_str("## Acceptance & Verification\n");
    for check in &order.verification_criteria {
        out.push_str(&format!("- {check}\n"));
    }

    if order.terse_execution_only {
        out.push_str(
            "\n> Execution Directive: Skip conversational preambles and long summaries. \
             Apply edits, verify build/checks, and reply with a concise 1-2 line status summary.\n",
        );
    }

    out
}

/// Extracts and validates a `TranspileDecision` from raw model text (handling optional markdown
/// code fences or surrounding prose cleanly via balanced JSON-object scanning).
pub fn parse_decision_json(raw: &str) -> Result<TranspileDecision> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("frontline model returned empty response");
    }

    // Fast path: raw string is already clean JSON.
    if let Ok(decision) = serde_json::from_str::<TranspileDecision>(trimmed) {
        validate_decision(&decision)?;
        return Ok(decision);
    }

    // Strip markdown code fence if present and scan balanced top-level `{ ... }` objects.
    let stripped = strip_markdown_fence(trimmed);
    if let Ok(decision) = serde_json::from_str::<TranspileDecision>(stripped) {
        validate_decision(&decision)?;
        return Ok(decision);
    }

    for candidate in extract_json_objects(stripped) {
        if let Ok(decision) = serde_json::from_str::<TranspileDecision>(candidate) {
            validate_decision(&decision)?;
            return Ok(decision);
        }
    }

    let preview: String = trimmed.chars().take(240).collect();
    bail!("failed to parse TranspileDecision JSON from frontline response: {preview:?}")
}

fn validate_decision(decision: &TranspileDecision) -> Result<()> {
    match decision {
        TranspileDecision::Dispatch {
            live_mirror,
            work_order,
            ..
        } => {
            anyhow::ensure!(
                !live_mirror.trim().is_empty(),
                "dispatch decision missing non-empty live_mirror"
            );
            anyhow::ensure!(
                !work_order.objective.trim().is_empty(),
                "dispatch work_order missing non-empty objective"
            );
            anyhow::ensure!(
                !work_order.technical_spec.is_empty(),
                "dispatch work_order missing technical_spec steps"
            );
        }
        TranspileDecision::Clarify {
            kid_friendly_question,
            ..
        } => {
            anyhow::ensure!(
                !kid_friendly_question.trim().is_empty(),
                "clarify decision missing kid_friendly_question"
            );
        }
        TranspileDecision::RollbackOnly {
            user_confirmation_notice,
        } => {
            anyhow::ensure!(
                !user_confirmation_notice.trim().is_empty(),
                "rollback_only decision missing user_confirmation_notice"
            );
        }
    }
    Ok(())
}

fn strip_markdown_fence(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = after_open
            .find('\n')
            .map_or(after_open, |nl| &after_open[nl + 1..]);
        if let Some(closing) = after_lang.rfind("```") {
            return after_lang[..closing].trim();
        }
    }
    trimmed
}

fn extract_json_objects(s: &str) -> Vec<&str> {
    let mut results = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(begin) = start.take()
                {
                    results.push(&s[begin..=idx]);
                }
            }
            _ => {}
        }
    }
    results
}

/// Parses the JSON stdout envelope returned by `agy --output-format json --json-schema ... -p ...`.
pub fn parse_agy_json_envelope(raw: &str) -> Result<TranspileDecision> {
    let val: Value = serde_json::from_str(raw.trim())
        .context("failed to parse `agy --output-format json` envelope")?;

    if let Some(status) = val.get("status").and_then(Value::as_str)
        && !status.eq_ignore_ascii_case("SUCCESS")
    {
        let err_detail = val
            .get("error")
            .or_else(|| val.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("unknown harness error");
        bail!("agy harness reported non-success status '{status}': {err_detail}");
    }

    if let Some(structured) = val.get("structured_output")
        && !structured.is_null()
    {
        let decision: TranspileDecision = serde_json::from_value(structured.clone())
            .context("failed to deserialize `agy` structured_output as TranspileDecision")?;
        validate_decision(&decision)?;
        return Ok(decision);
    }

    if let Some(resp_text) = val.get("response").and_then(Value::as_str) {
        return parse_decision_json(resp_text);
    }

    bail!("agy JSON envelope contained neither `structured_output` nor `response`")
}

/// Parses an OpenAI-compatible `/chat/completions` JSON response body.
pub fn parse_openai_response(raw: &str) -> Result<TranspileDecision> {
    let val: Value =
        serde_json::from_str(raw).context("failed to parse OpenAI-compatible JSON response")?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream provider error");
        bail!("OpenAI-compatible endpoint returned error: {msg}");
    }
    let content = val
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            anyhow::anyhow!("OpenAI-compatible response missing choices[0].message.content")
        })?;
    parse_decision_json(content)
}

/// Parses a Google Gemini `generateContent` JSON response body.
pub fn parse_gemini_response(raw: &str) -> Result<TranspileDecision> {
    let val: Value =
        serde_json::from_str(raw).context("failed to parse Gemini REST JSON response")?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream Gemini error");
        bail!("Gemini REST API returned error: {msg}");
    }
    let text = val
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            anyhow::anyhow!("Gemini response missing candidates[0].content.parts[0].text")
        })?;
    parse_decision_json(text)
}

/// Parses an Anthropic `/v1/messages` JSON response body.
pub fn parse_anthropic_response(raw: &str) -> Result<TranspileDecision> {
    let val: Value =
        serde_json::from_str(raw).context("failed to parse Anthropic Messages JSON response")?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream Anthropic error");
        bail!("Anthropic API returned error: {msg}");
    }
    let text = val
        .get("content")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|item| item.get("text").and_then(Value::as_str))
        })
        .ok_or_else(|| anyhow::anyhow!("Anthropic response missing text content block"))?;
    parse_decision_json(text)
}

/// Provider-agnostic frontline transpiler backend trait (`D4`).
pub trait TranspilerBackend: Send + Sync {
    /// Human-readable provider identifier for diagnostics and Live Mirror status.
    fn name(&self) -> &'static str;

    /// Evaluates one user prompt turn and emits a structured `TranspileDecision`.
    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>>;
}

/// Offline deterministic backend for unit/integration tests and zero-network `dry-run` testing.
#[derive(Debug, Default)]
pub struct MockBackend {
    scripted: Mutex<VecDeque<TranspileDecision>>,
}

impl MockBackend {
    /// Creates a rule-based offline heuristic mock backend matching active pack lingo/vocab.
    #[must_use]
    pub fn heuristic() -> Self {
        Self::default()
    }

    /// Creates a scripted mock returning pre-canned decisions in FIFO order (falling back to heuristics).
    #[must_use]
    pub fn scripted(decisions: impl IntoIterator<Item = TranspileDecision>) -> Self {
        Self {
            scripted: Mutex::new(decisions.into_iter().collect()),
        }
    }
}

impl TranspilerBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>> {
        Box::pin(async move {
            if let Some(next) = self
                .scripted
                .lock()
                .expect("mock queue lock poisoned")
                .pop_front()
            {
                return Ok(next);
            }
            Ok(heuristic_transpile(input))
        })
    }
}

fn heuristic_transpile(input: &TranspileInput) -> TranspileDecision {
    let lower = input.user_prompt.to_ascii_lowercase();
    let short_quote: String = input.user_prompt.trim().chars().take(40).collect();

    // Pure undo detection ("garbanzo, undo!", "go back")
    let is_pure_undo =
        (lower.contains("undo") || lower.contains("go back") || lower.contains("revert that"))
            && !lower.contains("instead")
            && !lower.contains("and make")
            && !lower.contains("and do");
    if is_pure_undo {
        return TranspileDecision::RollbackOnly {
            user_confirmation_notice: format!(
                "Rewinding last turn in response to \"{short_quote}\"."
            ),
        };
    }

    let rollback_previous_turn =
        lower.contains("garbanzo") || lower.contains("scrap that") || lower.contains("instead");

    // Match any active lingo entries from the 3-tier merged pack.
    let mut matched_specs: Vec<String> = Vec::new();
    for (phrase, spec) in &input.merged_pack.lingo {
        if lower.contains(&phrase.to_ascii_lowercase()) {
            matched_specs.push(spec.clone());
        }
    }

    // Pick at most ONE unseen/introduced vocabulary term (Rule of One) if Coach mode.
    let surfaced_vocab_term = if input.mode == ProxyMode::Coach {
        input
            .active_vocab
            .iter()
            .find(|item| {
                let trigger_words = item.entry.sensory_trigger.to_ascii_lowercase();
                trigger_words
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| w.len() >= 4)
                    .any(|w| lower.contains(w))
            })
            .map(|item| item.entry.term.clone())
    } else {
        None
    };

    let mut technical_spec = Vec::new();
    if let Some(ref aborted) = input.aborted_turn {
        technical_spec.push(format!(
            "Disregard or revert any partial edits from the cancelled turn (\"{}\") before applying the updated specification.",
            aborted.raw_input
        ));
    }
    if matched_specs.is_empty() {
        technical_spec.push(format!(
            "Implement the requested change grounded in the workspace stack: {}",
            input.user_prompt.trim()
        ));
    } else {
        technical_spec.extend(matched_specs);
    }

    let live_mirror = match (&surfaced_vocab_term, input.mode) {
        (Some(term), ProxyMode::Coach) => format!(
            "Translating \"{short_quote}\" → applying stack-grounded spec (devs call this **{term}**)."
        ),
        _ => format!("Translating \"{short_quote}\" → applying stack-grounded engineering spec."),
    };

    TranspileDecision::Dispatch {
        live_mirror,
        take_safety_checkpoint: rollback_previous_turn
            || lower.contains("shader")
            || lower.contains("mega cook")
            || lower.contains("refactor"),
        rollback_previous_turn,
        work_order: CleanWorkOrder {
            objective: format!("Execute request: {}", input.user_prompt.trim()),
            target_files_or_modules: input.recent_files.clone(),
            technical_spec,
            guardrails_and_constants: input.merged_pack.guardrail_rules.clone(),
            verification_criteria: vec![
                "Verify build/tests pass cleanly without introducing regressions.".to_string(),
            ],
            terse_execution_only: input.merged_pack.behavior.suppress_worker_yapping
                || lower.contains("just say boop")
                || lower.contains("stop yapping"),
        },
        surfaced_vocab_term,
        learned_slang: None,
    }
}

/// Lane 2 (Local Compute: ApexRouter/Ollama/vLLM) & Lane 3 (OpenAI-compatible cloud) HTTP backend.
#[derive(Debug, Clone)]
pub struct OpenAiCompatBackend {
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl OpenAiCompatBackend {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(30)))
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            api_key,
        })
    }
}

impl TranspilerBackend for OpenAiCompatBackend {
    fn name(&self) -> &'static str {
        "openai-compat"
    }

    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>> {
        Box::pin(async move {
            let url = format!("{}/chat/completions", self.base_url);
            let body = json!({
                "model": self.model,
                "temperature": 0.2,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": FRONTLINE_SYSTEM_PROMPT.trim() },
                    { "role": "user", "content": build_user_payload(input) }
                ]
            });

            let mut req = self.client.post(&url).json(&body);
            if let Some(ref key) = self.api_key {
                req = req.bearer_auth(key);
            }

            let resp = req
                .send()
                .await
                .with_context(|| format!("failed to reach OpenAI-compatible endpoint {url}"))?;
            let status = resp.status();
            let raw = resp
                .text()
                .await
                .context("failed to read OpenAI-compatible response body")?;
            if !status.is_success() {
                let snippet: String = raw.chars().take(240).collect();
                bail!("OpenAI-compatible endpoint returned HTTP {status}: {snippet}");
            }
            parse_openai_response(&raw)
        })
    }
}

/// Lane 3 Google Gemini REST API backend (`x-goog-api-key` header, JSON MIME type).
#[derive(Debug, Clone)]
pub struct GeminiBackend {
    client: reqwest::Client,
    model: String,
    api_key: String,
}

impl GeminiBackend {
    pub fn new(
        model: impl Into<String>,
        api_key: impl Into<String>,
        timeout_secs: u64,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(30)))
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            client,
            model: model.into(),
            api_key: api_key.into(),
        })
    }
}

impl TranspilerBackend for GeminiBackend {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>> {
        Box::pin(async move {
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
                self.model
            );
            let body = json!({
                "systemInstruction": {
                    "parts": [{ "text": FRONTLINE_SYSTEM_PROMPT.trim() }]
                },
                "contents": [{
                    "role": "user",
                    "parts": [{ "text": build_user_payload(input) }]
                }],
                "generationConfig": {
                    "temperature": 0.2,
                    "responseMimeType": "application/json"
                }
            });

            // Pass API key strictly via header — NEVER in query string (Secrets Hygiene).
            let resp = self
                .client
                .post(&url)
                .header("x-goog-api-key", &self.api_key)
                .json(&body)
                .send()
                .await
                .context("failed to reach Gemini REST API")?;
            let status = resp.status();
            let raw = resp
                .text()
                .await
                .context("failed to read Gemini REST response body")?;
            if !status.is_success() {
                let snippet: String = raw.chars().take(240).collect();
                bail!("Gemini REST API returned HTTP {status}: {snippet}");
            }
            parse_gemini_response(&raw)
        })
    }
}

/// Lane 3 Anthropic Messages API backend.
#[derive(Debug, Clone)]
pub struct AnthropicBackend {
    client: reqwest::Client,
    model: String,
    api_key: String,
}

impl AnthropicBackend {
    pub fn new(
        model: impl Into<String>,
        api_key: impl Into<String>,
        timeout_secs: u64,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(30)))
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            client,
            model: model.into(),
            api_key: api_key.into(),
        })
    }
}

impl TranspilerBackend for AnthropicBackend {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>> {
        Box::pin(async move {
            let url = "https://api.anthropic.com/v1/messages";
            let body = json!({
                "model": self.model,
                "max_tokens": 1024,
                "temperature": 0.2,
                "system": FRONTLINE_SYSTEM_PROMPT.trim(),
                "messages": [{
                    "role": "user",
                    "content": build_user_payload(input)
                }]
            });

            let resp = self
                .client
                .post(url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
                .await
                .context("failed to reach Anthropic Messages API")?;
            let status = resp.status();
            let raw = resp
                .text()
                .await
                .context("failed to read Anthropic Messages response body")?;
            if !status.is_success() {
                let snippet: String = raw.chars().take(240).collect();
                bail!("Anthropic Messages API returned HTTP {status}: {snippet}");
            }
            parse_anthropic_response(&raw)
        })
    }
}

/// Lane 1b Official Harness CLI backend (zero-API-key, runs strictly through official `agy` runtime).
#[derive(Debug, Clone)]
pub struct HarnessCliBackend {
    bin: String,
    model: Option<String>,
    effort: Option<String>,
    timeout_secs: u64,
}

impl HarnessCliBackend {
    #[must_use]
    pub fn new(
        bin: impl Into<String>,
        model: Option<String>,
        effort: Option<String>,
        timeout_secs: u64,
    ) -> Self {
        Self {
            bin: bin.into(),
            model,
            effort,
            timeout_secs: timeout_secs.max(30),
        }
    }
}

/// Builds a root `"type": "object"` JSON Schema for `TranspileDecision` compatible with strict
/// structured-output validators (`agy --json-schema`, Gemini `responseSchema`, OpenAI strict mode)
/// that reject root `oneOf` schemas emitted by `schemars` for internally-tagged enums.
#[must_use]
pub fn decision_json_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["dispatch", "clarify", "rollback_only"]
            },
            "live_mirror": { "type": "string" },
            "take_safety_checkpoint": { "type": "boolean" },
            "rollback_previous_turn": { "type": "boolean" },
            "work_order": {
                "type": "object",
                "required": [
                    "objective",
                    "target_files_or_modules",
                    "technical_spec",
                    "guardrails_and_constants",
                    "verification_criteria",
                    "terse_execution_only"
                ],
                "properties": {
                    "objective": { "type": "string" },
                    "target_files_or_modules": { "type": "array", "items": { "type": "string" } },
                    "technical_spec": { "type": "array", "items": { "type": "string" } },
                    "guardrails_and_constants": { "type": "array", "items": { "type": "string" } },
                    "verification_criteria": { "type": "array", "items": { "type": "string" } },
                    "terse_execution_only": { "type": "boolean" }
                }
            },
            "surfaced_vocab_term": { "type": ["string", "null"] },
            "learned_slang": {
                "type": ["object", "null"],
                "properties": {
                    "phrase": { "type": "string" },
                    "technical_spec": { "type": "string" }
                },
                "required": ["phrase", "technical_spec"]
            },
            "kid_friendly_question": { "type": "string" },
            "draft_intent_notes": { "type": "string" },
            "user_confirmation_notice": { "type": "string" }
        }
    })
}

impl TranspilerBackend for HarnessCliBackend {
    fn name(&self) -> &'static str {
        "harness-cli"
    }

    fn transpile<'a>(
        &'a self,
        input: &'a TranspileInput,
    ) -> BoxFuture<'a, Result<TranspileDecision>> {
        Box::pin(async move {
            let schema_json = serde_json::to_string(&decision_json_schema())
                .context("failed to serialize TranspileDecision JSON schema")?;
            let prompt = build_harness_prompt(input);

            let mut cmd = tokio::process::Command::new(&self.bin);
            cmd.args([
                "--output-format",
                "json",
                "--disable-slash-commands",
                "--json-schema",
                &schema_json,
            ]);
            if let Some(ref effort) = self.effort {
                cmd.args(["--effort", effort]);
            }
            if let Some(ref model) = self.model {
                cmd.args(["--model", model]);
            }
            // Note: in `agy`, `-p` MUST immediately precede the prompt argument (see `docs/gotchas.md`).
            cmd.arg("-p").arg(&prompt);
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::piped());

            let output = tokio::time::timeout(Duration::from_secs(self.timeout_secs), cmd.output())
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "harness CLI `{}` timed out after {}s",
                        self.bin,
                        self.timeout_secs
                    )
                })?
                .with_context(|| format!("failed to launch harness CLI `{}`", self.bin))?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() {
                bail!(
                    "harness CLI `{}` exited with {}: {}",
                    self.bin,
                    output.status,
                    stderr.trim()
                );
            }
            parse_agy_json_envelope(&stdout).with_context(|| {
                let err_snip: String = stderr.chars().take(200).collect();
                format!("harness CLI `{}` stderr: {err_snip}", self.bin)
            })
        })
    }
}

/// Constructs a standalone `TranspilerBackend` for CLI (`dry-run`) or explicit HTTP/CLI proxy overrides.
/// Returns `Ok(None)` when `AcpSideSession` is selected (handled in-band by `VibeBridgeProxy`).
pub fn build_external_backend(
    config: &TranspilerConfig,
    in_acp_proxy: bool,
) -> Result<Option<Arc<dyn TranspilerBackend>>> {
    let Some(kind) = config.resolve_provider(in_acp_proxy) else {
        return Ok(None);
    };

    match kind {
        ProviderKind::AcpSideSession => Ok(None),
        ProviderKind::Mock => Ok(Some(Arc::new(MockBackend::heuristic()))),
        ProviderKind::HarnessCli => Ok(Some(Arc::new(HarnessCliBackend::new(
            config.harness_bin.clone(),
            config.model.clone(),
            config.harness_effort.clone(),
            config.timeout_secs,
        )))),
        ProviderKind::OpenAiCompat => {
            let base_url = config
                .base_url
                .clone()
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            let model = config
                .model
                .clone()
                .unwrap_or_else(|| "gpt-4o-mini".to_string());
            let api_key = config.resolve_api_key(ProviderKind::OpenAiCompat);
            let is_local = base_url.contains("127.0.0.1") || base_url.contains("localhost");
            if api_key.is_none() && !is_local {
                bail!(
                    "OpenAI-compatible cloud endpoint ({base_url}) requires VIBEBRIDGE_API_KEY or OPENAI_API_KEY"
                );
            }
            Ok(Some(Arc::new(OpenAiCompatBackend::new(
                base_url,
                model,
                api_key,
                config.timeout_secs,
            )?)))
        }
        ProviderKind::Gemini => {
            let api_key = config
                .resolve_api_key(ProviderKind::Gemini)
                .ok_or_else(|| {
                    anyhow::anyhow!("Gemini provider requires VIBEBRIDGE_API_KEY or GEMINI_API_KEY")
                })?;
            let model = config
                .model
                .clone()
                .unwrap_or_else(|| "gemini-2.5-flash-lite".to_string());
            Ok(Some(Arc::new(GeminiBackend::new(
                model,
                api_key,
                config.timeout_secs,
            )?)))
        }
        ProviderKind::Anthropic => {
            let api_key = config
                .resolve_api_key(ProviderKind::Anthropic)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Anthropic provider requires VIBEBRIDGE_API_KEY or ANTHROPIC_API_KEY"
                    )
                })?;
            let model = config
                .model
                .clone()
                .unwrap_or_else(|| "claude-haiku-4-5".to_string());
            Ok(Some(Arc::new(AnthropicBackend::new(
                model,
                api_key,
                config.timeout_secs,
            )?)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packs::{load_builtin_packs, resolve_packs};
    use std::collections::BTreeMap;

    fn sample_dispatch_json() -> &'static str {
        r#"{"action":"dispatch","live_mirror":"Translating \"less unfair ledge jumps\" → 120ms post-ledge jump window (devs call this **coyote time**).","take_safety_checkpoint":false,"rollback_previous_turn":false,"work_order":{"objective":"Add 120ms coyote time to player jump input.","target_files_or_modules":["src/movement.rs"],"technical_spec":["Track elapsed seconds since grounded state ended.","Allow jump trigger while timer <= COYOTE_TIME_SECS (0.12)."],"guardrails_and_constants":["Expose COYOTE_TIME_SECS = 0.12 at module top."],"verification_criteria":["Jump succeeds within 120ms of walking off ledge."],"terse_execution_only":true},"surfaced_vocab_term":"coyote time","learned_slang":null}"#
    }

    #[test]
    fn decision_json_round_trip_and_schema_generation() {
        let decision = parse_decision_json(sample_dispatch_json()).expect("parses cleanly");
        let json = serde_json::to_string(&decision).expect("serializes");
        assert!(json.contains(r#""action":"dispatch""#));
        let parsed: TranspileDecision = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(parsed, decision);

        let schema = schemars::schema_for!(TranspileDecision);
        let schema_json = serde_json::to_string(&schema).expect("schema serializes");
        assert!(schema_json.contains("CleanWorkOrder"));

        let flat_schema = decision_json_schema();
        assert_eq!(flat_schema["type"], "object");
        assert_eq!(flat_schema["required"][0], "action");
    }

    #[test]
    fn parse_decision_json_handles_fences_and_surrounding_prose() {
        let fenced = format!(
            "Sure! Here is your JSON:\n```json\n{}\n```\nDone.",
            sample_dispatch_json()
        );
        let parsed = parse_decision_json(&fenced).expect("extracts fenced JSON");
        assert!(matches!(parsed, TranspileDecision::Dispatch { .. }));

        let clarify = r#"{"action":"clarify","kid_friendly_question":"Should the character hang on the ledge with hands, or still jump briefly after slipping off?","draft_intent_notes":"Ambiguous between ledge-grab state vs coyote-time grace window."}"#;
        assert!(matches!(
            parse_decision_json(clarify).unwrap(),
            TranspileDecision::Clarify { .. }
        ));

        let rollback =
            r#"{"action":"rollback_only","user_confirmation_notice":"Rewound last turn cleanly."}"#;
        assert!(matches!(
            parse_decision_json(rollback).unwrap(),
            TranspileDecision::RollbackOnly { .. }
        ));
    }

    #[test]
    fn upstream_fixture_parsers_cover_agy_openai_gemini_and_anthropic() {
        // Real captured `agy --output-format json --json-schema` envelope shape (with duplicated `response` text + clean `structured_output`)
        let structured_val: Value = serde_json::from_str(sample_dispatch_json()).unwrap();
        let duplicated_text = format!("{0}\n{0}\n", sample_dispatch_json());
        let agy_fixture = json!({
            "conversation_id": "4b21eeef-8b1e-4bf1-8a10-901deccf62e7",
            "status": "SUCCESS",
            "response": duplicated_text,
            "duration_seconds": 5.42,
            "num_turns": 2,
            "structured_output": structured_val
        })
        .to_string();
        assert!(matches!(
            parse_agy_json_envelope(&agy_fixture).unwrap(),
            TranspileDecision::Dispatch { .. }
        ));

        let openai_fixture = json!({
            "choices": [{ "message": { "role": "assistant", "content": sample_dispatch_json() } }]
        })
        .to_string();
        assert!(matches!(
            parse_openai_response(&openai_fixture).unwrap(),
            TranspileDecision::Dispatch { .. }
        ));

        let gemini_fixture = json!({
            "candidates": [{ "content": { "parts": [{ "text": sample_dispatch_json() }] } }]
        })
        .to_string();
        assert!(matches!(
            parse_gemini_response(&gemini_fixture).unwrap(),
            TranspileDecision::Dispatch { .. }
        ));

        let anthropic_fixture = json!({
            "content": [{ "type": "text", "text": sample_dispatch_json() }]
        })
        .to_string();
        assert!(matches!(
            parse_anthropic_response(&anthropic_fixture).unwrap(),
            TranspileDecision::Dispatch { .. }
        ));
    }

    #[test]
    fn render_worker_markdown_includes_sections_and_terse_directive() {
        let order = CleanWorkOrder {
            objective: "Add hitstop on sword impact.".into(),
            target_files_or_modules: vec!["src/combat.rs".into()],
            technical_spec: vec!["Freeze actor updates for 65ms on hit.".into()],
            guardrails_and_constants: vec!["HITSTOP_MS = 65".into()],
            verification_criteria: vec!["Tests pass and impact pauses briefly.".into()],
            terse_execution_only: true,
        };

        let rendered = render_worker_markdown(&order);
        assert!(rendered.contains("## Objective\nAdd hitstop on sword impact."));
        assert!(rendered.contains("- `src/combat.rs`"));
        assert!(rendered.contains("1. Freeze actor updates for 65ms on hit."));
        assert!(rendered.contains("> Execution Directive:"));
    }

    #[tokio::test]
    async fn heuristic_mock_handles_lingo_undo_and_aborted_turn_context() {
        let builtins = load_builtin_packs().unwrap();
        let merged = resolve_packs(
            &builtins,
            &["gamedev".into(), "shaders-vfx".into()],
            None,
            &BTreeMap::new(),
        )
        .unwrap();

        let input = TranspileInput {
            mode: ProxyMode::Coach,
            user_prompt: "make less unfair ledge jumps please".into(),
            repo_radar_xml: "<repo_radar>\nstack: Rust · Bevy\n</repo_radar>".into(),
            merged_pack: merged.clone(),
            active_vocab: merged
                .vocab_curriculum
                .iter()
                .cloned()
                .map(|entry| ActiveVocabItem {
                    entry,
                    stage: "unseen".into(),
                })
                .collect(),
            adopted_vocab: vec![],
            recent_files: vec!["src/movement.rs".into()],
            clarify_scratchpad: vec![],
            aborted_turn: Some(TurnSnapshot {
                raw_input: "old jump".into(),
                mirror_summary: "old mirror".into(),
            }),
        };

        let payload = build_user_payload(&input);
        assert!(payload.contains("<aborted_turn>"));
        assert!(payload.contains("<recent_files>"));
        assert!(payload.contains("src/movement.rs"));

        let mock = MockBackend::heuristic();
        let decision = mock.transpile(&input).await.unwrap();
        match decision {
            TranspileDecision::Dispatch {
                surfaced_vocab_term,
                work_order,
                ..
            } => {
                assert_eq!(surfaced_vocab_term.as_deref(), Some("coyote time"));
                assert!(
                    work_order
                        .technical_spec
                        .iter()
                        .any(|s| s.contains("120ms"))
                );
                assert!(
                    work_order
                        .technical_spec
                        .iter()
                        .any(|s| s.contains("cancelled turn"))
                );
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }

        let undo_input = TranspileInput {
            user_prompt: "garbanzo, undo that!".into(),
            ..input
        };
        assert!(matches!(
            mock.transpile(&undo_input).await.unwrap(),
            TranspileDecision::RollbackOnly { .. }
        ));
    }
}

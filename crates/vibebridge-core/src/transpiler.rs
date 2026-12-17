//! Frontline prompt transpilation schema, system prompt, and worker Markdown renderer.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
"#;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_json_round_trip_and_schema_generation() {
        let decision = TranspileDecision::Dispatch {
            live_mirror: "Translating \"less unfair ledge jumps\" → 120ms post-ledge jump window (devs call this **coyote time**).".into(),
            take_safety_checkpoint: false,
            rollback_previous_turn: false,
            work_order: CleanWorkOrder {
                objective: "Add 120ms coyote time to player jump input.".into(),
                target_files_or_modules: vec!["src/movement.rs".into()],
                technical_spec: vec![
                    "Track elapsed seconds since grounded state ended.".into(),
                    "Allow jump trigger while timer <= COYOTE_TIME_SECS (0.12).".into(),
                ],
                guardrails_and_constants: vec!["Expose COYOTE_TIME_SECS = 0.12 at module top.".into()],
                verification_criteria: vec!["Jump succeeds within 120ms of walking off ledge.".into()],
                terse_execution_only: true,
            },
            surfaced_vocab_term: Some("coyote time".into()),
            learned_slang: None,
        };

        let json = serde_json::to_string(&decision).expect("serializes");
        assert!(json.contains(r#""action":"dispatch""#));
        let parsed: TranspileDecision = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(parsed, decision);

        let schema = schemars::schema_for!(TranspileDecision);
        let schema_json = serde_json::to_string(&schema).expect("schema serializes");
        assert!(schema_json.contains("CleanWorkOrder"));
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
}

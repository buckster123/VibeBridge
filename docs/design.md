# VibeBridge — Architecture & Wire Contract (`docs/design.md`)

> **Contract-first rule:** Pin wire formats, schemas, pack structures, and state invariants here *before* writing code. Every PR that alters behavior updates this document in the same commit. Where this document conflicts with `docs/CHARTER.md`, `D1`–`D10` win.

---

## 1. System Topology & Dual-Mode Single Binary

VibeBridge compiles to **one binary (`vibebridge`)** backed by two crates (`vibebridge-core` + `vibebridge-cli`) and supports two ACP execution modes plus utility subcommands:

- **`vibebridge wrap [OPTIONS] -- <agent-cmd> [args...]` *(Newcomer Default)*:** Embeds `agent_client_protocol_conductor::ConductorImpl::new_agent` in-process, slots `VibeBridgeProxy` (`Proxy.v1()`) in front of the spawned `<agent-cmd>` (`AcpAgent`), and speaks standard ACP v1 over stdio to any editor (Zed, JetBrains, Neovim, Antigravity `agy acp`, voice clients).
- **`vibebridge proxy [OPTIONS]` *(Composable Power-User Mode)*:** Runs strictly as a standalone `Proxy.v1()` component connected to `Stdio` for users assembling multi-proxy conductor chains.
- **`vibebridge dry-run [OPTIONS] "<prompt>"` *(Fast Local Test Loop)*:** Runs Repo Radar + Pack Merger + SQLite Ledger + Frontline Transpiler in the terminal without spawning a worker agent, printing the `TranspileDecision`, Live Mirror, rendered `CleanWorkOrder` Markdown, and vocabulary state transition.
- **`vibebridge init-pack [OPTIONS]`:** Generates a starter `.vibe/pack.toml` tailored to the workspace detected by `radar.rs`.
- **`vibebridge checkpoint <create|restore|list>`:** Direct CLI access to the Shadow Git Checkpoint manager for manual save/undo verification.

```text
┌──────────────────┐         stdio (ACP v1)         ┌────────────────────────────────────────────────┐
│   ACP Client     │ <============================> │           vibebridge (Single Binary)           │
│ (Zed, JetBrains, │                                │  ┌──────────────┐   ┌───────────────────────┐  │
│  Neovim, Voice)  │  1. Raw sensory prompt         │  │ Embedded ACP │   │  VibeBridge Proxy     │  │
│                  │  2. Instant "Live Mirror" <--- │  │  Conductor   │<->│  • Repo Radar (<2 KB) │  │
│                  │  3. Streamed diffs/tools  <--- │  └──────────────┘   │  • 3-Tier Pack Merger │  │
└──────────────────┘                                └─────────▲───────────│  • Faded Scaffolding  │──┘
                                                              │           │  • Shadow Checkpoints │
                                                              │           │  • Fast Frontline LLM │
                                                              │           └───────────────────────┘
                                                              │ CleanWorkOrder ONLY (Zero chatter)
                                                              ▼
                                                    ┌───────────────────┐
                                                    │   Worker Agent    │
                                                    │ (agy acp, Claude, │
                                                    │  Gemini, Codex,   │
                                                    │  Goose, ...)      │
                                                    └───────────────────┘
```

### Module Map

| Crate / Module | Responsibility |
|----------------|----------------|
| `crates/vibebridge-core/src/radar.rs` | `.gitignore`-aware workspace scanner (`ignore` crate) producing a `<2 KB` stack, shader-language, and key-file cheat-sheet (`RepoRadar`). |
| `crates/vibebridge-core/src/packs.rs` | Loads compiled built-in Domain Packs (`include_str!`), resolves `extends` chains with cycle detection, merges repo `.vibe/pack.toml`, and supports safe `/pack promote` updates. |
| `crates/vibebridge-core/src/ledger.rs` | Local SQLite store (`rusqlite` bundled) for `vocab_mastery` (`unseen -> introduced -> adopted`) and `personal_slang`, pre-prompt term adoption detection, and Rule of One selection. |
| `crates/vibebridge-core/src/checkpoint.rs` | Non-destructive Shadow Git checkpoint manager (`refs/vibebridge/checkpoints/<id>` or `.vibe/shadow.git`). |
| `crates/vibebridge-core/src/transpiler.rs` | `TranspileDecision` / `CleanWorkOrder` / `SlangMapping` schemas, `FRONTLINE_SYSTEM_PROMPT`, dynamic prompt assembly, `render_worker_markdown`, and `TranspilerBackend` trait + HTTP/Mock implementations. |
| `crates/vibebridge-core/src/config.rs` | Runtime configuration (`VibeBridgeConfig`, provider/model selection, mode defaults, data-dir resolution) with explicit `Default` impls. |
| `crates/vibebridge-cli/src/proxy.rs` | `Proxy.v1()` message hooks (`Client <-> Agent`), capability tracking, `SessionConfigOption` injection, slash command handling, `CancelNotification` abort state, passive 3-item file-edit breadcrumbs. |
| `crates/vibebridge-cli/src/main.rs` | `clap` CLI (`wrap`, `proxy`, `dry-run`, `init-pack`, `checkpoint`), `stderr` tracing initialization, embedded `ConductorImpl` launcher. |

---

## 2. ACP v1 Wire Lifecycle & Edge-Case Handling (`agent-client-protocol` v5.9)

All messages use `agent_client_protocol::v1::schema::*` and `Proxy.v1()`. Unhandled messages forward transparently in both directions without re-encoding (file reads, terminal commands, permission prompts, diffs, MCP traffic). VibeBridge hooks **six** specific wire points:

### 2.1 Connection Initialization (`InitializeProxyRequest` / `InitializeRequest`)
- Inspect `client_capabilities` to record whether the client advertised `session.notices` (`supports_notices: bool`).
- Forward initialization unchanged to the successor via `cx.prepare_request_to(Agent, req).forward_response_to(responder)`.

### 2.2 Session Startup (`NewSessionRequest` / `ResumeSessionRequest` / `LoadSessionRequest` from `Client`)
- Capture the workspace `cwd` from the request; initialize per-session state:
  - Run `radar.rs` to build `<repo_radar>` (`<= 2048` bytes).
  - Resolve active packs (`packs.rs`: auto-detected built-ins + CLI `--pack` + repo `.vibe/pack.toml`).
  - Open `ledger.rs` (`~/.local/share/vibebridge/ledger.db` or `VIBEBRIDGE_DATA_DIR`).
  - Initialize `CheckpointManager::init(cwd)` lazily (non-fatal if `git` binary is absent — log warning to `stderr` and degrade checkpointing honestly).
- Forward setup request to `Agent` and intercept the `NewSessionResponse` (or resume response) to:
  1. Append a `SessionConfigOption` (`id: "vibebridge.mode"`, select values: `coach` | `ghost` | `direct`) to `config_options` so editors display a native toolbar toggle.
  2. Emit `SessionNotification` with `SessionUpdate::AvailableCommandsUpdate` advertising:
     - `/direct` — bypass VibeBridge for one prompt (or toggle to Direct mode when called with no args)
     - `/coach` — switch session to Coach mode (Live Mirror + Rule-of-One vocabulary hints)
     - `/ghost` — switch session to Ghost mode (transpile silently with compact Live Mirror, zero teaching glosses)
     - `/peek` — show the last transpiled `CleanWorkOrder` locally (worker sees zero tokens)
     - `/undo` — immediately restore the latest shadow checkpoint locally (worker sees zero tokens)
     - `/pack promote <phrase> = <spec>` — promote personal slang or a custom rule into `.vibe/pack.toml` for co-devs

### 2.3 Toolbar Mode Switch (`SetSessionConfigOptionRequest` from `Client`)
- If `req.config_id == "vibebridge.mode"`, update the session's `ProxyMode` (`Coach` | `Ghost` | `Direct`) locally and reply with `SetSessionConfigOptionResponse` containing the updated config options list — never forward VibeBridge's synthetic config ID to the downstream worker.
- Otherwise forward untouched to `Agent`.

### 2.4 Prompt Interception (`PromptRequest` from `Client`)
1. **Local Slash Commands:** Handle `/peek`, `/undo`, `/coach`, `/ghost`, `/pack promote ...`, and bare `/direct` locally (stream confirmation via `AgentMessageChunk` or `Notice`, complete the `PromptRequest` with `StopReason::EndTurn` — worker sees **zero** tokens).
2. **Direct Bypass:** If mode is `Direct`, or prompt starts with `/direct <rest>` (strip prefix), or no frontline backend is configured (emit one-time honest degraded notice), forward untouched to `Agent` via `cx.prepare_request_to(Agent, req).forward_response_to(responder)`.
3. **Pre-Transpile Vocab Promotion:** Scan raw user text against `introduced` terms in `ledger.rs` (case-insensitive word-boundary match). Immediately promote matched terms to `adopted` in SQLite *before* constructing the frontline payload.
4. **Frontline Evaluation:** Assemble the compact prompt (`<= 1,500` input tokens target) including `<repo_radar>`, active packs, top 25 relevant vocab entries, 3-item recent-file breadcrumb, any pending `clarify_scratchpad`, and any `aborted_turn` from a recent cancel. Invoke `TranspilerBackend::transpile(...)` -> `TranspileDecision`:
   - **`Clarify` (~10%):** Append `draft_intent_notes` to session `clarify_scratchpad`, stream `kid_friendly_question` to `Client` as `AgentMessageChunk`, complete turn locally (`StopReason::EndTurn`). Downstream worker receives **zero** tokens.
   - **`RollbackOnly`:** Call `checkpoint_manager.restore_latest()`, stream `user_confirmation_notice` (plus restored checkpoint ID/reason, or honest "no checkpoint available" message) to `Client`, clear `aborted_turn`, complete turn locally. Downstream worker receives **zero** tokens.
   - **`Dispatch` (~90%):**
     1. If `rollback_previous_turn == true`, call `checkpoint_manager.restore_latest()` first (and include honest rollback status in Live Mirror if no snapshot existed).
     2. If checkpoint policy triggers (`AlwaysBeforeDispatch` in `Coach` mode by default, or `take_safety_checkpoint == true` in `Smart` mode), create a shadow snapshot (`checkpoint_manager.create_snapshot(&short_reason)`) and prune older refs past the retention limit (default 25).
     3. Emit the **Live Mirror** immediately toward `Client`:
        - If `supports_notices`: `SessionUpdate::Notice(...)`.
        - Otherwise: `SessionUpdate::AgentThoughtChunk` formatted as `*🪞 <live_mirror>*\n`.
     4. Record `surfaced_vocab_term` (increment `mirror_count`, transition `unseen -> introduced`) and optional `learned_slang` in `ledger.rs`.
     5. Stash `last_work_order` (for `/peek`) and `in_flight_turn = Some(InFlightTurn { raw_input, mirror_summary })`, clear `clarify_scratchpad` and `aborted_turn`.
     6. Replace text blocks in `PromptRequest` with `render_worker_markdown(&work_order)` (preserving any non-text blocks such as images/audio/resource links!) and forward via `cx.prepare_request_to(Agent, rewritten_req).forward_response_to(responder)`.

### 2.5 Mid-Flight "Wait, No!" Cancel Recovery (`CancelNotification` from `Client`)
- Forward `CancelNotification` downstream to `Agent` immediately.
- If `in_flight_turn` is active, move it into `aborted_turn = Some(AbortedTurn { raw_input, mirror_summary })`.
- On the next user prompt, inject `<aborted_turn>` into the frontline payload so a 3-word correction (*"no, grab with hands!"*) compiles into: *"Disregard or revert any partial coyote-time edits from the cancelled turn; implement ledge-grabbing state on corner collision instead."*

### 2.6 Passive Reverse Breadcrumbs (`SessionNotification` from `Agent`)
- In **all** modes (`Coach`, `Ghost`, AND `Direct`), passively inspect `SessionUpdate::ToolCall` and `SessionUpdate::ToolCallUpdate` notifications flowing `Agent -> Client` without altering or delaying them.
- Extract touched workspace file paths from tool locations/titles into a rolling **3-item deduplicated ring buffer** (`recent_files: VecDeque<String>`), so toggling from `Direct` back to `Coach` preserves referent context (*"make THAT twice as bouncy"*).

---

## 3. Frontline Transpiler Schema & Prompt Contract (`src/transpiler.rs`)

### Structured Output Schema (`schemars = "1"`)

```rust
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TranspileDecision {
    /// ~90% path: intent is actionable (with opinionated defaults if needed).
    Dispatch {
        /// Shown immediately in the ACP UI (<28 words).
        live_mirror: String,
        /// Take a shadow git snapshot before forwarding if changes are broad/experimental.
        take_safety_checkpoint: bool,
        /// Rewind the previous turn's edits before forwarding the new work order.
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
        /// Compact technical hypothesis kept in proxy state for the next turn.
        draft_intent_notes: String,
    },
    /// Pure undo ("garbanzo, undo!", "go back!"): restore snapshot locally; worker sees nothing.
    RollbackOnly {
        user_confirmation_notice: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanWorkOrder {
    pub objective: String,
    pub target_files_or_modules: Vec<String>,
    pub technical_spec: Vec<String>,
    pub guardrails_and_constants: Vec<String>,
    pub verification_criteria: Vec<String>,
    /// True when pack `suppress_worker_yapping` is set or user asks for "just boop / no yapping".
    pub terse_execution_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlangMapping {
    pub phrase: String,
    pub technical_spec: String,
}
```

### Static System Prompt (`FRONTLINE_SYSTEM_PROMPT`)

Static rules stay fixed at the top of the system message so provider prompt caching hits every turn. Dynamic context (`<mode>`, `<repo_radar>`, `<architecture_guardrails>`, `<team_lingo>`, `<personal_slang>`, `<vocab_curriculum>`, `<adopted_vocab>`, `<recent_files>`, `<clarify_scratchpad>`, `<aborted_turn>`, `<swarm_safety_cap>`, `<suppress_worker_yapping>`, `<user_prompt>`) goes in the user payload.

Core rules enforced by the system prompt:
1. **Hard Ambiguity Budget:** Default to `dispatch` with tasteful industry defaults (e.g., 120ms coyote time, 65ms hitstop, `cubic-bezier(0.22, 1, 0.36, 1)` UI easing, `fwidth()` anti-aliased shader edges). Use `clarify` ONLY for mutually exclusive architectural forks (>30s / multi-file rework), <=25 words, visual, jargon-free. Use `rollback_only` for pure undo; `dispatch` + `rollback_previous_turn: true` for reject-and-replace.
2. **Stack & Guardrail Grounding:** Strictly match languages/frameworks/shader dialects in `<repo_radar>` and `<architecture_guardrails>` (never emit HLSL for Bevy WGSL or Three.js GLSL). Strip emotional filler/table-slams while preserving intensity multipliers (`WAY BIGGER`, repeated words, ALL CAPS -> 2x–5x changes rather than timid 10% tweaks). Respect `swarm_safety_cap` by decomposing "100 agents / mega swarm" into at most `swarm_safety_cap` non-overlapping module boundaries.
3. **Live Mirror & Faded Scaffolding:** Single punchy line under 28 words. Coach mode with unseen/introduced term: `Translating "<short quote>" → <plain action> (devs call this **<term>**).` Ghost mode or all terms adopted: `Translating "<short quote>" → <concise technical action>.` Rule of One: at most ONE term in `surfaced_vocab_term`. Never gloss `<adopted_vocab>`.
4. **Checkpoint Hygiene:** Set `take_safety_checkpoint = true` on broad shader/physics edits, multi-file refactors, deletions, or wild experiments ("hallucinate on purpose", "mega cook").

### Worker Markdown Format (`render_worker_markdown`)

Renders a deterministic, clean Markdown prompt containing:
- `## Objective`
- `## Target Scope` (omitted if empty)
- `## Technical Specification` (numbered list)
- `## Architecture Guardrails & Tunable Constants` (omitted if empty)
- `## Acceptance & Verification`
- Optional `> Execution Directive:` when `terse_execution_only` is `true` ("Skip conversational preambles and long summaries. Apply edits, verify build/checks, and reply with a concise 1-2 line status summary.").

---

## 4. Three-Tier Domain & Team Pack Architecture (`src/packs.rs`)

### Precedence Order (later layers override earlier on key collision; guardrails & curriculum merge/dedup)

1. **Tier 1 — Built-in Domain Packs (`packs/*.toml`, embedded via `include_str!`):**
   - `gamedev` (`packs/gamedev.toml`) — 2D/3D game feel, physics, input feel, juice. Auto-activates when `radar.rs` detects Bevy, Godot, Unity, Unreal, Macroquad, Pixi/Phaser, Roblox/Luau.
   - `web-vibe` (`packs/web-vibe.toml`) — frontend UX, CSS/layout polish, motion, state responsiveness. Auto-activates on React, Next, Vue, Svelte, Vite, Tailwind, HTML/CSS projects.
   - `tools-backend` (`packs/tools-backend.toml`) — CLI ergonomics, API resilience, idempotency, retries, pagination, dry-run hygiene. Auto-activates on Rust/Go/Python/Node CLI or server repos without game/frontend dominance.
   - `shaders-vfx` (`packs/shaders-vfx.toml`) — shader-language-agnostic VFX, lighting, SDFs, retro dithering, glass refraction. Auto-activates when `.wgsl`, `.glsl`, `.frag`, `.vert`, `.hlsl`, `.gdshader`, or `wgpu`/Three.js is detected.
   - `rage-director` (`packs/rage-director.toml`) — xQc-inspired "Foot-Pedal Studio" streamer macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`, `do the git thing`), `swarm_safety_cap = 4`, `suppress_worker_yapping = true`, `extends = ["gamedev"]`. **Opt-in** via `--pack rage-director` or `.vibe/pack.toml`.
2. **Tier 2 — Shareable Repo Pack (`.vibe/pack.toml` committed to Git):**
   - Declares `extends = [...]`, repo-specific `[architecture_guardrails]`, `[team_lingo]`, `[transpiler_behavior]`, and optional `[[vocab_curriculum]]`.
3. **Tier 3 — Personal Mastery Ledger (`~/.local/share/vibebridge/ledger.db`):**
   - Local SQLite only; never committed to Git. Holds `personal_slang` (workspace-scoped or global) and `vocab_mastery`.

### Pack TOML Schema

```toml
[pack]
name = "example-pack"
description = "One-line purpose."
extends = ["gamedev"]           # Optional list of parent pack names (cycle-checked)

[transpiler_behavior]
strip_emotional_filler = true   # Default: true
suppress_worker_yapping = false # Default: false
swarm_safety_cap = 4            # Default: 4 (clamped >= 1)

[architecture_guardrails]
stack_summary = ""              # Optional explicit stack override/supplement
rules = [
  "Keep physics timers framerate-independent."
]

[team_lingo]
"phrase" = "Crisp technical specification"

[[vocab_curriculum]]
sensory_trigger = "plain sensory symptom"
term = "canonical engineering term"
plain_gloss = "short plain-language explanation"
```

---

## 5. Personal Mastery Ledger & Faded Scaffolding (`src/ledger.rs`)

SQLite database at `${VIBEBRIDGE_DATA_DIR:-$XDG_DATA_HOME/vibebridge}/ledger.db` (fallback `~/.local/share/vibebridge/ledger.db`).

```sql
CREATE TABLE IF NOT EXISTS vocab_mastery (
    term            TEXT PRIMARY KEY,
    domain          TEXT NOT NULL,
    stage           TEXT NOT NULL DEFAULT 'unseen'
                    CHECK (stage IN ('unseen', 'introduced', 'adopted')),
    mirror_count    INTEGER NOT NULL DEFAULT 0,
    user_used_count INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS personal_slang (
    phrase          TEXT NOT NULL,
    technical_spec  TEXT NOT NULL,
    workspace_hash  TEXT NOT NULL DEFAULT '', -- '' = global across all user projects
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (phrase, workspace_hash)
);
```

*(Note: storing `workspace_hash` as `NOT NULL DEFAULT ''` instead of nullable `TEXT` makes the composite primary key cleanly enforceable in SQLite, where `NULL != NULL` in UNIQUE/PK constraints.)*

### Faded Scaffolding Invariants
- **Pre-prompt graduation:** Before calling the frontline LLM, scan raw user input for any tracked term in `unseen` or `introduced` state (case-insensitive boundary match). Increment `user_used_count` and immediately set `stage = 'adopted'`.
- **Rule of One:** On `Dispatch`, accept at most one `surfaced_vocab_term`. Increment `mirror_count`; if `stage == 'unseen'`, promote to `'introduced'`.
- **Organic graduation:** If `stage == 'introduced'` and `mirror_count >= 4` (or `user_used_count >= 1`), promote to `'adopted'`.
- **Context budget:** Pass at most the top 25 relevant `vocab_curriculum` entries (prioritizing active packs + `unseen`/`introduced` terms) and the compact list of `adopted` terms for the active domains.

---

## 6. Non-Destructive Shadow Git Checkpoints (`src/checkpoint.rs`)

### Modes
1. **Inside an existing Git repo (`git rev-parse --is-inside-work-tree` succeeds):**
   - Resolve `.git` dir via `git rev-parse --git-dir`.
   - Copy `.git/index` (if present) to a unique temp file `<git_dir>/vibebridge_tmp_index_<ts>_<pid>`.
   - Run `GIT_INDEX_FILE=<tmp> git add -A`, then `GIT_INDEX_FILE=<tmp> git write-tree`, then `git commit-tree <tree> -m <reason>` with VibeBridge author/committer env vars.
   - Anchor via `git update-ref refs/vibebridge/checkpoints/turn-<ts>-<seq> <commit_sha>`.
   - Always remove `<tmp>` in a drop guard / cleanup path.
   - **Invariant:** `HEAD`, current branch, commit log, and real `.git/index` are NEVER modified.
2. **Inside a plain non-Git folder:**
   - Initialize a bare repository at `<workspace>/.vibe/shadow.git`.
   - Write `<shadow_dir>/info/exclude` ignoring `.vibe/`, `target/`, `node_modules/`, `.DS_Store`, `dist/`, `build/`.
   - Run all git commands with `--git-dir <shadow_dir> --work-tree <workspace>`.

### Restore Semantics (`restore_latest`)
1. Query `git for-each-ref --sort=-creatordate --count=1 --format=%(refname)|%(objectname)|%(contents:subject) refs/vibebridge/checkpoints`.
2. Delete newly created working-tree files not present in the snapshot tree (`ls-tree -r --name-only -z <sha>` diffed against `ls-files --cached --others --exclude-standard -z`, strictly confined within `work_tree` and never touching `.git/` or `.vibe/`).
3. Restore files from the snapshot tree via `git checkout <sha> -- .` (using isolated temp `GIT_INDEX_FILE` so **even restore does not clobber the user's real Git index**!).
4. Delete the consumed ref (`git update-ref -d <full_ref>`) so repeated `/undo` walks backward cleanly through checkpoints.

*(Note: passing `GIT_INDEX_FILE` during `git checkout <sha> -- .` improves on the raw draft by ensuring rollback ALSO preserves any staged changes the user had in their real `.git/index`!)*

---

## 7. Repo Radar Contract (`src/radar.rs`)

- Walks workspace root using `ignore::WalkBuilder` (respects `.gitignore`, `.ignore`, skips `.git/`, `.vibe/`, `target/`, `node_modules/`).
- Hard-caps total rendered `<repo_radar>` summary to **2,048 bytes** (truncating file tree gracefully with `… (+N more)`).
- Detects and summarizes:
  - **Primary languages & frameworks** from manifest signals (`Cargo.toml` -> Bevy/wgpu/axum/tokio/slint, `package.json` -> React/Three.js/Vite/Next/Tailwind, `project.godot`, `*.csproj` / `Assets/`, `pyproject.toml`, `go.mod`, `*.luau`).
  - **Shader dialects** from file extensions (`.wgsl`, `.glsl`, `.frag`, `.vert`, `.hlsl`, `.gdshader`).
  - **Suggested Tier-1 packs** (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`).
  - **Compact key-file map** (source entry points, shader files, existing `.vibe/pack.toml`).

---

## 8. Configuration & Environment Variables (`src/config.rs`)

Precedence: CLI flags > environment variables > `~/.config/vibebridge/config.toml` > defaults.

| Env Var | Purpose | Default |
|---------|---------|---------|
| `VIBEBRIDGE_PROVIDER` | `acp-side-session` \| `harness-cli` \| `openai-compat` \| `gemini` \| `anthropic` \| `mock` | `acp-side-session` inside `wrap`/`proxy` (zero-API-key harness native), or explicit HTTP/CLI backend when configured |
| `VIBEBRIDGE_BASE_URL` | Base URL for OpenAI-compatible provider (e.g. `http://127.0.0.1:8888/v1` for ApexRouter or `http://127.0.0.1:11434/v1` for Ollama) | none |
| `VIBEBRIDGE_MODEL` | Frontline transpiler model ID (e.g. `gemini-2.5-flash-lite`, `gpt-4o-mini`, `qwen2.5-coder:7b`) | harness/provider default |
| `VIBEBRIDGE_API_KEY` | Explicit frontline API key (falls back to `GEMINI_API_KEY` / `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` depending on provider; unnecessary for `acp-side-session`, `harness-cli`, or local endpoints) | none |
| `VIBEBRIDGE_MODE` | Initial session mode: `coach` \| `ghost` \| `direct` | `coach` |
| `VIBEBRIDGE_CHECKPOINT` | Shadow checkpoint policy: `always` \| `smart` \| `off` | `always` in `coach`, `smart` in `ghost` |
| `VIBEBRIDGE_DATA_DIR` | Override directory for `ledger.db` | `$XDG_DATA_HOME/vibebridge` or `~/.local/share/vibebridge` |
| `VIBEBRIDGE_LOG` | `tracing_subscriber` filter (always written to `stderr`) | `vibebridge=info` |

**Honesty invariant:** Never print `VIBEBRIDGE_API_KEY` (or any provider key) in logs, errors, or Live Mirrors. If no provider is configured, state it explicitly and pass prompts through transparently in `Direct` mode rather than failing silently.

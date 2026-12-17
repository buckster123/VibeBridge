# VibeBridge — Charter

> **The decisions log below is BINDING.** Amend it with a dated entry; never silently.
> Where this document and the code disagree, one of them is a bug — say which.
> Where a later doc and `D1`–`D10` disagree, **`D1`–`D10` win**.

---

## What this is

VibeBridge is a transparent, single-binary Rust meta-communication layer speaking the standard **Agent Client Protocol (ACP)** that sits between human vibecoders (typing or speaking sensory descriptions, storyboard rants, or custom macros) and any downstream coding agent (`agy acp`, Claude Code, Gemini CLI, Codex, Goose). It shields the worker agent from conversational chatter and context rot by transpiling raw intent into crisp, stack-grounded engineering `CleanWorkOrder` specs, guards the working tree with non-destructive Shadow Git Checkpoints, and progressively teaches the human real domain vocabulary via faded scaffolding.

## What it is not

- **Not a replacement coding agent or IDE.** VibeBridge never edits source files (except explicit rollback to a shadow checkpoint) and never runs build/test tool loops on its own; the downstream worker agent keeps full ownership of execution, diffs, permissions, and terminal runs.
- **Not a nagging product-manager chatbot.** It does not ask clarifying questionnaires for tunable constants, speeds, colors, or feel defaults; ~90% of turns dispatch immediately with opinionated defaults shown in a 1-line Live Mirror.
- **Not an ApexOS-RS daemon or Pi kiosk.** VibeBridge is a standalone desktop/CLI developer tool. It may optionally talk to local `ApexRouter-RS` over standard OpenAI-compatible HTTP, and follows the garden's Rust engineering standards, without taking any compile-time or runtime dependency on ApexOS-RS.
- **Not a cloud SaaS or telemetry collector.** Personal vocabulary mastery and personal slang stay strictly local in SQLite; only explicit, user-committed `.vibe/pack.toml` files travel with a repository.

---

## Decisions

- **D1 — Standalone two-crate Rust workspace shipping a single binary (`vibebridge`).**
  *Why:* Separating `crates/vibebridge-core` (pure logic: radar, packs, ledger, transpiler, checkpoint) from `crates/vibebridge-cli` (ACP `Proxy.v1()`, embedded conductor, `clap` CLI) honors pure-fn testability and lets future optional crates (e.g., `vibebridge-voice`) stay out of default builds, while still giving newcomers one zero-friction `vibebridge` binary. Uses Rust edition 2024.

- **D2 — ACP v1 via `agent-client-protocol` v5.9 + embedded `agent-client-protocol-conductor` v5.9.**
  *Why:* Zero-code newcomers should never have to configure a separate conductor binary in Zed, JetBrains, or Neovim. `vibebridge wrap -- <agent-cmd> [args...]` embeds `ConductorImpl::new_agent` in-process and presents as a single standard stdio ACP agent, while `vibebridge proxy` exposes a composable `Proxy.v1()` component for multi-proxy conductor chains. `stdout` is strictly ACP JSON-RPC; all tracing goes to `stderr` or an explicit log file.
  *Note:* Promoted from initial drafts (which cited `v3.6`); updated to the live crates.io `5.9.0` API (`prepare_request_to`, `schemars = "1"`, `v1::schema`).

- **D3 — Optimistic transpilation, Live Mirror, and Hard Ambiguity Budget.**
  *Why:* Interrupting flow destroys the "vibe." `TranspileDecision` supports three outcomes:
  1. `Dispatch` (~90%): emit an instant 1-line **Live Mirror** (`SessionUpdate::Notice` if client advertises `session.notices`, else italicized `AgentThoughtChunk`), then replace the prompt with structured Markdown `CleanWorkOrder`.
  2. `Clarify` (~10%): strictly reserved for mutually exclusive architectural forks (>30s / multi-file rework); max 25 words, concrete visual A/B choice, zero unintroduced jargon; worker receives zero tokens.
  3. `RollbackOnly`: pure undo ("garbanzo, undo!") restores the latest shadow snapshot locally with zero worker tokens.
  Target proxy overhead is under 400ms via compact (<1,500 token) frontline payloads and prompt-cache-friendly static system rules.

- **D4 — Provider-agnostic `TranspilerBackend` trait with honest degradation and gated spend.**
  *Why:* Users run different fast frontline models (Gemini Flash-Lite, Claude Haiku, Groq, local Ollama/vLLM, or local `ApexRouter-RS`). All LLM HTTP calls sit behind `TranspilerBackend` (`OpenAiCompatBackend`, `GeminiBackend`, `AnthropicBackend`, plus offline `MockBackend` for deterministic tests). If no backend/API key is configured, `wrap`/`proxy` either reports the missing configuration honestly via Live Mirror and falls back to `Direct` pass-through (never hangs silently or fakes a transpile), and `dry-run` returns a clear actionable error. Unit tests never make live network calls.

- **D5 — Three-tier domain & team pack precedence (`Tier 1 -> Tier 2 -> Tier 3`).**
  *Why:* Keeps team onboarding shareable in Git while keeping individual learning curves private:
  1. **Tier 1 (Built-in):** TOML packs compiled into the binary (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`, `rage-director`), supporting `extends = [...]` inheritance and auto-activation from `radar.rs`.
  2. **Tier 2 (Repo-shared):** `.vibe/pack.toml` committed to Git so co-devs inherit project stack guardrails and `[team_lingo]`.
  3. **Tier 3 (Personal local):** `~/.local/share/vibebridge/ledger.db` (overridable via `VIBEBRIDGE_DATA_DIR`) for personal slang and individual vocabulary mastery.

- **D6 — Faded Scaffolding vocabulary engine ("Rule of One").**
  *Why:* The goal is to give newcomers superpowers *and* quietly graduate them into fluency rather than keeping them dependent forever. `ledger.db` (bundled `rusqlite`) tracks each term across `unseen -> introduced -> adopted`. Pre-transpile scanning promotes any `introduced` term to `adopted` the first time the human uses it naturally (or after `mirror_count >= 4` with rising technical density). At most **one** `unseen`/`introduced` term may be glossed per turn; `adopted` terms never get "(devs call this...)" explanations.

- **D7 — Non-destructive Shadow Git Checkpoints via system `git`.**
  *Why:* Destructive experiments ("scrap it", "hallucinate on purpose", "mega cook") need 1-second `"GARBANZO — UNDO"` safety without polluting the user's real Git history or clobbering staged hunks — and must still work in plain folders where a beginner never ran `git init`. Shelling out to system `git` (with an isolated temp `GIT_INDEX_FILE`, `write-tree`, `commit-tree`, and private ref `refs/vibebridge/checkpoints/<id>`, or bare `.vibe/shadow.git` in non-git dirs) is a sanctioned exception to pure-Rust tooling because it guarantees exact `.gitignore` and stat-cache fidelity.

- **D8 — Cancel recovery (`session/cancel`) & passive reverse breadcrumbs.**
  *Why:* Mid-flight corrections ("Wait, no — grab the ledge with hands!") fail if the proxy forgets what it just translated; stashing `AbortedTurn { raw_input, mirror_summary }` on `CancelNotification` fixes next-turn continuity. Passively tracking completed file-edit `ToolCall` / `ToolCallUpdate` events flowing `Agent -> Client` into a 3-item ring buffer (even in `Direct` mode) guarantees flipping back to `Coach` never loses track of what *"make THAT twice as bouncy"* refers to.

- **D9 — Under-2-KB Repo Radar & hostile-path confinement.**
  *Why:* Frontline latency depends on tiny input prompts. `radar.rs` uses the `.gitignore`-aware `ignore` crate to build an under-2-KB stack/shader/file cheat-sheet (`<repo_radar>`) so shader and framework references never mismatch (e.g., never emitting HLSL in a Bevy WGSL repo). Any workspace file path handled by `radar`, `packs`, or `checkpoint` is strictly confined to the workspace root (no `..` traversal or symlink escape).

- **D10 — Cerebro identity `BRIDGE` and zero-warning CI from commit 0.**
  *Why:* Cross-session continuity lives in CerebroCortex under `agent_id="BRIDGE"`. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` run in CI from commit 0 so baseline drift never accumulates.

---

## Phases

| Phase | Scope | Done when |
|-------|-------|-----------|
| **S0 — Bootstrap** | Promoted docs (`GEMINI.md`, `CHARTER.md`, `design.md`, `gotchas.md`, `BACKLOG.md`), 5 built-in `packs/*.toml`, 2-crate Rust workspace, CI workflow, initial pack-parse tests | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` all green |
| **S1 — Transparent ACP Pipe (M1)** | `vibebridge wrap -- <agent>` (embedded conductor) and `vibebridge proxy` (`Proxy.v1()`), `vibebridge.mode` config option (`coach`/`ghost`/`direct`), slash command advertisement (`/direct`, `/coach`, `/ghost`, `/peek`, `/pack`), capability detection (`session.notices`) | End-to-end integration test with in-process mock agent AND live handshake smoke test via `vibebridge wrap -- agy acp` |
| **S2 — Core Engines: Radar, Packs & Shadow Checkpoints** | `radar.rs` (<2 KB stack/shader/file scanner), `packs.rs` (3-tier merge + `extends` cycle guard + `init-pack`), `checkpoint.rs` (shadow git snapshot + undo in both git and non-git workspaces) | Unit + temp-dir integration tests verify <2 KB cap, `.gitignore` respect, pack precedence, untouched `HEAD`/index on snapshot, and clean file restoration + hallucinated-file cleanup on restore |
| **S3 — Frontline Transpiler, Live Mirror & `dry-run` (M2)** | `transpiler.rs` (`TranspileDecision`, `CleanWorkOrder`, `FRONTLINE_SYSTEM_PROMPT`, `render_worker_markdown`, `OpenAiCompatBackend` + `GeminiBackend` + `MockBackend`), `vibebridge dry-run`, Live Mirror emission, `/peek`, `CancelNotification` abort recovery, passive 3-item reverse breadcrumbs | Offline fixture tests pass for `Dispatch`/`Clarify`/`RollbackOnly` + live `vibebridge dry-run` produces valid Mirror & `CleanWorkOrder` against a real fast model |
| **S4 — Faded Scaffolding Mastery Ledger (M3)** | `ledger.rs` (bundled SQLite `vocab_mastery` + `personal_slang`), pre-prompt adoption promotion, Rule of One enforcement, `/pack promote <phrase>` writing into `.vibe/pack.toml` | Unit tests prove `unseen -> introduced -> adopted` lifecycle, Rule of One cap, and safe `.vibe/pack.toml` promotion without clobbering existing entries |
| **S5 — Live Field Verification & Hardening (M4)** | End-to-end live session via `vibebridge wrap -- agy acp` (and Zed / Claude Code if available) exercising `Coach` -> `Clarify` -> `Cancel` recovery -> `RollbackOnly` -> `Direct` breadcrumb continuity -> `/pack promote` | Documented live verification transcript + zero regressions + updated `docs/gotchas.md` |
| **S6 — Optional Voice & Prosody Companion (M5 Stretch)** | Separate optional crate `crates/vibebridge-voice` (`cpal` + `whisper-rs`) for push-to-talk + vocal volume/repetition emphasis tagging (`[emphasis: high]`) | Out of default workspace build; verified behind feature/separate binary |

---

## Deliberately out of v1

**Permanently out**
- **Direct file editing or tool execution by VibeBridge itself** — breaks clean separation between comms transpiler and worker agent.
- **Cloud-synced user telemetry or remote mastery ledger** — user learning progress is private and local-only.
- **ApexOS-RS runtime coupling** — VibeBridge must stay installable by any vibecoder with `cargo install` or a single binary download.

**Out of v1, honestly deferred**
- **Local voice & prosody daemon (`S6` / Milestone 5)** — `cpal` + `whisper-rs` brings ALSA/PipeWire and native build deps; keep the core ACP proxy 100% lean first.
- **ACP v2 protocol router (`unstable_protocol_v2`)** — wait until v2 stabilizes in `agent-client-protocol` and major editors (Zed/JetBrains/agy) ship v2 by default.
- **Native GUI / overlay window** — editor-native ACP UI (`Notice`, `AgentThoughtChunk`, `SessionConfigOption`, slash commands) covers 95% of workflows without Slint/wgpu link deps.

---

## Open questions

1. **Default frontline model configuration on first run:** Should `vibebridge` auto-probe local `ApexRouter-RS` (`http://127.0.0.1:8888/v1`) / Ollama (`http://127.0.0.1:11434/v1`) when no explicit `VIBEBRIDGE_API_KEY` or config file exists, or require explicit `VIBEBRIDGE_BASE_URL` / `~/.config/vibebridge/config.toml`? (Leaning: explicit config/env first, optional `--provider` flag, and honest notice when unconfigured — never silently send prompts to an unexpected endpoint.)
2. **Pre-turn automatic checkpoint threshold:** Should `take_safety_checkpoint` default to *every* `Dispatch` turn in `Coach` mode (ultra-safe for newcomers, sub-50ms in small repos) or only when the frontline model flags `take_safety_checkpoint = true` (or repo size exceeds a threshold)?
3. **Pack discovery vs explicit pack selection:** Should `rage-director` be opt-in (`--pack rage-director` or `.vibe/pack.toml` `extends = ["rage-director"]`) while `gamedev` / `web-vibe` / `tools-backend` / `shaders-vfx` auto-activate from `radar.rs`? (Strong yes — `rage-director`'s `suppress_worker_yapping` & streamer macros shouldn't surprise a quiet backend dev.)

---

## Amendments

- **2026-12-17** — Charter adopted from initial design drafts (`docs/plan_drafts/{1,2,3}.md`, archived in commit 0), reconciled with `agent-client-protocol` v5.9.0 / `schemars` 1.0 and `Launchpad-RS` house conventions.

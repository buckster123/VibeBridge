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

- **D4 — Three-lane frontline backend (`TranspilerBackend`) with Zero-API-Key harness support & gated spend.**
  *Why:* VibeBridge must serve newcomers/boomers on existing coding subscriptions (zero API keys, zero local GPU), local-compute builders saving subscription tokens, *and* cloud BYOK power users behind one trait:
  1. **Lane 1 — Harness / Subscription Native (Zero-API-Key Default):** Reuses the connected ACP harness's own runtime and model via an isolated ACP side-session (`session/new` -> JSON-only `session/prompt`, zero workspace tools) or official harness CLI (`agy -p --output-format json --json-schema`), keeping the main worker session clean while staying strictly inside the official harness runtime (ToS-compliant, zero API-key fumbling, matching main-agent intelligence).
  2. **Lane 2 — Local Compute:** OpenAI-compatible HTTP (`ApexRouter-RS` at `http://127.0.0.1:8888/v1`, Ollama `:11434`, llama.cpp/vLLM) to offload transpilation locally and save subscription limits.
  3. **Lane 3 — Cloud BYOK APIs:** Gemini REST (`responseSchema`), OpenAI-compatible cloud, Anthropic Messages — plus offline `MockBackend` for deterministic tests.
  If no lane is available/configured, `wrap`/`proxy` emits an honest degraded notice and passes prompts through in `Direct` mode (never hangs silently or fakes a transpile). Unit tests never fire live network calls.

- **D5 — Three-tier domain & team pack precedence (`Tier 1 -> Tier 2 -> Tier 3`).**
  *Why:* Keeps team onboarding shareable in Git while keeping individual learning curves private:
  1. **Tier 1 (Built-in):** TOML packs compiled into the binary (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`, `rage-director`), supporting `extends = [...]` inheritance and auto-activation from `radar.rs`.
  2. **Tier 2 (Repo-shared):** `.vibe/pack.toml` committed to Git so co-devs inherit project stack guardrails and `[team_lingo]`.
  3. **Tier 3 (Personal local):** `~/.local/share/vibebridge/ledger.db` (overridable via `VIBEBRIDGE_DATA_DIR`) for personal slang and individual vocabulary mastery.

- **D6 — Faded Scaffolding vocabulary engine ("Rule of One").**
  *Why:* The goal is to give newcomers superpowers *and* quietly graduate them into fluency rather than keeping them dependent forever. `ledger.db` (bundled `rusqlite`) tracks each term across `unseen -> introduced -> adopted`. Pre-transpile scanning promotes any `introduced` term to `adopted` the first time the human uses it naturally (or after `mirror_count >= 4` with rising technical density). At most **one** `unseen`/`introduced` term may be glossed per turn; `adopted` terms never get "(devs call this...)" explanations.

- **D7 — Boomer-proof, non-destructive Shadow Git Checkpoints via system `git`.**
  *Why:* Making vibe-coding genuinely boomer-proof means *"GARBANZO — UNDO!"* or `/undo` MUST always work after *any* turn, without polluting real Git history or clobbering staged hunks — and must still work in plain folders where a beginner never ran `git init`. Default policy is `CheckpointPolicy::AlwaysBeforeDispatch` in `Coach` mode (automatic shadow snapshot before every `Dispatch` turn, with bounded retention pruning e.g. latest 25 checkpoints) and `Smart` in `Ghost` mode (configurable via `--checkpoint always|smart|off`). Shelling out to system `git` (with isolated temp `GIT_INDEX_FILE` for *both* snapshot creation and restore, private ref `refs/vibebridge/checkpoints/<id>`, or bare `.vibe/shadow.git` in non-git dirs) is a sanctioned exception to pure-Rust tooling for exact `.gitignore` and index-isolation fidelity.

- **D8 — Cancel recovery (`session/cancel`) & passive reverse breadcrumbs.**
  *Why:* Mid-flight corrections ("Wait, no — grab the ledge with hands!") fail if the proxy forgets what it just translated; stashing `AbortedTurn { raw_input, mirror_summary }` on `CancelNotification` fixes next-turn continuity. Passively tracking completed file-edit `ToolCall` / `ToolCallUpdate` events flowing `Agent -> Client` into a 3-item ring buffer (even in `Direct` mode) guarantees flipping back to `Coach` never loses track of what *"make THAT twice as bouncy"* refers to.

- **D9 — Under-2-KB Repo Radar & hostile-path confinement.**
  *Why:* Frontline latency depends on tiny input prompts. `radar.rs` uses the `.gitignore`-aware `ignore` crate to build an under-2-KB stack/shader/file cheat-sheet (`<repo_radar>`) so shader and framework references never mismatch (e.g., never emitting HLSL in a Bevy WGSL repo). Any workspace file path handled by `radar`, `packs`, or `checkpoint` is strictly confined to the workspace root (no `..` traversal or symlink escape).

- **D10 — Cerebro identity `BRIDGE` and zero-warning CI from commit 0.**
  *Why:* Cross-session continuity lives in CerebroCortex under `agent_id="BRIDGE"`. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` run in CI from commit 0 so baseline drift never accumulates.

- **D11 — Modular duplex voice crate (`crates/vibebridge-voice`), Google Gemini Live API default, and boomer-proof self-onboarding.**
  *Why:* Chaotic voice prompting ("xQc mode") fails on traditional half-duplex dictation due to premature silence cutoffs, 1-second mind-changes with no barge-in, and lossy STT stripping prosody. Isolating voice in `crates/vibebridge-voice` keeps pure-Rust WebSocket (`tokio-tungstenite` + `rustls`), PipeWire/ALSA PCM transport, hardware compute scanning (`vibebridge voice doctor`), `0600` credential onboarding (`vibebridge voice setup`), and the barge-in/grace-window state machine cleanly decoupled from heavy C/ONNX `ort` conflicts. Defaults to **Google Gemini Live API** (`gemini-3.1-flash-live-preview`) when API keys are used, while supporting **xAI Grok Voice**, **OpenAI Realtime**, **Local PipeWire Smart Cascade** (`apex-stt`/`whisper-cpp` + `apex-tts` Kokoro/`pocket-tts`/`espeak-ng`), and **Local Duplex WS** (PersonaPlex/Moshi on ≥16 GB VRAM hosts) behind one pluggable `VoiceBackend` trait. Full contract pinned in [`docs/voice-design.md`](voice-design.md).

- **D12 — Dual-purpose floating audio-reactive WGSL shader overlay & Boomer Control HUD (`crates/vibebridge-overlay`).**
  *Why:* Voice-first and newcomer ("boomer-proof") workflows shine when visual feedback floats right over your IDE, game window, or browser instead of burying controls inside a terminal. Adding a dedicated `crates/vibebridge-overlay` crate built on `eframe` (`0.33`, `wgpu` + Wayland + X11, zero C system-header build deps) keeps GUI dependencies cleanly isolated from `vibebridge-core` and `vibebridge-voice`, runs `eframe` strictly on the OS main thread while the tokio voice/ACP runtime drives shared `OverlaySnapshot` state from the background, renders a 60fps audio-reactive WGSL liquid-mirror plasma orb (with a zero-GPU vector fallback via `--no-shader` or drawer toggle), and expands on click/right-click/hover into a full glassmorphic Boomer Control Drawer exposing 1:1 button parity for every TUI action (`Mute/Cut`, `Send Now`, `Stop Worker`, `Undo Garbanzo`, `Coach/Ghost/Direct`, `Allow/Deny`, hybrid text prompt, and live Mirror/transcripts). Full contract pinned in [`docs/overlay-design.md`](overlay-design.md).

- **D13 — Cross-platform native support across Linux, macOS (Apple Silicon), and Windows 11 (`S9`).**
  *Why:* Coding agents (`agy`, Claude Code, Gemini CLI, Codex, Goose) and Zed run natively on Linux, macOS, and Windows. VibeBridge keeps zero-apt-dep native Linux PipeWire (`pw-record`/`pw-play` + AMD DMIC DC-rail auto-healing) and ALSA on `cfg(target_os = "linux")`, while enabling native OS audio via `cpal` (`CoreAudio` on macOS, `WASAPI` on Windows) strictly under `cfg(not(target_os = "linux"))` so neither Linux CI nor macOS/Windows users need external audio CLIs. Hardware probes (`sysinfo` + pure-Rust `PATH` scan), terminal raw hotkeys & hidden password prompts (`crossterm`), OS-canonical config/data/Zed/app-launcher paths, `scripts/install.sh` (Linux + macOS) + `scripts/install.ps1` (Windows), and a 3-OS GitHub Actions CI & Release matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`) keep all three platforms continuously compiled, tested, and packaged.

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
| **S6a — Voice Core, Compute Doctor & Onboarding** | `docs/voice-design.md`, `crates/vibebridge-voice` (`hardware.rs`, `env.rs`, `duplex.rs`, `audio.rs`), `vibebridge voice doctor\|setup\|devices` | Unit tests for hardware tiering, `0600` env isolation, barge-in/grace-window state machine, prosody metrics + live `vibebridge voice doctor` & `devices` on laptop |
| **S6b — Pluggable Duplex Voice Backends** | `gemini_live.rs` (default cloud), `realtime_ws.rs` (Grok Voice + OpenAI Realtime), `local_cascade.rs` (PipeWire + local STT/TTS + local duplex WS) | Wire-frame unit/fixture tests + local mock WebSocket tests covering setup, audio streaming, `interrupted` playback flush, and all 5 async tool calls |
| **S6c — Live Voice-to-ACP Studio (`vibebridge voice -- <agent>`)** | Interactive Voice Studio driving wrapped ACP coding agents + terminal HUD (mic meter, grace countdown, Live Mirror, `[Space]`/`[Esc]`/`[u]` hotkeys) | Offline Voice-to-ACP integration test (barge-in cancel + shadow undo) + live laptop mic test driving `agy acp` |
| **S7a — Floating Overlay Crate & WGSL Orb Shader** | `docs/overlay-design.md`, `crates/vibebridge-overlay` (`state.rs`, `shaders/orb.wgsl`, `shader_widget.rs`, `app.rs` with transparent draggable orb, WGSL plasma/countdown shader, zero-GPU vector fallback, and hover/click/right-click Boomer Control Drawer) | Pure-fn unit tests for 64-byte `OrbUniforms` alignment, audio envelope/4-band analyzer, drawer state transitions, WGSL source validity + headless `ubuntu-latest` CI green |
| **S7b — Live `--overlay` Voice Wiring & Standalone Preview** | Wire `--overlay` & `--no-shader` into `vibebridge voice start --overlay -- <agent>` (main-thread `eframe` + background tokio voice/ACP runtime) plus standalone `vibebridge overlay` live mic preview/launcher, release binary rebuild, and README polish | Live Wayland + Radeon 840M visual/mic verification + full 60+ test workspace + CI green |
| **S8 — Boomer-Proof Install, `setup` Wizard & AGY Headline Onboarding** | `vibebridge setup` (interactive TUI + `--gui` setup drawer in `vibebridge-overlay`), harness auto-detection (`agy` headline + Claude/Gemini/Codex/Goose/Zed), safe Zed JSON wiring with backup, Linux `.desktop` app icon installer, `scripts/install.sh` (SHA-256 verified prebuilt fetcher), `.github/workflows/release.yml`, and AGY-first `README.md` with manual nerd guide | Offline tests for harness detection, Zed JSON merge/backup, `.desktop` generation + `sh -n scripts/install.sh` + live `vibebridge setup --check` & `--gui` verification + CI green |
| **S9 — Cross-Platform Portability (macOS & Windows via GHA Matrix)** | `cpal` CoreAudio/WASAPI audio backend (`#[cfg(not(target_os = "linux"))]`), cross-platform config/data paths (`%APPDATA%` / `~/Library/Application Support`), pure-Rust `PATH`/`sysinfo` hardware doctor, `crossterm` raw keys, `scripts/install.ps1`, and 3-OS CI + Release matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`) | Green 3-OS GitHub Actions CI & release artifact matrix across Linux, macOS Apple Silicon, and Windows 11 |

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

1. **ACP side-session concurrency across harnesses:** Verify empirically during S1/S3 which downstream ACP harnesses (`agy acp`, Claude Code ACP, Gemini CLI ACP, Codex ACP) allow opening an isolated second `session/new` on the same ACP connection vs requiring a separate ephemeral process or `agy -p --json-schema` fallback, and document the compatibility matrix in `docs/gotchas.md`.
2. **Pack discovery vs explicit pack selection:** Keep `rage-director` opt-in (`--pack rage-director` or `.vibe/pack.toml` `extends = ["rage-director"]`) while `gamedev` / `web-vibe` / `tools-backend` / `shaders-vfx` auto-activate from `radar.rs` (confirmed unless field usage suggests otherwise).

---

## Amendments

- **2026-12-17** — Charter adopted from initial design drafts (`docs/plan_drafts/{1,2,3}.md`, archived in commit 0), reconciled with `agent-client-protocol` v5.9.0 / `schemars` 1.0 and `Launchpad-RS` house conventions.
- **2026-12-17** — Amended **D4** (added Lane 1 zero-API-key harness-native ACP side-session / official harness CLI frontline alongside Local Compute and Cloud BYOK) and **D7** (locked boomer-proof `AlwaysBeforeDispatch` default checkpointing in `Coach` mode with bounded ref retention).
- **2026-12-17** — Added **D11** promoting S6 Voice into a first-class modular pure-Rust crate (`crates/vibebridge-voice`, slices `S6a`–`S6c`) with Google Gemini Live default, xAI Grok Voice / OpenAI Realtime, Local PipeWire Smart Cascade, `vibebridge voice doctor`/`setup`, and interruptible grace-window barge-in (`docs/voice-design.md`).
- **2026-12-17** — Added **D12** promoting **S7** (`crates/vibebridge-overlay`, slices `S7a`–`S7b`): a dual-purpose frameless transparent always-on-top floating audio-reactive WGSL shader orb (`eframe` + `wgpu` with zero-GPU vector fallback) that expands on click/right-click/hover into a full Boomer Control Drawer (`docs/overlay-design.md`).
- **2026-12-17** — Added slices **S8** (boomer-proof 1-line prebuilt installer, `vibebridge setup` TUI + GUI wizard, AGY headline integration, GitHub Releases) and **S9** (cross-platform macOS & Windows portability via `cpal`, `crossterm`, `sysinfo`, and 3-OS GitHub Actions matrix).
- **2026-12-17** — Added **D13** locking cross-platform audio (`cpal` on `cfg(not(target_os = "linux"))`, PipeWire/ALSA preserved on Linux), `sysinfo` + pure-Rust `PATH` probing, `crossterm` raw keys/hidden input, OS-canonical paths/launchers, `install.ps1`, and 3-OS GitHub Actions CI/Release verification.

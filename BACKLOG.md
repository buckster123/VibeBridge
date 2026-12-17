# VibeBridge backlog — slice ledger

> A slice gets its ✅ only when it is **tested, run live, and verified against field truth** — not merely when unit tests compile. Notes carry the date and verification evidence.

---

## v1 (Transparent ACP transpiler + coach + shadow undo)

- [x] **S0 — Bootstrap** *(2026-12-17)*: Promoted initial drafts into `GEMINI.md`, `docs/CHARTER.md`, `docs/design.md`, `docs/gotchas.md`, `BACKLOG.md`, `README.md`; authored 5 built-in `packs/*.toml`; scaffolded 2-crate Rust workspace (`vibebridge-core` + `vibebridge-cli`), CI workflow, and offline pack-schema verification tests.
- [x] **S1 — Transparent ACP Pipe (Milestone 1)** *(2026-12-17)*: Wired `vibebridge wrap -- <agent-cmd>` (in-process `ConductorImpl` + `VibeBridgeProxy`) and `vibebridge proxy` (`Proxy.v1()`), `session.notices` capability negotiation (`Notice` vs `AgentThoughtChunk` fallback), `vibebridge.mode` `SessionConfigOption` preservation across worker updates, merged slash commands (`/coach`, `/ghost`, `/direct`, `/peek`, `/undo`, `/pack`), `CancelNotification` abort stashing, and passive 3-item file-edit breadcrumbs. Verified with 12 offline unit + in-process ACP wire tests AND live `vibebridge wrap -- agy acp` handshake (also confirming `agy acp` supports concurrent second `session/new` side-sessions).
- [x] **S2 — Core Engines (Radar, Packs & Shadow Checkpoints)** *(2026-12-17)*: Implemented `radar.rs` (`.gitignore`-aware `<2 KB` stack/shader scanner + `confine_path` traversal guard + `vibebridge radar`), `packs.rs` (3-tier `resolve_packs` with `extends` cycle guard + `init_repo_pack` / `vibebridge init-pack`), and `checkpoint.rs` (non-destructive shadow Git in both Git repos and plain `.vibe/shadow.git` folders with isolated `GIT_INDEX_FILE` on create AND restore, deterministic LIFO refname sorting, bounded retention, `vibebridge checkpoint`, and live `/undo` over ACP). Verified with 22 offline/wire tests + live CLI `radar`/`init-pack`/`checkpoint` field run.
- [x] **S3 — Frontline Transpiler, Live Mirror & `dry-run` (Milestone 2)** *(2026-12-17)*: Implemented 3-lane `TranspilerBackend` (`AcpSideSession` hidden side-session with zero UI leakage + `HarnessCliBackend` (`agy --output-format json --json-schema -p`) + `OpenAiCompatBackend` + `GeminiBackend` + `AnthropicBackend` + `MockBackend`), root-object `decision_json_schema()`, balanced JSON extractors with real upstream fixtures, redacted `TranspilerConfig`, boomer-proof pre-dispatch shadow checkpointing, `Clarify`/`RollbackOnly`/`Dispatch` + `rollback_previous_turn` wire handling, `/peek`, and `vibebridge dry-run`. Verified with 29 offline/wire tests + live zero-API-key `vibebridge --provider harness-cli dry-run` producing a Bevy/WGSL `CleanWorkOrder` and Rule-of-One Live Mirror (`SDF smooth-min (smin)`).
- [x] **S4 — Faded Scaffolding Mastery Ledger (Milestone 3)** *(2026-12-17)*: Implemented `ledger.rs` (bundled SQLite `vocab_mastery` + `personal_slang` with non-null composite PK deduplication, word-boundary pre-prompt graduation, Rule of One exposure tracking, organic graduation at 4 mirrors, and workspace-scoped + global Tier-3 slang), atomic `packs::promote_slang_to_repo_pack` wired to live `/pack promote`, and `vibebridge vocab` CLI inspection. Verified with 34 offline/wire tests (26 core + 8 ACP integration) + live multi-turn `dry-run` → natural graduation → `vibebridge vocab` field run.
- [ ] **S5 — Live Field Verification & Polish (Milestone 4)**: End-to-end live field test through `vibebridge wrap -- agy acp` (and Zed / Claude Code) exercising `Coach`, `Clarify`, mid-flight `Cancel`, `RollbackOnly`, `Direct` breadcrumbs, and co-dev `.vibe/pack.toml` sharing; README Imaginarium banner (after André approval); release build & install docs.

---

## Post-v1 parking

- **S6 — Optional Voice & Prosody Companion (Milestone 5 Stretch)**: Separate optional crate `crates/vibebridge-voice` (`cpal` + `whisper-rs`) for push-to-talk + vocal volume/repetition emphasis tagging (`[emphasis: high]`) before sending prompts over ACP.
- **ACP v2 Protocol Router**: Dual v1/v2 `Proxy.protocol_router()` once ACP v2 exits `unstable_protocol_v2` and major editors adopt it.
- **Subprocess CLI Frontline Backend**: Optional `agy -p --json-schema` / local `llama-cli` frontline provider for zero-API-key local users.
- **Community Pack Registry / `vibebridge pack add`**: Pull shareable domain packs (Godot, Roblox/Luau, Audio DSP, Music/Shaders) from Git URLs.

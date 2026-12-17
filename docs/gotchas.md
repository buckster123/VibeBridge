# Gotchas — the invariant ledger

> **RULE: before modifying ANY subsystem, grep this file for it and read the matching
> entries.** These are load-bearing invariants — written after catching real API drift or
> live failures, and each ends with an explicit "don't do X" that a future change would
> otherwise walk straight into.
>
> **A newly discovered gotcha goes HERE**, not in `GEMINI.md`. Docs travel with code —
> update this file in the same PR as the change that discovered or altered an invariant.

---

## ACP Wire & `agent-client-protocol` v5.9

- **ACP `stdout` is sacred.** Everything written to `stdout` in `wrap` and `proxy` modes is parsed as ACP JSON-RPC by the editor/conductor. All `tracing` layers MUST target `std::io::stderr` (or an explicit log file) — **don't use `println!` or default `tracing_subscriber::fmt()` (which defaults to stdout) anywhere in library or proxy code.**
- **`agent-client-protocol` v5.9 has ZERO default features and pins `schemars` 1.0.** Opt explicitly into `features = ["stdio", "process", "schemars"]`, and depend on `schemars = "1"` (NOT `0.8`). Use `agent_client_protocol::v1::schema::*` and `cx.prepare_request_to(Agent, req).forward_response_to(responder)` — **don't copy pre-v5 `send_request_to` or `schemars 0.8` snippets.**
- **`SessionUpdate::Notice` requires Client capability negotiation.** Per `agent-client-protocol-schema` v1.25, agents/proxies MUST ONLY send `SessionUpdate::Notice` when the Client advertised `session.notices` during `initialize`. Always fall back to `SessionUpdate::AgentThoughtChunk` otherwise — **don't emit `Notice` unconditionally.**
- **Intercept `SetSessionConfigOptionRequest` for synthetic VibeBridge config IDs AND re-inject on every worker config update.** VibeBridge injects `vibebridge.mode` into `NewSessionResponse.config_options`; the downstream worker agent has never heard of that config ID — **don't forward `vibebridge.*` config changes downstream.** Equally important, both `SetSessionConfigOptionResponse` and `SessionUpdate::ConfigOptionUpdate` carry the *entire* list of options (replacing the client's view), so VibeBridge MUST re-inject `vibebridge.mode` on every worker update and merge `AvailableCommandsUpdate` lists so neither side clobbers the other.
- **Never `.block_task().await` inside `on_receive_*` callbacks, and propagate peer errors via `responder.respond_with_error(err)`.** `on_receive_*` runs on the ACP dispatch loop; awaiting `block_task()` there deadlocks the connection. Use `cx.prepare_request_to(Agent, req).forwarded_from(&responder).on_receiving_result(...)` and forward `Err(err)` via `responder.respond_with_error(err)` rather than returning `Err` from the callback (which terminates the connection).
- **`agy acp` side-session compatibility (verified live 2026-12-17):** `agy acp` (`--disable-telemetry`) accepts multiple concurrent `session/new` sessions on the same stdio ACP connection (returning distinct `sessionId`s with `model`, `thought_level`, and `mode` options). This validates Lane 1a (`AcpSideSessionBackend`) without spawning extra subprocesses or requiring separate API keys. Always swallow ALL `SessionNotification` updates belonging to hidden side-sessions in `proxy.rs` so zero side-session thoughts/JSON leak to the `Client`!
- **`agy --output-format json --json-schema -p` wire invariants (verified live 2026-12-17):**
  1. `-p` takes the prompt argument immediately after it (`agy --output-format json --disable-slash-commands --json-schema <schema> -p <prompt>`); placing flags after `-p` makes `-p` swallow the flag name as the prompt!
  2. `--json-schema` requires `"type": "object"` at the root; `schemars::schema_for!(TranspileDecision)` emits root `oneOf` for internally-tagged enums and is rejected — **always use `transpiler::decision_json_schema()`** for strict schema validators.
  3. Read `structured_output` FIRST from the JSON envelope (not `response`, which may contain duplicated text lines), and verify `status == "SUCCESS"`.

## Serde & TOML Config

- **`#[derive(Default)]` silently shadows `#[serde(default = "…")]` field defaults.** When a whole sub-table (like `[transpiler_behavior]`) is omitted in a TOML pack or config file, serde calls the struct's `Default::default()` instead of per-field default functions. Any `#[serde(default)]` struct with non-zero field defaults (such as `strip_emotional_filler = true` or `swarm_safety_cap = 4`) MUST `impl Default` manually to match — **don't derive `Default` on structs with custom serde field defaults.**

## Shadow Git Checkpoints

- **Shadow checkpoints MUST NEVER touch `HEAD` or the user's real `.git/index`.** Both `create_snapshot` (`git add -A`, `git write-tree`) AND `restore_latest` (`git checkout <sha> -- .` and `git ls-files`) MUST pass an isolated temporary `GIT_INDEX_FILE` (cleaned up via RAII drop guard) and never delete `.git/` or `.vibe/` — **don't run plain `git add`, `git commit`, or bare `git checkout <sha> -- .` against the user's live index.**
- **Git `creatordate` has 1-second resolution — sort shadow refs by zero-padded `refname`.** Rapid back-to-back snapshots within the same second tie on `--sort=-creatordate`. Using `turn-{millis:016}-{seq:06}` IDs with `--sort=-refname` guarantees deterministic LIFO undo ordering and exact retention pruning — **don't rely on `--sort=-creatordate` alone.**

## SQLite Mastery Ledger

- **SQLite `PRIMARY KEY` / `UNIQUE` treats `NULL != NULL`.** In `personal_slang(phrase, workspace_hash)`, represent global slang with `workspace_hash TEXT NOT NULL DEFAULT ''` (empty string) rather than `NULL` so `ON CONFLICT(phrase, workspace_hash)` actually deduplicates global entries — **don't use nullable columns in composite SQLite primary keys.**

## Full-Duplex Voice (`vibebridge-voice`)

- **Gemini Live `BidiGenerateContent` WebSocket auth requires `?key=` query param, NOT `x-goog-api-key` header.** Google's REST endpoints accept `x-goog-api-key`, but the `BidiGenerateContent` WebSocket upgrade rejects header-only auth with "Method doesn't allow unregistered callers". Build the `?key=` URL only right before `connect_async`, NEVER log the URL, and ALWAYS pass connection errors through `sanitize_secret()` — **don't switch Gemini Live WS to `x-goog-api-key` header alone or log raw WS URLs.**
- **Gemini Live `BidiGenerateContent` frequently sends JSON inside WebSocket `Binary` frames.** Always handle BOTH `Message::Text` AND UTF-8 `Message::Binary` in the WS receive loop — **don't ignore `Message::Binary` frames.**
- **`apex-tts` (Kokoro) returns 24 kHz `WAVE_FORMAT_EXTENSIBLE` (`0xFFFE`, 40-byte `fmt `) IEEE float32 WAV (subformat `3`), NOT PCM16 (`1`).** Always decode WAV bytes with `audio::decode_wav_to_pcm16_24k_mono()` (handles PCM16 + IEEE float32 + `0xFFFE` extensible subformat + channel downmix + resampling to 24 kHz `s16le`) — **don't strip 44 header bytes or assume format tag `1` only.**
- **xAI Grok Voice & OpenAI Realtime default to 24 kHz PCM16 input, while VibeBridge mic capture is universally 16 kHz.** Always upsample 16 kHz -> 24 kHz via `audio::resample_pcm16_mono()` inside `realtime_ws.rs` before `input_audio_buffer.append` — **don't stream raw 16 kHz PCM into a 24 kHz Realtime session.**
- **Rust 1.100+ clippy enforces `clippy::chunks_exact_to_as_chunks` and `cargo::unused_dependencies`.** Use `slice.as_chunks::<N>()` instead of `slice.chunks_exact(N)` for constant sizes, and keep every crate `Cargo.toml` free of unused dependencies.
- **Xiph RNNoise (`nnnoiseless`) expects 48 kHz `f32` samples scaled to `[-32768.0, 32767.0]`, NOT `[-1.0, 1.0]`, and `default-features = false`.** Passing `[-1.0, 1.0]` floats makes RNNoise treat speech as `-96 dB` silence (`vad_prob = 0.0`). Leaving default features on pulls `clap 3`/`hound`/`dasp` CLI deps — always use `nnnoiseless = { version = "0.5", default-features = false }`.
- **Bare-laptop speakers cause infinite self-interruption loops in Gemini Live / Grok Realtime without echo gating.** Always gate outbound mic frames to digital silence while `speaker_busy_until` (+ 400ms room-reverb tail) is active unless `--headphones` is passed (with `[Space]` providing instant `<20ms` manual barge-in).
- **AMD Ryzen AI 300 Linux DMIC (`acp-pdm-mach`) can default to a `-32768` DC rail while `Mic2` is healthy, and `pw-record --target` requires `node.name` (not numeric PipeWire ID).** Always run `select_healthy_capture_device()` on PipeWire startup and pass `node.name` to `pw-record --target`.

## Floating Overlay (`vibebridge-overlay`, `eframe` + `wgpu`)

- **`eframe = { default-features = false, features = ["wgpu", ...] }` does NOT activate `wgpu`'s platform backends (`vulkan`/`metal`/`dx12`/`wgsl`)!** Because `eframe` gates `egui-wgpu/default` inside `eframe`'s `default` feature, disabling `default-features` compiles cleanly yet panics at runtime with *"No wgpu backend feature that is implemented for the target platform was enabled."* Always depend directly on `wgpu = "27"` (default features enabled) in `crates/vibebridge-overlay/Cargo.toml` — **don't rely on `eframe`'s `wgpu` feature flag alone.**
- **`eframe::run_native` MUST run on the OS main thread.** Never wrap `main()` in `#[tokio::main]` when launching `--overlay` or `vibebridge overlay`; construct a multi-thread `tokio::runtime::Runtime` explicitly, spawn background voice/ACP tasks on it, and run `run_overlay_native()` directly on `main()`.

## Cross-platform (`S9` — Linux + macOS + Windows)

- **Keep `cpal` strictly under `[target.'cfg(not(target_os = "linux"))'.dependencies]`.** On Linux, `cpal` pulls `alsa-sys` (which requires `libasound2-dev` C headers on `ubuntu-latest`), whereas Linux already has field-proven PipeWire (`pw-record`/`pw-play` + DC-rail DMIC auto-healing) and ALSA CLI support with zero C build dependencies. macOS (CoreAudio) and Windows (WASAPI) compile `cpal` natively with zero external tools.
- **`cpal 0.18` breaking API notes:** `SampleRate` is a `u32` type alias (NOT a newtype struct `.0`), `DeviceTrait::build_input_stream` / `build_output_stream` take `StreamConfig` by value (NOT `&StreamConfig`), and human device names come from `device.to_string()` / `device.description()` (NOT `device.name()`). Also keep `cpal::Stream` owned inside a dedicated `std::thread::spawn` audio thread because `cpal::Stream` is `!Send` on CoreAudio/WASAPI.
- **Keep `eframe` `wayland`/`x11` features strictly under Linux target dependencies** (`crates/vibebridge-overlay/Cargo.toml`) so macOS (AppKit/Metal) and Windows (Win32/DX12) stay lean and free of Linux display feature drift.
- **Windows PATH binary lookups MUST check `.exe`, `.cmd`, and `.bat` extensions** because Node/npm-distributed coding agents (`claude.cmd`, `gemini.cmd`, `codex.cmd`) ship as `.cmd` shims on Windows while native binaries (`agy.exe`, `git.exe`) ship as `.exe`.
- **Never pass raw `Path::canonicalize()` paths to Git for Windows (`git.exe`).** Rust's `canonicalize()` emits NT verbatim `\\?\C:\...` prefixes on Windows which Git for Windows rejects with `fatal: not a git repository`. Always use `vibebridge_core::radar::canonicalize_clean()` which strips `\\?\` / `\\?\UNC\` cleanly.
- **Always pass `-c core.autocrlf=false` to Shadow Git commands.** Git for Windows defaults to `core.autocrlf=true`, which silently rewrites LF -> CRLF during `git checkout` on `/undo` unless explicitly disabled per command in `CheckpointManager::base_git()`.

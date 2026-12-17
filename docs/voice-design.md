# VibeBridge Voice — Architecture & Duplex Wire Contract (`docs/voice-design.md`)

> **Contract-first rule:** Pin the voice state machine, hardware compute tiers, audio PCM formats, WebSocket protocols, and secrets/onboarding rules here *before* writing code. Where this document disagrees with `docs/CHARTER.md`, `D1`–`D11` win.

---

## 1. Mission: Surviving "xQc Chaos-Mode" Without Losing Flow

Standard coding-agent dictation tools assume *"press record → speak calmly → press send."* High-energy or fast-thinking creators fail on four predictable failure modes:

1. **Premature silence cutoff:** Crude decibel-VAD fires a half-finished sentence when the speaker pauses 500ms to think.
2. **1-second mind change ("wait no!"):** Dictation dumps text straight into the coding agent; by the time the human yells *"WAIT NO, DO THIS INSTEAD!"*, the worker is already 10 tool calls deep.
3. **Lossy STT mangling slang & prosody:** Plain STT turns *"coyote time"* / *"hitstop"* / *"smin"* into gibberish and strips vocal urgency.
4. **Ambient yelling / hot-mic leaks:** Thinking aloud or talking to someone else accidentally fires prompts into the coding worker.

VibeBridge solves all four in a dedicated pure-Rust crate **`crates/vibebridge-voice`** (keeping zero heavy C/ONNX `ort` version conflicts in the workspace):

---

## 2. Duplex Barge-In & Interruptible Grace-Window State Machine (`duplex.rs`)

Works identically across **Cloud Full-Duplex** (Gemini Live, Grok Voice, OpenAI Realtime) and **Local Smart Cascade**:

```text
                speech / PTT press
  ┌─────────┐ ─────────────────────► ┌───────────┐
  │  Idle   │                        │ Listening │◄──────────────────────┐
  └─────────┘ ◄───────────────────── └─────┬─────┘                       │
       ▲          cancel / empty           │ end-of-turn / PTT release   │
       │                                   ▼                             │
       │                          ┌──────────────────┐   barge-in during │
       │  cancel / "never mind"   │     Staging      │   grace window    │
       ├──────────────────────────│ (grace_ms=1200)  │───────────────────┘
       │                          └────────┬─────────┘   (amend/merge — 0 worker tokens!)
       │                                   │ countdown expires / [Enter]
       │                                   ▼
       │                          ┌──────────────────┐   "STOP/WAIT NO"/speech
       │  worker EndTurn          │    Dispatched    │───────────────────┐
       ├──────────────────────────│ (ACP executing)  │                   │
       │                          └──────────────────┘                   ▼
       │                                                       ┌──────────────────┐
       │                                                       │   Interrupting   │
       └───────────────────────────────────────────────────────│ flush TTS (<20ms)│
                   re-enter Listening with AbortedTurn         │ ACP session/cancel│
                                                               └──────────────────┘
```

### Key Behavioral Guarantees
- **Instant Playback Kill (`<20ms`):** Any barge-in event (Gemini `serverContent.interrupted`, Grok/OpenAI `input_audio_buffer.speech_started`, local energy spike, or `[Space]`/`[Esc]`) immediately drops/kills active speaker output.
- **Staging Grace Window (default `1200ms`, configurable `--grace-ms 0..5000`):** After utterance completion, VibeBridge shows/speaks the 1-line Live Mirror and counts down briefly. If the user speaks again during `Staging`:
  - **Cancel phrases** (`"cancel"`, `"never mind"`, `"scratch that"`, `"wait stop"`, `"abort"`) discard the staged utterance completely (**zero worker tokens**).
  - **Corrections/additions** (`"wait no, make it red"`, `"and add sparkles"`) merge into the staged buffer and restart cleanly (**zero worker tokens**).
- **Acoustic Prosody Emphasis Tagging (`ProsodyMetrics`):** Computes RMS dBFS, peak amplitude, and active speech energy ratio over 16 kHz PCM16 frames, tagging high-intensity utterances (`[emphasis: high]`) so the frontline transpiler applies bold 2x–5x changes instead of timid 10% nudges.
- **Mid-Flight Worker Interrupt:** Barge-in during `Dispatched` immediately fires ACP `session/cancel`, stashes `AbortedTurn`, and feeds the user's immediate spoken correction into the next turn (paired with boomer-proof Shadow Git undo when requested).

---

## 3. Pluggable Voice Engines (`VoiceBackend` — 4 Lanes)

All voice backends implement one extensible async trait so future models drop right in without touching the ACP proxy or CLI HUD:

| Lane | Backend ID | Protocol / Transport | Default Model | Barge-In & Prosody |
|------|------------|----------------------|---------------|--------------------|
| **Cloud Default (#1)** | `gemini-live` | `BidiGenerateContent` WebSocket (`tokio-tungstenite` + `rustls`), `16 kHz` PCM16 in / `24 kHz` PCM16 out | `gemini-3.1-flash-live-preview` (fallback `gemini-2.5-flash-native-audio-preview-12-2025`) | Native `START_OF_ACTIVITY_INTERRUPTS` (`serverContent.interrupted`), hears vocal tone directly, **async tool calls** (`dispatch_work_order`, `cancel_active_turn`, `undo_last_turn`, `switch_mode`, `promote_slang`) |
| **Cloud Alt (#2)** | `grok-live` | `wss://api.x.ai/v1/realtime` (`Authorization: Bearer`) | `grok-voice-latest` (`eve`/`ara`/`rex`/`sal`/`leo`) | Native `server_vad` + `input_audio_buffer.speech_started` barge-in + identical 5 tool declarations |
| **Cloud Alt (#3)** | `openai-realtime` | `wss://api.openai.com/v1/realtime` (shared Realtime WS codec with `grok-live`) | `gpt-realtime` | Native `server_vad` + identical 5 tool declarations |
| **Local Tier A (Laptop CPU/iGPU)** | `local` | PipeWire `pw-record`/`pw-play` (or ALSA `arecord`/`aplay`) + `DuplexController` + local STT (`apex-stt` `:8771` / `whisper-cpp` / OpenAI-compat `/v1/audio/transcriptions`) + VibeBridge 3-lane Transpiler + local TTS (`apex-tts` Kokoro `:8770` / `pocket-tts` / `espeak-ng`) | `ggml-base.en` / `whisper-turbo` + `Kokoro-82M` / `Pocket-TTS` | Local energy/prosody VAD + interruptible 1.2s grace window + `<20ms` playback kill; zero cloud spend |
| **Local Tier B (≥16 GB VRAM GPU Box)** | `local-duplex-ws` | Local full-duplex WebSocket bridge (`VIBEBRIDGE_LOCAL_VOICE_WS`) for PersonaPlex-7B / Kyutai Moshi / Unmute | Server-configured | True full-duplex local STS; only recommended by `doctor` when ≥16 GB VRAM or explicit URL is detected |

### Shared Live Voice Tool Contract (Cloud Full-Duplex Lanes)
Both `gemini-live` and `grok-live` / `openai-realtime` expose the exact same 5 async tool declarations so the live voice coach stays non-blocking while the coding worker runs:

1. `dispatch_work_order`: `{ live_mirror, objective, target_files_or_modules[], technical_spec[], guardrails_and_constants[], verification_criteria[], take_safety_checkpoint, rollback_previous_turn, terse_execution_only, surfaced_vocab_term? }` → creates boomer-proof shadow checkpoint, emits Live Mirror, updates SQLite mastery ledger, and dispatches `CleanWorkOrder` to the wrapped ACP worker.
2. `cancel_active_turn`: `{ reason }` → sends ACP `session/cancel` to worker and stashes `AbortedTurn`.
3. `undo_last_turn`: `{ reason }` → restores latest Shadow Git checkpoint locally (`CheckpointManager::restore_latest()`).
4. `switch_mode`: `{ mode: "coach" | "ghost" | "direct" }` → updates active VibeBridge mode.
5. `promote_slang`: `{ phrase, technical_spec }` → atomically promotes team slang into `.vibe/pack.toml`.

---

## 4. Boomer-Proof Hardware Scanner & Self-Setup (`hardware.rs` & `env.rs`)

### Compute & Audio Probing (`vibebridge voice doctor`)
Automatically inspects without mutating system state:
- **CPU:** physical/logical core count & model name (`/proc/cpuinfo` / `std::thread::available_parallelism`).
- **RAM:** total & available GiB (`/proc/meminfo` on Linux).
- **GPU & Dedicated VRAM:** `nvidia-smi`, `rocm-smi` (distinguishing integrated GPUs like Radeon 840M with <4 GiB dedicated VRAM from discrete 16–24+ GiB cards!), and `vulkaninfo` fallback.
- **Audio Stack:** `pw-record` / `pw-play` (PipeWire — preferred on Linux desktop to avoid ALSA "device busy" traps), `arecord` / `aplay` (ALSA), `wpctl` / `pactl` device listing.
- **Local Voice Sidecars:** loopback TCP/HTTP probe (short 300ms timeout) for `apex-stt` (`127.0.0.1:8771`), `apex-tts` (`127.0.0.1:8770`), `pocket-tts`, `whisper-cpp`, and `espeak-ng`.
- **Voice Credentials (Redacted):** checks env vars (`VIBEBRIDGE_VOICE_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`, `OPENAI_API_KEY`) and `~/.config/vibebridge/env` (never prints secret values — only presence, length, and source!).

### Recommendation Matrix (`HardwareProfile::recommend()`)
1. **If `GEMINI_API_KEY` is configured** → recommend **`gemini-live`** (Google API default: best barge-in, native prosody, zero GPU needed).
2. **Else if `XAI_API_KEY` is configured** → recommend **`grok-live`**.
3. **Else if `OPENAI_API_KEY` is configured** → recommend **`openai-realtime`**.
4. **Else if `VIBEBRIDGE_LOCAL_VOICE_WS` is set or discrete GPU VRAM ≥ 16 GiB** → recommend **`local-duplex-ws`** (PersonaPlex-7B / Kyutai Unmute) alongside `gemini-live` onboarding hint.
5. **Else if local STT (`apex-stt` or `whisper-cpp`) is ready and CPU ≥ 4 cores / RAM ≥ 8 GiB** → recommend **`local`** (PipeWire Smart Cascade) alongside `gemini-live` onboarding hint.
6. **Else (fresh newcomer machine, zero keys, zero local STT)** → recommend **`gemini-live`** with a friendly, plain-English step-by-step guide pointing to Google AI Studio (`https://aistudio.google.com/apikey`), xAI Console (`https://console.x.ai`), OR local `whisper-cpp` + `pocket-tts`/`espeak-ng`, and invite them to run **`vibebridge voice setup`**.

### Safe Credential Storage (`~/.config/vibebridge/env`)
- Stored strictly outside any git workspace at `${XDG_CONFIG_HOME:-$HOME/.config}/vibebridge/env` (overridable via `VIBEBRIDGE_CONFIG_DIR`).
- Created/updated with strict **`0600` Unix permissions** (owner read/write only) using atomic temp-file + rename.
- Plain `KEY=VALUE` format (no `export`), preserving unknown keys on additive updates.
- **Precedence:** CLI flags > process environment variables > `~/.config/vibebridge/env`.

---

## 5. Audio Format Standard (`audio.rs`)

- **Capture (Mic → Engine):** `16,000 Hz`, `1 channel` (mono), signed 16-bit little-endian PCM (`s16le`), 20ms frames (`320 samples` = `640 bytes/frame`). Matches Gemini Live, Grok Voice, OpenAI Realtime, Whisper, and Smart Turn directly with zero resampling!
- **Playback (Engine → Speaker):** `24,000 Hz`, `1 channel` (mono), `s16le` PCM (native output format of Gemini Live, Grok Voice, OpenAI Realtime, and Kokoro-82M!).
- **Linux Desktop Transport:** Prefers native PipeWire (`pw-record --format s16 --rate 16000 --channels 1 -` / `pw-play --raw --format s16 --rate 24000 --channels 1 -`), falling back to ALSA (`arecord` / `aplay`), with instant child-process kill/respawn on barge-in (`<20ms` silence).
- **Observability:** `vibebridge voice devices` enumerates capture & playback devices honestly (honoring `Launchpad-RS/docs/sharp-edges.md`).

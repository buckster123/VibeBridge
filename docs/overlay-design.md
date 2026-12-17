# VibeBridge Floating Overlay — WGSL Shader & Boomer Control HUD Contract (`docs/overlay-design.md`)

> **Contract-first rule:** Pin the thread model, `OverlaySnapshot` / `OverlayAction` data flow, WGSL uniform layout, interaction states, and zero-GPU fallback here *before* writing code. Where this document disagrees with `docs/CHARTER.md`, `D1`–`D12` win.

---

## 1. Mission: Dual-Purpose Floating Visual Feedback + Boomer-Proof Control Center

Terminal hotkeys are awesome for CLI power users, but visual newcomers and hands-free vibecoders benefit massively from a **draggable, always-on-top desktop widget** floating neatly beside their IDE, game engine, or browser:

1. **Glanceable Ambient Feedback (Compact Orb — `116 × 116 px`):**
   - A 60fps real-time audio-reactive **WGSL liquid-mirror plasma orb** (or sleek zero-GPU vector fallback via `--no-shader` / in-UI toggle) showing at a glance whether VibeBridge is idle, hearing your voice, counting down the 1.2s mind-change grace window, speaking back, cooking in the coding agent, or executing an instant barge-in cancel.
   - Drag anywhere on the orb to dock it wherever you please on any monitor (`ViewportCommand::StartDrag` — native Wayland + X11 + Windows + macOS).
   - Brief translucent 1-line **Live Mirror toast** floats seamlessly when a prompt is transpiled so you learn engineering vocabulary without leaving your game/editor.

2. **Boomer-Proof Control Drawer (Expanded Popover — `360 × 456 px`):**
   - Opens on **left-click** or **right-click** on the orb (plus an optional **Hover-Expand** toggle and **📌 Pin Open** toggle).
   - Exposes **1:1 big-button parity** for every TUI interaction:
     - **`🎙️ Mute` / `🔇 Cut Coach`** (`Space`) — instant `<20ms` coach audio cut or mic mute toggle
     - **`🚀 Send Now`** (`Enter`) — dispatches staged prompt immediately
     - **`🛑 Stop Worker`** (`Esc`) — fires instant ACP `session/cancel`
     - **`⏪ Undo Garbanzo`** (`u`) — restores latest Shadow Git checkpoint (0 worker tokens)
     - **Mode Switcher (`Coach` | `Ghost` | `Direct`)** — live-switches `vibebridge.mode` over ACP
     - **Inline Permission Card (`🔐 Allow` / `Deny`)** — appears automatically when the wrapped coding agent requests tool permission
     - **Hybrid Quick-Type Box** — type a prompt directly from the widget alongside voice
     - **Visual & Audio Toggles** — `✨ GPU Shader` ON/OFF (live swap between WGSL and vector orb), `🖱️ Hover Open` ON/OFF, `📌 Pin` ON/OFF, `✕ Quit` clean shutdown.

---

## 2. Thread & Ownership Model (OS Main-Thread Safe)

`winit` / `eframe` requires GUI event loops to run on the **OS main thread** on Wayland, macOS, and Windows:

```text
  OS Main Thread (`eframe::run_native`)
    │  reads `Arc<Mutex<OverlaySnapshot>>` @ 60fps (20fps idle)
    │  renders `orb.wgsl` via `egui_wgpu::Callback` (or vector fallback)
    │  emits `OverlayAction` -> `tokio::sync::mpsc::Sender<OverlayAction>`
    ▼
  Background Tokio Multi-Thread Runtime (`vibebridge-cli`)
    │  runs `spawn_voice_engine` + `spawn_acp_voice_bridge` + `MicCaptureStream`
    │  updates `OverlaySnapshot` (phase, 4-band audio energy, dBFS, vad_prob,
    │    staging countdown, Live Mirror, transcripts, pending permission)
    │  executes `OverlayAction` via the exact same `VoiceControlKey` pipeline!
```

- **Zero deadlock invariant:** Never hold the `OverlaySnapshot` mutex across any `.await` or GPU draw call; clone/read the compact snapshot into a local value at the top of `App::update()`.
- **Clean shutdown invariant:** Closing the window or clicking `Quit` sends `OverlayAction::Quit` so the background tokio runtime flushes audio, restores checkpoints cleanly, and closes the ACP worker before the process exits.

---

## 3. Audio-Reactive WGSL Shader Uniform Contract (`shaders/orb.wgsl`)

Single 64-byte `#[repr(C)]` uniform buffer (`bytemuck::Pod + Zeroable`, strictly 16-byte aligned for WGSL `uniform` layout):

| Offset | Type | Field | Meaning |
|--------|------|-------|---------|
| `0..16` | `vec4<f32>` | `time_env` | `(time_secs, mic_rms_smooth, coach_rms_smooth, vad_prob)` |
| `16..32` | `vec4<f32>` | `bands` | `(sub_low, low_mid, high_mid, air_energy)` normalized `0.0..1.0` |
| `32..48` | `vec4<f32>` | `state_params` | `(phase_id, staging_progress_0_to_1, emphasis_boost, flash_intensity)` |
| `48..64` | `vec4<f32>` | `viewport` | `(width_px, height_px, hover_0_to_1, muted_0_to_1)` |

### Phase ID Color & Motion Language
- `0.0` **`Idle`**: serene indigo/violet slow breathing mirror core.
- `1.0` **`Listening`**: electric cyan ↔ violet plasma waves; shifts toward molten gold/orange as `emphasis_boost` rises during high-energy speech.
- `2.0` **`Staging`**: glowing amber radial countdown ring smoothly draining along the circumference (`staging_progress_0_to_1`: `1.0 -> 0.0`).
- `3.0` **`CoachSpeaking`**: luminous teal/aqua harmonic rings driven by `coach_rms_smooth`.
- `4.0` **`WorkerCooking`**: emerald orbital rotation signaling active downstream ACP execution.
- `5.0` **`Interrupting`**: sharp crimson shockwave ring (`flash_intensity` decaying over 350ms).

---

## 4. Headless CI & Potato-Machine Guarantees

- `eframe = { version = "0.33", default-features = false, features = ["default_fonts", "wgpu", "wayland", "x11"] }` loads Wayland/X11/Vulkan dynamically (`dlopen`) — compiles cleanly on headless GitHub Actions `ubuntu-latest` with zero apt packages.
- All pure logic (`OverlaySnapshot`, `OrbUniforms` 64-byte layout check, 4-band PCM16 analyzer, state transitions, and WGSL source contract tests) runs offline under `cargo test --workspace` with zero display server required.
- Passing `--no-shader` (or clicking `✨ Shader` OFF in the drawer) switches instantaneously to a crisp pure-`egui` vector orb using virtually 0% GPU.

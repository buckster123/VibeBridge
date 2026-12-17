<div align="center">

<img src="assets/banner.jpg" alt="VibeBridge" width="100%">

<h1>VibeBridge</h1>

<p><strong>Turn chaotic voice & sensory vibes into crisp engineering specs — without losing your coding agent.</strong><br>
A transparent, single-binary Rust ACP proxy that transpiles raw creative intent, protects your files with boomer-proof shadow checkpoints, and quietly teaches real engineering vocabulary.</p>

<p>
<img alt="license" src="https://img.shields.io/badge/license-Apache--2.0-blue">
<img alt="rust" src="https://img.shields.io/badge/rust-2024-orange?logo=rust&logoColor=white">
<img alt="ci" src="https://img.shields.io/github/actions/workflow/status/buckster123/VibeBridge/ci.yml?label=ci">
<img alt="status" src="https://img.shields.io/badge/status-v0.5%20%C2%B7%20live-brightgreen">
<img alt="platforms" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-informational">
</p>

</div>

---

> [!NOTE]
> VibeBridge speaks standard **Agent Client Protocol (ACP v1)** over stdio. Your downstream coding agent (`agy acp`, Claude Code, Gemini CLI, Codex, Goose) keeps 100% ownership of file edits, diffs, permissions, and terminal commands — it just stops drowning in conversational chatter. **Zero API keys required** when wrapping an ACP harness that supports concurrent sessions (verified live on `agy acp`).

## What it is

Newcoming vibecoders often have 20/20 taste for how a game, shader, or web app *should feel* ("less unfair ledge jumps", "thick liquid glass bending stuff behind it", "hits feel like wet noodles"), without knowing the exact engineering vocabulary (`coyote time`, `screen-space refraction`, `hitstop`).

VibeBridge sits transparently between your ACP editor (Zed, JetBrains, Neovim, voice frontends) and your coding agent:

- **Optimistic Prompt Transpiler (3 Lanes):** Compiles plain sensory descriptions into structured, stack-grounded `CleanWorkOrder` specs (~90% immediate dispatch with opinionated defaults; only pauses to ask a visual A/B question on genuine structural forks).
- **1-Line Live Mirror & Faded Scaffolding:** Shows `🪞 Translating "ledge jumps feel less unfair" → adding a 120ms post-ledge jump grace window (devs call this **coyote time**).` — introducing at most **one** term per turn (Rule of One), and automatically fading explanations once you start using the term naturally (persisted locally in SQLite).
- **Boomer-Proof "Undo Garbanzo" Checkpoints:** Automatically captures non-destructive Shadow Git snapshots before every `Coach` dispatch under private refs (`refs/vibebridge/checkpoints/*`, or `.vibe/shadow.git` in plain folders with zero `git init`) without touching `HEAD` or staged hunks, so `/undo` or *"garbanzo, undo!"* rewinds bad turns in milliseconds.
- **Full-Duplex Barge-In Voice Companion (`vibebridge voice`):** Built to survive chaotic, high-energy voice prompting ("xQc mode") across **Linux (PipeWire/ALSA + DC-rail healing), macOS (native CoreAudio), and Windows 11 (native WASAPI)** — pure-Rust RNNoise neural denoiser/VAD (`nnnoiseless`), bare-laptop speaker echo-guard (plus `--headphones` open talk-over), `<20ms` playback kill on barge-in, an interruptible 1.2s staging grace window, acoustic prosody emphasis tagging (`[emphasis: high]`), mid-flight ACP `session/cancel` + Shadow Git undo, hardware self-discovery (`voice doctor`), and pluggable **Google Gemini Live** (API default), **xAI Grok Voice**, **OpenAI Realtime**, and **100% Local Smart Cascade** backends.
- **Floating Audio-Reactive WGSL Shader Orb & Boomer Control HUD (`--overlay` / `vibebridge overlay`):** Draggable, frameless always-on-top desktop widget featuring a 60fps WGSL liquid-mirror plasma orb (Vulkan/Metal/DX12 via `wgpu`, plus zero-GPU vector fallback via `--no-shader` or in-UI toggle), floating 1-line Live Mirror toast pills, and a click/right-click/hover expandable Boomer Control Drawer with big-button parity for every TUI action (`Mute/Cut`, `Send Now`, `Stop Worker`, `Undo Garbanzo`, `Coach/Ghost/Direct`, inline `Allow/Deny`, hybrid quick-type, and a built-in `⚙ Setup` tab).
- **Boomer-Proof Cross-Platform Installer & Onboarding (`vibebridge setup`):** 1-line SHA-256 verified installers for **Linux, macOS Apple Silicon, and Windows 11** + built-in TUI and visual GUI (`vibebridge setup --gui`) onboarding wizard that auto-detects **Antigravity (`agy`)** and sibling ACP harnesses, probes mic & GPU health, stores voice API keys (`chmod 0600`), safely wires Zed (`--wire-zed` with automatic `.bak` backup), and installs a native desktop launcher (`.desktop` on Linux, `.app` bundle on macOS, Start Menu shortcut on Windows via `--install-desktop`).
- **Shareable Team Packs:** Ships 5 built-in TOML domain packs (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`, `rage-director`) and auto-merges repo-committed `.vibe/pack.toml` so friends inherit your project's slang and architecture guardrails instantly.

## Install

### Option A — 1-Line Boomer Install (No Rust Toolchain Required)

**Linux (`x86_64`) & macOS (Apple Silicon `arm64`):**

```sh
curl -fsSL https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.sh | sh
```

**Windows 11 (`x64`, PowerShell — no Admin/UAC needed):**

```powershell
irm https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.ps1 | iex
```

What the installer does (zero hidden `sudo` / Admin elevation):
1. Downloads the latest prebuilt `vibebridge` binary from GitHub Releases and verifies its **SHA-256** checksum.
2. Installs into `~/.local/bin/vibebridge` (Linux/macOS) or `%LOCALAPPDATA%\VibeBridge\bin\vibebridge.exe` (Windows, auto-added to User `PATH`).
3. Launches the guided **`vibebridge setup`** onboarding wizard (or run `vibebridge setup --gui` anytime for the visual floating Setup Drawer!).

> [!NOTE]
> `v0.4.0` shipped as the Linux-first prebuilt release; prebuilt macOS Apple Silicon & Windows 11 release assets are built automatically by the 3-OS release pipeline starting with `v0.5.0`.

### Option B — Manual / Nerdy Step-by-Step Install (Build from Source)

Prefer building everything yourself (or running on another architecture)? Only Rust `1.88+` and `git` are needed:

```sh
# Fast one-liner via Cargo (installs `vibebridge` into ~/.cargo/bin)
cargo install --git https://github.com/buckster123/VibeBridge vibebridge-cli

# Or clone & build the single standalone release binary manually
git clone https://github.com/buckster123/VibeBridge
cd VibeBridge
cargo build --release --workspace
install -Dm755 target/release/vibebridge ~/.local/bin/vibebridge

# Inspect your environment without prompts
vibebridge setup --check
```

## Quick Start — Headline Integration: Antigravity CLI (`agy`)

### 1. Run Guided Onboarding (TUI or Visual GUI)

```sh
# Interactive terminal wizard (auto-detects `agy`, checks mic, saves keys chmod 0600, wires Zed + app icon)
vibebridge setup

# Or open the visual Boomer Setup GUI directly (floating orb + click-to-configure Setup Drawer)
vibebridge setup --gui

# One-shot automation flags (non-interactive)
vibebridge setup --check            # Diagnostics only (zero mutation)
vibebridge setup --wire-zed         # Safely register VibeBridge (AGY) in ~/.config/zed/settings.json (.bak backup)
vibebridge setup --install-desktop  # Add clickable "VibeBridge Voice" icon to your Linux app menu
```

### 2. Launch Voice + Floating WGSL Shader Orb with `agy`

```sh
# Full-duplex voice + 60fps audio-reactive orb wrapping Antigravity CLI (`agy`)
vibebridge --pack rage-director voice start --overlay -- agy acp --disable-telemetry

# Or start in a fresh test folder (`--create-cwd` creates it automatically)
vibebridge --pack rage-director voice start --overlay --cwd /tmp/vibe-test --create-cwd -- agy acp --disable-telemetry
```

### 3. Text-Only ACP Wrap (Zero API Keys — Uses Your `agy` Subscription)

```sh
# Antigravity CLI (`agy acp`) — uses your existing harness subscription via hidden ACP side-session
vibebridge wrap -- agy acp --disable-telemetry

# Optional: add streamer/game-director macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`)
vibebridge --pack rage-director wrap -- agy acp --disable-telemetry
```

**Manual Zed Configuration** (if you prefer editing `~/.config/zed/settings.json` by hand instead of `vibebridge setup --wire-zed`):

```json
{
  "agent_servers": {
    "VibeBridge (Antigravity CLI (AGY))": {
      "command": "vibebridge",
      "args": ["wrap", "--", "agy", "acp", "--disable-telemetry"]
    }
  }
}
```

Other supported ACP harnesses slot right in after `--` (`claude acp`, `gemini --experimental-acp`, `codex acp`, `goose acp`), or slot VibeBridge into an existing multi-proxy ACP conductor chain with `vibebridge proxy`.

### 4. Test Transpilation Right in Your Terminal (`dry-run`)

```sh
# Zero-API-key using local `agy` runtime
vibebridge --provider harness-cli dry-run "make a crusty PS1 spinning crystal with melty lava blobs inside"

# Local compute (ApexRouter-RS on :8888, Ollama on :11434, vLLM, etc.)
vibebridge --provider openai-compat --base-url http://127.0.0.1:11434/v1 --model qwen2.5-coder:7b \
  dry-run "hits feel like wet noodles"

# Offline heuristic mock (zero network, instant)
vibebridge --provider mock dry-run "make less unfair ledge jumps please"
```

### 5. Full-Duplex Voice Companion & Manual Voice Setup (`vibebridge voice`)

VibeBridge inspects your CPU, RAM, GPU/VRAM, PipeWire/ALSA audio devices, local STT/TTS sidecars, and keys to recommend the right voice lane automatically:

```sh
# 1. Scan your hardware & audio stack (zero mutation)
vibebridge voice doctor
vibebridge voice devices

# 2. Manual voice key setup (or create ~/.config/vibebridge/env with chmod 0600 manually)
vibebridge voice setup --gemini     # Google AI Studio default (gemini-3.1-flash-live-preview)
vibebridge voice setup --xai        # xAI Grok Voice Realtime (grok-voice-latest)

# 3. Launch terminal-only voice session (or pass --overlay for the floating WGSL orb)
vibebridge voice start -- agy acp --disable-telemetry

# Force 100% free local voice (PipeWire + apex-stt/whisper-cpp + Kokoro apex-tts/espeak-ng)
vibebridge voice start --voice-backend local -- agy acp --disable-telemetry

# Zero-GPU vector orb fallback (or start with the Boomer Control Drawer open / hover-to-expand)
vibebridge voice start --overlay --no-shader --overlay-expanded -- agy acp --disable-telemetry

# Standalone floating orb live-mic preview (test your mic, RNNoise VAD & shader with zero agent/API key)
vibebridge overlay
```

**Floating Overlay Controls:** Drag the orb anywhere on any monitor · Left-click or Right-click (or enable `🖱 Hover`) to open the **Boomer Control Drawer** (`Mute/Cut [Space]`, `Send Now [Enter]`, `Stop Worker [Esc]`, `Undo [u]`, `Coach/Ghost/Direct`, inline `Allow/Deny`, hybrid quick-type box, `⚙ Setup` tab, live `✨ Shader ON/OFF`, `🎧 Headphones / 🔊 Echo-Guard`, `📌 Pin`, `Quit`).

**Live Voice HUD Hotkeys:** `[Space]` Interrupt / Mute Mic · `[Enter]` Send Staged Prompt Now · `[Esc]` Cancel Active Worker Turn (`session/cancel`) · `[u]` Shadow Git `/undo` · `[m]` Cycle Mode (`coach`/`ghost`/`direct`) · `[y]`/`[n]` Allow/Deny Worker Tool · `[t]` Type Hybrid Prompt · `[q]` Quit.

| Voice Lane (`--voice-backend`) | Model / Stack | Barge-In & Prosody |
|--------------------------------|---------------|--------------------|
| **`gemini-live`** *(Cloud API Default)* | `gemini-3.1-flash-live-preview` (`BidiGenerateContent` WS) | Native `START_OF_ACTIVITY_INTERRUPTS`, direct vocal-tone awareness, 5 async ACP tools |
| **`grok-live`** *(Cloud Alt)* | `grok-voice-latest` (`wss://api.x.ai/v1/realtime`) | Native `server_vad` barge-in, 24 kHz PCM16, identical 5 async ACP tools |
| **`openai-realtime`** *(Cloud Alt)* | `gpt-realtime` (`wss://api.openai.com/v1/realtime`) | Shared Realtime WS codec + identical 5 async ACP tools |
| **`local`** *(Tier A Laptop CPU/iGPU)* | PipeWire + `DuplexController` (1.2s grace window) + `apex-stt`/`whisper-cpp` + `apex-tts` Kokoro/`espeak-ng` | 200ms pre-roll VAD, `[emphasis: high]` tagging, `<20ms` playback flush, zero cloud spend |
| **`local-duplex-ws`** *(Tier B ≥16 GB VRAM)* | `VIBEBRIDGE_LOCAL_VOICE_WS` (PersonaPlex-7B / Kyutai Unmute bridge) | Full-duplex local STS WebSocket |

### 6. CLI & In-Chat Slash Commands

| CLI Command | What it does |
|-------------|--------------|
| `vibebridge setup [--gui\|--check\|--wire-zed\|--install-desktop]` | Boomer-proof TUI or floating GUI onboarding wizard (`agy` headline detection, mic/GPU check, keys, Zed & desktop icon) |
| `vibebridge voice start --overlay -- <agent-cmd>` | Launches full-duplex voice + floating 60fps WGSL orb & Boomer Control HUD |
| `vibebridge overlay` | Launches the standalone floating shader orb hooked live to your mic (preview/test) |
| `vibebridge voice doctor\|devices\|setup` | Hardware/audio compute scanner, auto-heal mic probe, PipeWire/ALSA device list, and `chmod 0600` key setup |
| `vibebridge wrap -- <agent-cmd>` | Embeds the ACP conductor and wraps `<agent-cmd>` as a single stdio agent |
| `vibebridge proxy` | Runs strictly as a composable `Proxy.v1()` component for external conductors |
| `vibebridge dry-run "<prompt>"` | Runs Repo Radar + Pack Merger + Ledger + Transpiler locally (`--json`, `--no-ledger`) |
| `vibebridge radar` | Prints the compact `<2 KB` `<repo_radar>` stack & file summary detected for a workspace |
| `vibebridge init-pack` | Generates a stack-grounded `.vibe/pack.toml` you can commit for co-devs |
| `vibebridge checkpoint create\|list\|restore` | Manual non-destructive Shadow Git checkpoint management |
| `vibebridge vocab` | Inspects your local Faded Scaffolding mastery ledger (`Adopted / Introduced / Unseen`) |
| `vibebridge list-packs` | Lists all compiled-in Tier 1 domain packs |

| In-Chat Slash Command | Effect (0 worker tokens unless noted) |
|-----------------------|---------------------------------------|
| `/coach` · `/ghost` · `/direct` | Switch interaction mode (also exposed in editor toolbar as `VibeBridge Mode`) |
| `/direct <prompt>` | One-shot bypass: strips `/direct` and sends `<prompt>` straight to the worker |
| `/peek` | Shows the last transpiled `CleanWorkOrder` Markdown |
| `/undo` | Restores the latest non-destructive shadow checkpoint immediately |
| `/pack promote "<phrase>" = <spec>` | Promotes slang into `.vibe/pack.toml` (auto-creates file if absent) |

## 3-Lane Frontline Providers (`--provider` / `VIBEBRIDGE_PROVIDER`)

| Lane | Provider value | Setup | Best for |
|------|----------------|-------|----------|
| **Lane 1a (Default in `wrap`/`proxy`)** | `acp-side-session` | Zero API keys — reuses connected ACP harness in a hidden side-session | Newcomers & subscription users (`agy acp`, etc.) |
| **Lane 1b (Official Harness CLI)** | `harness-cli` | Zero API keys — invokes local `agy --output-format json --json-schema` | Standalone `vibebridge dry-run` |
| **Lane 2 (Local Compute)** | `openai-compat` + `--base-url` | Local `ApexRouter-RS` (`:8888/v1`), Ollama (`:11434/v1`), llama.cpp/vLLM | Builders saving cloud/subscription limits |
| **Lane 3 (Cloud BYOK)** | `gemini` · `openai-compat` · `anthropic` | `VIBEBRIDGE_API_KEY` (or provider env var, sent strictly via headers) | Ultra-low-latency Flash-Lite / Haiku / big-brain models |
| **Offline Mock** | `mock` | Zero network | CI, tests, and offline demos |

## Built-in Domain Packs

| Pack | File | Focus | Activation |
|------|------|-------|------------|
| `gamedev` | [`packs/gamedev.toml`](packs/gamedev.toml) | Game feel, coyote time, input buffering, hitstop, dodge rolls, camera springs | Auto via Repo Radar |
| `web-vibe` | [`packs/web-vibe.toml`](packs/web-vibe.toml) | Optimistic UI, skeletons/CLS, liquid glass, spring easing, debouncing | Auto via Repo Radar |
| `tools-backend` | [`packs/tools-backend.toml`](packs/tools-backend.toml) | Idempotency, exponential backoff, cursor pagination, dry-run safety | Auto via Repo Radar |
| `shaders-vfx` | [`packs/shaders-vfx.toml`](packs/shaders-vfx.toml) | Language-agnostic WGSL/GLSL/HLSL VFX, depth foam, PS1 wobble, cel shading, SDFs | Auto via Repo Radar |
| `rage-director` | [`packs/rage-director.toml`](packs/rage-director.toml) | High-energy streamer macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`) + `swarm_safety_cap` | Opt-in (`--pack rage-director`) |

## Docs

| File | What's in it |
|------|--------------|
| [`docs/CHARTER.md`](docs/CHARTER.md) | Binding decisions (`D1`–`D13`), scope fence, build phases |
| [`docs/design.md`](docs/design.md) | Complete ACP wire, schema, pack, SQLite ledger & shadow-git contract |
| [`docs/voice-design.md`](docs/voice-design.md) | Full-duplex S6 voice state machine, 4-lane voice engines & hardware doctor contract |
| [`docs/overlay-design.md`](docs/overlay-design.md) | Floating S7 WGSL shader orb, 64-byte uniforms & Boomer Control HUD contract |
| [`docs/gotchas.md`](docs/gotchas.md) | Load-bearing technical invariants & verified field discoveries |
| [`BACKLOG.md`](BACKLOG.md) | Slice ledger (`S0`–`S9`) and post-v0.5 parking |

## License

Apache-2.0 — see [LICENSE](LICENSE).

<sub>Banner generated with <a href="https://github.com/buckster123/Imaginarium-RS">Imaginarium-RS</a> (<code>gemini-nano-banana-3</code>, job <code>01MA2D042B82YP7SS9ZVHRA103</code>).</sub>

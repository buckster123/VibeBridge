<div align="center">

<img src="assets/banner.jpg" alt="VibeBridge" width="100%">

<h1>VibeBridge</h1>

<p><strong>Talk to your AI coding agent like a normal human. Get pro-level code without breaking your project.</strong><br>
A floating voice companion, plain-English prompt translator, and instant Undo safety net for Antigravity, Claude Code, Gemini CLI, Codex, and Goose.</p>

<p>
<img alt="license" src="https://img.shields.io/badge/license-Apache--2.0-blue">
<img alt="rust" src="https://img.shields.io/badge/rust-2024-orange?logo=rust&logoColor=white">
<img alt="ci" src="https://img.shields.io/github/actions/workflow/status/buckster123/VibeBridge/ci.yml?label=ci">
<img alt="status" src="https://img.shields.io/badge/status-v0.5%20%C2%B7%20live-brightgreen">
<img alt="platforms" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-informational">
</p>

</div>

---

## Why VibeBridge?

You already know how your game, app, or website *should feel* — *"make ledge jumps feel less unfair"*, *"hits feel like wet noodles"*, *"wait, stop, undo that!"* — without wanting to memorize engineering jargon or babysit terminal flags.

- **🎙️ Just talk — even chaotically.** Interrupt mid-sentence, change your mind a second later, or ramble out loud. VibeBridge turns raw ideas into crisp engineering specs for your coding agent without clogging its memory.
- **🫧 A glowing floating orb + big buttons.** Drag it anywhere over your editor or game window. Click it to pop open big **Mute / Cut**, **Send Now**, **Stop Worker**, and **Undo** buttons (plus a 1-click **⚙ Setup** tab).
- **⏪ Boomer-proof Undo + gentle learning.** VibeBridge quietly snapshots your files before every edit (even in plain folders with no Git!), so one click rewinds bad AI edits in milliseconds — while a 1-line **Live Mirror** gently teaches you the real dev terms as you build.

> [!TIP]
> **Works right out of the box with your existing coding agent.** Your AI coder (`agy`, Claude Code, Gemini CLI, Codex, Goose) still owns all file edits, diffs, and permissions — VibeBridge just translates between you and it. **Zero API keys needed** in text mode when wrapping Antigravity (`agy`).

---

## Get Started in 60 Seconds

### 1. Install (1 line, no Rust or admin rights required)

**Linux (`x86_64`) & macOS (Apple Silicon `arm64`):**

```sh
curl -fsSL https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.sh | sh
```

**Windows 11 (`x64`, PowerShell):**

```powershell
irm https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.ps1 | iex
```

The installer verifies the SHA-256 checksum, installs a single standalone binary, checks your system, and walks you through setup automatically.

### 2. Visual Setup (optional — open anytime!)

Prefer clicking buttons instead of typing in a terminal? Open the floating Setup GUI anytime:

```sh
vibebridge setup --gui
```

It automatically finds **Antigravity (`agy`)** and other installed AI coders, checks your microphone & hardware, lets you paste an optional voice key privately, wires **Zed** in one click (with a backup), and can add a clickable **VibeBridge Voice** app launcher to your desktop/Start Menu/Spotlight.

### 3. Start Vibing (Headline Integration: Antigravity `agy`)

**Voice + Floating 60fps Audio-Reactive Orb:**

```sh
vibebridge voice start --overlay -- agy acp --disable-telemetry
```

**Text-Only Mode (Zero API Keys — Uses Your `agy` Subscription):**

```sh
vibebridge wrap -- agy acp --disable-telemetry
```

> Want to test your mic and play with the glowing floating orb first without connecting an AI coder? Run `vibebridge overlay`!

---

## What It Feels Like In Action

1. **You say:** *"ugh the ledge jumps feel super unfair, give me a tiny window after I walk off"*
2. **VibeBridge shows a 1-line Live Mirror toast next to the orb:**
   `🪞 Translating "less unfair ledge jumps" → adding a 120ms post-ledge jump window (devs call this **coyote time**).`
3. **Behind the scenes:** VibeBridge saves an invisible instant-undo checkpoint, hands your coding agent a clean stack-aware spec, and lets it edit your files cleanly.
4. **Changed your mind or the AI broke something?** Click **🛑 Stop Worker** or **⏪ Undo** (or just yell *"wait, stop, undo!"*) — your files snap right back in milliseconds.
5. **Over time:** Once you start saying *"coyote time"* naturally, VibeBridge notices and stops explaining it — quietly graduating you into engineering fluency without lectures.

---

## Dig Deeper (Manual Setup, Power-User Controls & Architecture)

Click any section below to expand the step-by-step manuals, provider tables, CLI flags, and technical details.

<details>
<summary><strong>🛠️ Manual & Build-from-Source Install (Rust / Cargo)</strong></summary>

Prefer building from source or running on another architecture (e.g. Linux ARM64 or Intel Mac)? Only Rust `1.88+` and `git` are needed:

```sh
# Fast one-liner via Cargo (installs `vibebridge` into ~/.cargo/bin)
cargo install --git https://github.com/buckster123/VibeBridge vibebridge-cli

# Or clone & build the single standalone release binary manually
git clone https://github.com/buckster123/VibeBridge
cd VibeBridge
cargo build --release --workspace
install -Dm755 target/release/vibebridge ~/.local/bin/vibebridge

# Inspect your environment without prompts or mutations
vibebridge setup --check
```

**One-shot CLI setup flags (non-interactive):**

```sh
vibebridge setup --check            # Diagnostics only (harnesses, mic, GPU, keys)
vibebridge setup --wire-zed         # Safely register VibeBridge in Zed settings (creates .bak backup)
vibebridge setup --install-desktop  # Add native app launcher (.desktop / macOS .app / Windows Start Menu)
```

</details>

<details>
<summary><strong>🔌 Manual Editor & Coding Agent Wiring (Zed, Claude Code, Gemini CLI, Codex, Goose, ACP Proxy)</strong></summary>

Any ACP v1 coding agent slots right after `--`:

```sh
vibebridge wrap -- agy acp --disable-telemetry    # Antigravity CLI (headline)
vibebridge wrap -- claude acp                     # Claude Code
vibebridge wrap -- gemini --experimental-acp      # Gemini CLI
vibebridge wrap -- codex acp                      # OpenAI Codex CLI
vibebridge wrap -- goose acp                      # Goose

# Add streamer / game-director macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`)
vibebridge --pack rage-director wrap -- agy acp --disable-telemetry
```

**Manual Zed configuration** (`~/.config/zed/settings.json` on Linux/macOS or `%APPDATA%\Zed\settings.json` on Windows — or let `vibebridge setup --wire-zed` do this safely with a backup):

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

**Composable ACP Proxy Chain:** To slot VibeBridge inside an existing external ACP conductor chain instead of using the embedded conductor:

```sh
vibebridge proxy
```

</details>

<details>
<summary><strong>🎙️ Voice Engines, Hardware Doctor, Overlay Flags & Hotkeys</strong></summary>

VibeBridge runs natively on **Linux (PipeWire + AMD DMIC DC-rail auto-healing / ALSA)**, **macOS (CoreAudio)**, and **Windows 11 (WASAPI)** with built-in pure-Rust **RNNoise** neural denoising, bare-laptop speaker echo-guard (`--headphones` unlocks open simultaneous talk-over), `<20ms` playback cut on barge-in, and an interruptible 1.2s staging grace window.

```sh
# 1. Scan CPU, RAM, GPU/VRAM, audio devices, local sidecars & keys (zero mutation)
vibebridge voice doctor
vibebridge voice devices

# 2. Manual voice key onboarding (stored privately with chmod 0600 on Unix)
vibebridge voice setup --gemini     # Google AI Studio default (gemini-3.1-flash-live-preview)
vibebridge voice setup --xai        # xAI Grok Voice Realtime (grok-voice-latest)
vibebridge voice setup --openai     # OpenAI Realtime (gpt-realtime)

# 3. Launch options
vibebridge --pack rage-director voice start --overlay --cwd /tmp/vibe-test --create-cwd -- agy acp --disable-telemetry
vibebridge voice start --voice-backend local -- agy acp --disable-telemetry          # 100% free local voice
vibebridge voice start --overlay --no-shader --overlay-expanded -- agy acp           # Zero-GPU vector orb
vibebridge voice start --headphones --auto-approve --overlay -- agy acp              # Open talk-over + hands-free
vibebridge overlay                                                                    # Standalone mic & orb preview
```

| Voice Lane (`--voice-backend`) | Model / Stack | Barge-In & Prosody |
|--------------------------------|---------------|--------------------|
| **`gemini-live`** *(Cloud API Default)* | `gemini-3.1-flash-live-preview` (`BidiGenerateContent` WS) | Native `START_OF_ACTIVITY_INTERRUPTS`, direct vocal-tone awareness, 5 async ACP tools |
| **`grok-live`** *(Cloud Alt)* | `grok-voice-latest` (`wss://api.x.ai/v1/realtime`) | Native `server_vad` barge-in, 24 kHz PCM16, identical 5 async ACP tools |
| **`openai-realtime`** *(Cloud Alt)* | `gpt-realtime` (`wss://api.openai.com/v1/realtime`) | Shared Realtime WS codec + identical 5 async ACP tools |
| **`local`** *(Tier A Laptop CPU/iGPU)* | Native OS audio + `DuplexController` (1.2s grace) + `apex-stt`/`whisper-cpp` + Kokoro `apex-tts`/`espeak-ng` | 200ms pre-roll VAD, `[emphasis: high]` tagging, `<20ms` playback flush, zero cloud spend |
| **`local-duplex-ws`** *(Tier B ≥16 GB VRAM)* | `VIBEBRIDGE_LOCAL_VOICE_WS` (PersonaPlex-7B / Kyutai Unmute bridge) | Full-duplex local STS WebSocket |

**Floating Overlay & Terminal Hotkeys (1:1 parity across Linux, macOS, and Windows):**
- `[Space]` Cut Coach Playback (`<20ms`) / Toggle Mic Mute
- `[Enter]` Send Staged Prompt Now (skip grace countdown)
- `[Esc]` Stop Active Coding Worker (`session/cancel`) + Cut Audio
- `[u]` Instant Shadow Git Undo (0 worker tokens)
- `[m]` Cycle Mode (`coach` → `ghost` → `direct`)
- `[y]` / `[n]` Allow / Deny Worker Tool Permission
- `[t]` Type a Hybrid Prompt (or `/slash` command)
- `[q]` Clean Shutdown

</details>

<details>
<summary><strong>🧠 Frontline Prompt Transpiler Lanes & Local Dry-Run Testing</strong></summary>

Test how VibeBridge translates sensory vibes in your terminal without launching a coding worker:

```sh
# Zero-API-key using local `agy` runtime
vibebridge --provider harness-cli dry-run "make a crusty PS1 spinning crystal with melty lava blobs inside"

# Local compute (ApexRouter-RS on :8888, Ollama on :11434, vLLM, etc.)
vibebridge --provider openai-compat --base-url http://127.0.0.1:11434/v1 --model qwen2.5-coder:7b \
  dry-run "hits feel like wet noodles"

# Offline heuristic mock (zero network, instant)
vibebridge --provider mock dry-run "make less unfair ledge jumps please"
```

| Lane | `--provider` / `VIBEBRIDGE_PROVIDER` | Setup | Best for |
|------|--------------------------------------|-------|----------|
| **Lane 1a (Default in `wrap`/`proxy`)** | `acp-side-session` | Zero API keys — reuses connected ACP harness in a hidden side-session | Newcomers & subscription users (`agy acp`, etc.) |
| **Lane 1b (Official Harness CLI)** | `harness-cli` | Zero API keys — invokes local `agy --output-format json --json-schema` | Standalone `vibebridge dry-run` |
| **Lane 2 (Local Compute)** | `openai-compat` + `--base-url` | Local `ApexRouter-RS` (`:8888/v1`), Ollama (`:11434/v1`), llama.cpp/vLLM | Builders saving cloud/subscription limits |
| **Lane 3 (Cloud BYOK)** | `gemini` · `openai-compat` · `anthropic` | `VIBEBRIDGE_API_KEY` (or provider env var, sent strictly via headers) | Ultra-low-latency Flash-Lite / Haiku / big-brain models |
| **Offline Mock** | `mock` | Zero network | CI, tests, and offline demos |

</details>

<details>
<summary><strong>📦 Built-in Domain Packs & Shareable Team Slang (<code>.vibe/pack.toml</code>)</strong></summary>

VibeBridge scans your workspace (`.gitignore`-aware, `<2 KB` Repo Radar) and auto-merges built-in packs + repo-committed `.vibe/pack.toml` + your private SQLite personal slang ledger:

| Pack | File | Focus | Activation |
|------|------|-------|------------|
| `gamedev` | [`packs/gamedev.toml`](packs/gamedev.toml) | Game feel, coyote time, input buffering, hitstop, dodge rolls, camera springs | Auto via Repo Radar |
| `web-vibe` | [`packs/web-vibe.toml`](packs/web-vibe.toml) | Optimistic UI, skeletons/CLS, liquid glass, spring easing, debouncing | Auto via Repo Radar |
| `tools-backend` | [`packs/tools-backend.toml`](packs/tools-backend.toml) | Idempotency, exponential backoff, cursor pagination, dry-run safety | Auto via Repo Radar |
| `shaders-vfx` | [`packs/shaders-vfx.toml`](packs/shaders-vfx.toml) | Language-agnostic WGSL/GLSL/HLSL VFX, depth foam, PS1 wobble, cel shading, SDFs | Auto via Repo Radar |
| `rage-director` | [`packs/rage-director.toml`](packs/rage-director.toml) | High-energy streamer macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`) + `swarm_safety_cap` | Opt-in (`--pack rage-director`) |

Generate a starter repo pack for teammates with `vibebridge init-pack`, or promote slang mid-chat with `/pack promote "sticky ledges" = 120ms coyote time`.

</details>

<details>
<summary><strong>⌨️ Complete CLI & In-Chat Slash Command Reference</strong></summary>

| CLI Command | What it does |
|-------------|--------------|
| `vibebridge setup [--gui\|--check\|--wire-zed\|--install-desktop]` | Boomer-proof TUI or floating GUI onboarding wizard (`agy` headline detection, mic/GPU check, keys, Zed & native app launcher) |
| `vibebridge voice start --overlay -- <agent-cmd>` | Launches full-duplex voice + floating 60fps WGSL orb & Boomer Control HUD |
| `vibebridge overlay` | Launches the standalone floating shader orb hooked live to your mic (preview/test) |
| `vibebridge voice doctor\|devices\|setup` | Hardware/audio compute scanner, auto-heal mic probe, OS device list, and `chmod 0600` key setup |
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

</details>

<details>
<summary><strong>📐 Architecture & Engineering Docs</strong></summary>

VibeBridge is a pure-Rust 4-crate workspace (`vibebridge-core`, `vibebridge-voice`, `vibebridge-overlay`, `vibebridge-cli`) shipping as one standalone binary with bundled SQLite, pure-Rust RNNoise, `wgpu` WGSL rendering (Vulkan / Metal / DX12), and ACP v1 stdio transport.

| File | What's in it |
|------|--------------|
| [`docs/CHARTER.md`](docs/CHARTER.md) | Binding decisions (`D1`–`D13`), scope fence, build phases |
| [`docs/design.md`](docs/design.md) | Complete ACP wire, schema, pack, SQLite ledger & shadow-git contract |
| [`docs/voice-design.md`](docs/voice-design.md) | Full-duplex S6 voice state machine, 4-lane voice engines & hardware doctor contract |
| [`docs/overlay-design.md`](docs/overlay-design.md) | Floating S7 WGSL shader orb, 64-byte uniforms & Boomer Control HUD contract |
| [`docs/gotchas.md`](docs/gotchas.md) | Load-bearing technical invariants & verified cross-platform field discoveries |
| [`BACKLOG.md`](BACKLOG.md) | Slice ledger (`S0`–`S9`) and post-v0.5 parking |

</details>

---

## License

Apache-2.0 — see [LICENSE](LICENSE).

<sub>Banner generated with <a href="https://github.com/buckster123/Imaginarium-RS">Imaginarium-RS</a> (<code>gemini-nano-banana-3</code>, job <code>01MA2D042B82YP7SS9ZVHRA103</code>).</sub>

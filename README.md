<div align="center">

<img src="assets/banner.jpg" alt="VibeBridge" width="100%">

<h1>VibeBridge</h1>

<p><strong>Turn chaotic voice & sensory vibes into crisp engineering specs — without losing your coding agent.</strong><br>
A transparent, single-binary Rust ACP proxy that transpiles raw creative intent, protects your files with boomer-proof shadow checkpoints, and quietly teaches real engineering vocabulary.</p>

<p>
<img alt="license" src="https://img.shields.io/badge/license-Apache--2.0-blue">
<img alt="rust" src="https://img.shields.io/badge/rust-2024-orange?logo=rust&logoColor=white">
<img alt="ci" src="https://img.shields.io/github/actions/workflow/status/buckster123/VibeBridge/ci.yml?label=ci">
<img alt="status" src="https://img.shields.io/badge/status-v0.1%20%C2%B7%20live-brightgreen">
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
- **Shareable Team Packs:** Ships 5 built-in TOML domain packs (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`, `rage-director`) and auto-merges repo-committed `.vibe/pack.toml` so friends inherit your project's slang and architecture guardrails instantly.

## Install

```sh
git clone https://github.com/buckster123/VibeBridge
cd VibeBridge
cargo build --release --workspace
# Single standalone binary lands at target/release/vibebridge
# Optional: install into ~/.local/bin
cp target/release/vibebridge ~/.local/bin/vibebridge
```

## Quick Start

### 1. Wrap any ACP coding agent (Newcomer Default — Zero API Keys)

```sh
# Antigravity CLI (`agy acp`) — uses your existing harness subscription via hidden ACP side-session
vibebridge wrap -- agy acp

# Optional: add streamer/game-director macros (`mega cook`, `swarm it`, `garbanzo`, `just say boop`)
vibebridge --pack rage-director wrap -- agy acp
```

Configure Zed (`~/.config/zed/settings.json` under `agent_servers`) or any ACP client to launch `vibebridge` directly:

```json
{
  "agent_servers": {
    "VibeBridge (Antigravity)": {
      "command": "vibebridge",
      "args": ["wrap", "--", "agy", "acp"]
    }
  }
}
```

Or slot VibeBridge into an existing multi-proxy ACP conductor chain:

```sh
vibebridge proxy
```

### 2. Test transpilation right in your terminal (`dry-run`)

```sh
# Zero-API-key using local `agy` runtime
vibebridge --provider harness-cli dry-run "make a crusty PS1 spinning crystal with melty lava blobs inside"

# Local compute (ApexRouter-RS on :8888, Ollama on :11434, vLLM, etc.)
vibebridge --provider openai-compat --base-url http://127.0.0.1:11434/v1 --model qwen2.5-coder:7b \
  dry-run "hits feel like wet noodles"

# Offline heuristic mock (zero network, instant)
vibebridge --provider mock dry-run "make less unfair ledge jumps please"
```

### 3. CLI & In-Chat Slash Commands

| CLI Command | What it does |
|-------------|--------------|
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
| [`docs/CHARTER.md`](docs/CHARTER.md) | Binding decisions (`D1`–`D10`), scope fence, build phases |
| [`docs/design.md`](docs/design.md) | Complete ACP wire, schema, pack, SQLite ledger & shadow-git contract |
| [`docs/gotchas.md`](docs/gotchas.md) | Load-bearing technical invariants & verified field discoveries |
| [`BACKLOG.md`](BACKLOG.md) | Slice ledger (`S0`–`S6`) and post-v1 parking |

## License

Apache-2.0 — see [LICENSE](LICENSE).

<sub>Banner generated with <a href="https://github.com/buckster123/Imaginarium-RS">Imaginarium-RS</a> (<code>gemini-nano-banana-3</code>, job <code>01MA2D042B82YP7SS9ZVHRA103</code>).</sub>

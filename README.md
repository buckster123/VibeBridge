<div align="center">

<img src="assets/banner.jpg" alt="VibeBridge" width="100%">

<h1>VibeBridge</h1>

<p><strong>Turn chaotic voice & sensory vibes into crisp engineering specs — without losing your coding agent.</strong><br>
A transparent, single-binary Rust ACP proxy that transpiles raw creative intent, protects your files with shadow checkpoints, and quietly teaches real engineering vocabulary.</p>

<p>
<img alt="license" src="https://img.shields.io/badge/license-Apache--2.0-blue">
<img alt="rust" src="https://img.shields.io/badge/rust-2024-orange?logo=rust&logoColor=white">
<img alt="ci" src="https://img.shields.io/github/actions/workflow/status/buckster123/VibeBridge/ci.yml?label=ci">
<img alt="status" src="https://img.shields.io/badge/status-v0.1%20%C2%B7%20bootstrap-yellow">
</p>

</div>

---

> [!NOTE]
> VibeBridge speaks standard **Agent Client Protocol (ACP v1)** over stdio. Your downstream coding agent (`agy acp`, Claude Code, Gemini CLI, Codex, Goose) keeps 100% ownership of file edits, diffs, permissions, and terminal commands — it just stops drowning in conversational chatter.

## What it is

Newcoming vibecoders often have 20/20 taste for how a game, shader, or web app *should feel* ("less unfair ledge jumps", "thick liquid glass bending stuff behind it", "hits feel like wet noodles"), without knowing the exact engineering vocabulary (`coyote time`, `screen-space refraction`, `hitstop`).

VibeBridge sits transparently between your ACP editor (Zed, JetBrains, Neovim, voice frontends) and your coding agent:

- **Optimistic Prompt Transpiler:** Compiles plain sensory descriptions into structured, stack-grounded `CleanWorkOrder` specs (~90% immediate dispatch with opinionated defaults; only pauses to ask a visual A/B question on genuine structural forks).
- **1-Line Live Mirror & Faded Scaffolding:** Shows `🪞 Translating "less unfair ledge jumps" → adding a 120ms post-ledge jump window (devs call this **coyote time**).` — introducing at most one term per turn, and quietly fading explanations once you start using the term yourself.
- **Non-Destructive "Undo Garbanzo" Checkpoints:** Captures shadow Git snapshots under private refs (`refs/vibebridge/checkpoints/*`, or `.vibe/shadow.git` in non-git folders) without touching `HEAD` or staged hunks, so yelling *"garbanzo, undo!"* rewinds bad experiments in milliseconds.
- **Shareable Team Packs:** Ships 5 built-in TOML domain packs (`gamedev`, `web-vibe`, `tools-backend`, `shaders-vfx`, `rage-director`) and auto-merges repo-committed `.vibe/pack.toml` so friends inherit your project's slang and architecture guardrails instantly.

## Quick start (in development)

```sh
cargo build --release --workspace

# Inspect a transpiled prompt in your terminal (once S3 lands)
vibebridge dry-run "make a crusty PS1 spinning crystal with melty lava blobs inside"

# Wrap any ACP coding agent as a single drop-in stdio agent (once S1 lands)
vibebridge wrap -- agy acp

# Or slot into an existing ACP conductor chain
vibebridge proxy
```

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
| [`docs/gotchas.md`](docs/gotchas.md) | Load-bearing technical invariants |
| [`BACKLOG.md`](BACKLOG.md) | Slice ledger (`S0`–`S6`) and post-v1 parking |

## License

Apache-2.0 — see [LICENSE](LICENSE).

<sub>Banner generated with <a href="https://github.com/buckster123/Imaginarium-RS">Imaginarium-RS</a> (<code>gemini-nano-banana-3</code>, job <code>01MA2D042B82YP7SS9ZVHRA103</code>).</sub>

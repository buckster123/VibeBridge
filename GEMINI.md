# GEMINI.md — VibeBridge Agent & Developer Guide

> **Agent Identity:** `BRIDGE` 🪞 (`Bridge — VibeBridge ACP Transpiler Agent`)
> **Repository:** `buckster123/VibeBridge` (standalone Rust project in André's `~/Projects` garden)
> **Core Mission:** Transparent Rust Agent Client Protocol (ACP) prompt transpiler, faded-scaffolding vocabulary coach, and shadow-git checkpoint guard sitting between human vibecoders and downstream coding agents.

Bootstrapped 2026-12-17. House conventions adapt `~/Projects/Launchpad-RS/` for a standalone desktop/CLI Rust tool (outside ApexOS-RS for now — no Pi/systemd/daemon coupling).

**Read [`docs/CHARTER.md`](docs/CHARTER.md) before any non-trivial change — its decisions log (`D1`–`D10`) is binding.** Amend it with a dated entry when a decision changes, never silently. Where the charter and this file disagree, the charter wins.

---

## 1. What this is

VibeBridge ships as a **single Rust binary (`vibebridge`)** speaking standard ACP v1 over stdio. It translates raw sensory descriptions, voice transcripts, and streamer macros into crisp, stack-grounded `CleanWorkOrder` specs for any downstream ACP worker (`agy acp`, Claude Code, Gemini CLI, Codex, Goose) while progressively teaching the human real engineering vocabulary via a 1-line **Live Mirror** and guarding their workspace with non-destructive **Shadow Git Checkpoints**.

```text
crates/
  vibebridge-core/   # pure Rust core — radar, packs, ledger, transpiler, checkpoint (no ACP/CLI glue)
  vibebridge-cli/    # thin ACP Proxy.v1() + embedded Conductor + clap CLI -> single `vibebridge` bin
packs/               # built-in TOML domain packs embedded via include_str!
docs/CHARTER.md      # binding decisions D1–D10, scope fence, phases
docs/design.md       # THE wire, schema, pack, ledger & checkpoint contract
docs/gotchas.md      # load-bearing invariants — grep BEFORE touching a subsystem
BACKLOG.md           # slice ledger S0–S6 + post-v1 parking
```

---

## 2. Locked decisions (summary — see `docs/CHARTER.md` for full rationale)

**Locked means locked — do not re-litigate mid-session; amend `docs/CHARTER.md` with a date.**

- **Language & layout:** Rust edition 2024, two-crate workspace (`vibebridge-core` + `vibebridge-cli`) shipping one binary `vibebridge`.
- **ACP stack:** `agent-client-protocol = "5.9"` (`features = ["stdio", "process", "schemars"]`) + `agent-client-protocol-conductor = "5.9"` + `schemars = "1"`. Dual mode: `vibebridge wrap -- <agent-cmd>` (embedded conductor) and `vibebridge proxy` (`Proxy.v1()`).
- **HTTP / Storage / CLI:** `reqwest` (`rustls-tls`), `rusqlite` (`bundled`), `clap` (derive), `ignore`, `toml`, `serde` + `serde_json`, `tracing` (**strictly to `stderr` or log file — `stdout` is sacred ACP JSON-RPC**).
- **Frontline LLM (3 lanes):** Provider-agnostic `TranspilerBackend` trait supporting: (1) zero-API-key harness-native ACP side-session / official harness CLI (`agy -p --json-schema`), (2) local compute via OpenAI-compatible HTTP (`ApexRouter-RS` `:8888`, Ollama `:11434`), and (3) cloud BYOK APIs (Gemini REST, OpenAI-compat, Anthropic) + offline Mock backend. Never assume an API key is present; state degrades honestly.
- **Checkpoints:** Boomer-proof non-destructive Shadow Git via system `git` + isolated `GIT_INDEX_FILE` + private `refs/vibebridge/checkpoints/<id>` (falls back to bare `.vibe/shadow.git` in non-git folders). Defaults to automatic pre-dispatch snapshots in `Coach` mode (bounded retention) without ever touching `HEAD`, commit history, or user staged hunks.
- **CI & formatting:** `rustfmt`-clean and `clippy -D warnings` clean from commit 0.

---

## 3. Garden & local environment

- **Ask Prefrontal first:** Before building something that may already exist in `~/Projects`, query `mcp__prefrontal__search` (or `prefrontal find <terms>`). Check `colony_status` before assuming a sibling service is live.
- **Live local siblings useful here:**
  - `ApexRouter-RS` (`http://127.0.0.1:8888/v1`) — local OpenAI-compatible model router for frontline testing.
  - `agy acp` (`/home/andre/.local/bin/agy`) — local Antigravity ACP stdio agent for live end-to-end verification (`vibebridge wrap -- agy acp`).
  - `Imaginarium-RS` (`mcp__imaginarium__*`) — house standard for README banners (always gate spend with André first).
- **GitHub / Git:** `gh` is authenticated as `buckster123`; git identity is configured globally.

---

## 4. House playbook (condensed from `Launchpad-RS/docs/house-doctrine.md`)

1. **Contract first.** Pin wire/API/schema in `docs/design.md` before code. **Docs travel with code.**
2. **Slices, not marathons.** One branch = one reviewable slice off freshly-fetched `origin/main` (`feat/…`, `fix/…`, `chore/…`, `docs/…`). Never stack a PR on another feature branch. Never commit directly to `main` after initial bootstrap; ship via `gh pr create` and let André merge (unless he says otherwise).
3. **Honesty invariants.** No fake success. Degrades are stated clearly ("no transpiler key/endpoint configured"). Check response bodies, not just HTTP status.
4. **Pure-fn test discipline.** Put parsers, prompt builders, radar scanners, pack mergers, vocab state machines, and markdown renderers in `vibebridge-core` with offline unit/fixture tests. Keep ACP & CLI handlers thin.
5. **Field truth beats green CI.** A slice gets its `✅` in `BACKLOG.md` only after live verification (e.g., `vibebridge dry-run`, live `vibebridge wrap -- agy acp` handshake, real shadow rollback).
6. **Secrets hygiene.** Never print API keys or tokens (lengths/heads only). Never commit credentials to `GEMINI.md`, docs, or git.
7. **Spend is gated.** Never auto-fire paid LLM/image API calls in default tests or without André's go-ahead.

---

## 5. Dynamic CerebroCortex protocol (mandatory exo-brain loop)

Use `mcp__cerebro-cortex__*` actively with **`agent_id="BRIDGE"`** so VibeBridge memories stay clean and isolated across sessions and compactions.

1. **Session START:** Run `cognitive_bootstrap(query="VibeBridge build status slice progress", agent_id="BRIDGE", mode="standard")` (or `session_recall`) before touching code.
2. **During work:** Save durable architectural lessons with `remember(agent_id="BRIDGE", visibility="shared", tags=["project:vibebridge", ...])` and link related nodes with `associate()`.
3. **Gotchas & workflows:** Record reusable workflows via `store_procedure` and **grade every exercised procedure** via `record_procedure_outcome`.
4. **Milestones & wrap-up:** Call `session_save(agent_id="BRIDGE", priority="HIGH", session_type="technical", content=...)` capturing what shipped, what broke, key discoveries, and next steps. Park deferred ideas with `store_intention`.

**Vault split:** `GEMINI.md` = lean core + pointers · `docs/gotchas.md` = invariants · `docs/*.md` = per-topic contracts · Cerebro = cross-session working memory · git = code truth. Never put session logs, commit SHAs, or credentials in `GEMINI.md`.

---

## 6. Verification gate (before every commit/PR)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace
```

---

## 7. Docs map (load on demand)

| File | Load when working on |
|------|----------------------|
| [`docs/CHARTER.md`](docs/CHARTER.md) | **Binding decisions `D1`–`D12`, scope fence, phases — read before non-trivial work** |
| [`docs/design.md`](docs/design.md) | **The contract** — ACP wire hooks, transpiler schema, packs, SQLite ledger, shadow git |
| [`docs/voice-design.md`](docs/voice-design.md) | **The S6 voice contract** — duplex barge-in state machine, Gemini Live / Grok / Local cascade, hardware doctor |
| [`docs/overlay-design.md`](docs/overlay-design.md) | **The S7 floating overlay contract** — `eframe`/`wgpu` WGSL audio-reactive orb, Boomer Control Drawer, main-thread model |
| [`docs/gotchas.md`](docs/gotchas.md) | **Any subsystem change — grep it first** |
| [`BACKLOG.md`](BACKLOG.md) | Outstanding slices (`S0`–`S7b`) and post-v0.3 parking |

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
- **Intercept `SetSessionConfigOptionRequest` for synthetic VibeBridge config IDs.** VibeBridge injects `vibebridge.mode` into `NewSessionResponse.config_options`; the downstream worker agent has never heard of that config ID — **don't forward `vibebridge.*` config changes downstream.**

## Serde & TOML Config

- **`#[derive(Default)]` silently shadows `#[serde(default = "…")]` field defaults.** When a whole sub-table (like `[transpiler_behavior]`) is omitted in a TOML pack or config file, serde calls the struct's `Default::default()` instead of per-field default functions. Any `#[serde(default)]` struct with non-zero field defaults (such as `strip_emotional_filler = true` or `swarm_safety_cap = 4`) MUST `impl Default` manually to match — **don't derive `Default` on structs with custom serde field defaults.**

## Shadow Git Checkpoints

- **Shadow checkpoints MUST NEVER touch `HEAD` or the user's real `.git/index`.** Both `create_snapshot` (`git add -A`, `git write-tree`) AND `restore_latest` (`git checkout <sha> -- .`) MUST pass an isolated temporary `GIT_INDEX_FILE` and delete it afterward. `remove_files_absent_from` MUST never delete `.git/` or `.vibe/` — **don't run plain `git add`, `git commit`, or bare `git checkout <sha> -- .` against the user's live index.**

## SQLite Mastery Ledger

- **SQLite `PRIMARY KEY` / `UNIQUE` treats `NULL != NULL`.** In `personal_slang(phrase, workspace_hash)`, represent global slang with `workspace_hash TEXT NOT NULL DEFAULT ''` (empty string) rather than `NULL` so `ON CONFLICT(phrase, workspace_hash)` actually deduplicates global entries — **don't use nullable columns in composite SQLite primary keys.**

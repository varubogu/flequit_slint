# CLAUDE.md

Japanese mirror: `CLAUDE_ja.md`. Keep both in sync when editing.

## Project

Native task management app in **Rust + Slint** (single process, no WebView, no IPC),
ported from `varubogu/flequit` (SvelteKit + Tauri).
Targets: desktop, then Android / iOS, plus Web (UI only; stores nothing in the browser).

## Rules

- Do not modify unrelated code without asking the user first.

## Architecture Invariants

Checked by `./scripts/check-crate-deps.sh`:

- Crate dependency direction:
  `flequit-model → flequit-query → flequit-repository → flequit-core →
  flequit-infrastructure-* → flequit-infrastructure → flequit-ui → flequit-app`
  (`flequit-platform` depends on no other crate; `flequit-web`, the browser's entry point, only on
  `flequit-ui`, `flequit-infrastructure-web`, `flequit-model` and `flequit-platform`)
- `flequit-sync` (shared by app and sync server) sits on `flequit-automerge`
  (the documents both keep: layout, reading, writing, signatures);
  `flequit-server` and `flequit-infrastructure-remote` sit on `flequit-sync`. None touches UI, core or app storage, and the
  app never depends on `flequit-server`.
- `flequit-query` (search, recurrence, calendar; shared by app and sync server) is pure: no Slint, Tokio or database.
- `flequit-web-api` (types shared by the browser and the sync server) depends only on `flequit-model`.
- `flequit-infrastructure-web` (the browser's storage: memory plus requests to the sync server) sits on `flequit-core` and
  `flequit-web-api`; no database, Automerge or other `flequit-infrastructure*`. Core, UI and the app never depend on it.
- `flequit-ui`, `flequit-core` and `flequit-repository` also build for the browser: no database, no
  `flequit-infrastructure*`, no Tokio runtime or timers (use `flequit_platform::runtime`; `tokio::sync` is fine).
- `#[cfg(target_os / target_arch)]` lives **only inside `flequit-platform`**.
  Platform entry points select by Cargo feature instead.

Not checked automatically:

- The folder under `crates/` says who uses a crate: `shared` (app and sync server), `client` (app and browser),
  `infrastructure` (their storage and network), `server`, `testing`.
- `.slint` files hold no business logic and never see domain types.
- Only ViewModels call `flequit-core` facades; UI never calls repositories.
- UI and core never call OS APIs directly; go through `flequit-platform`.
- Never block the UI thread; update UI from background only via `upgrade_in_event_loop()`.
- Responsive layout branches on **window width**, never on target OS.

## Pointers

- Remaining work and settled decisions: `plans/plan.md`
- Design / rules / requirements / commands: `docs/ja/develop/` (source of truth)
- `.codex/skills/` is generated: edit `.claude/skills/`, then run `./scripts/sync-agent-skills.sh`.

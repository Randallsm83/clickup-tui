# AGENTS.md

This file provides guidance to coding agents working in this repository.

## Overview

clickup-tui is a Rust TUI that organizes ClickUp tasks by **responsibility** (who needs to act) rather than due dates. It uses ratatui/crossterm for rendering, tokio/reqwest for async API calls, and maintains a local overlay (pins, snoozes) persisted separately from ClickUp data.

## Commands

```bash
# The gate every change must pass before it is considered done
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test

# Build (debug / release)
cargo build
cargo build --release

# Run (requires ~/.config/clickup-tui/config.toml, or it runs the setup wizard)
cargo run --release

# Run a single test
cargo test test_default_config

# Type/syntax check (fast, no codegen)
cargo check

# Format check (CI-style)
cargo fmt -- --check
```

CLI flags (`--setup`, `--token`, `--offline`, `--show-user-id`, `--config-path`) are documented in `HELP` in `src/cli.rs` and in README "CLI flags".

Two repo-local skills verify changes beyond the gate: `.omp/skills/verify-clickup-tui/SKILL.md` drives the real TUI in an isolated PTY with the ClickUp write keys refused, and `.omp/skills/formal-verify-write-back/SKILL.md` model-checks the status/priority write-back path (run it before finishing any change to writes, undo, or refresh handling).

## Modules

- `main.rs` — argv dispatch, startup order, the `select!` event loop, and every key binding's match arm.
- `cli.rs` — hand-rolled argv parsing (seven flags, one with a value) plus the `HELP` text that must stay in sync with `parse`.
- `onboarding.rs` — the first-run wizard (token, workspace, `config.toml`) and the startup `preflight`, both running before terminal setup.
- `config.rs` — `config.toml` schema, `op://` resolution, `Startup` classification, and `toml_edit` writes.
- `api.rs` — HTTP only; knows nothing about channels or `AppEvent`.
- `events.rs` — the `AppEvent`/`FetchEvent`/`StatusesEvent`/`UpdateEvent` message types and the tokio spawners that bridge `api.rs` to the loop.
- `app.rs` — presentation state, input modes, pickers, the undo slot, and the write refusals.
- `view.rs` — the single shared view computation: all group row vectors plus search results, behind a revision-keyed cache.
- `models.rs` — `Task`, `LocalState`/`TaskOverlay`, `TaskGroup`, `WriteValue`, and `resolve_group`.
- `text.rs` — pure, unit-testable string/time formatting that counts display columns, never byte indices.
- `ui.rs` — ratatui rendering: tabs, split task list + preview, status bar, and the modal overlays.
- `theme.rs` — the Spaceduck palette as semantic `Color::Rgb` constants.

## Architecture

### Data Flow

1. `Config::classify_startup()` returns `Ready`/`NeedsSetup`/`Broken`. `NeedsSetup` runs `onboarding::run_setup`, which continues into the normal path in the same process; `Broken` never auto-runs setup, because setup overwrites a file that may still hold a recoverable token.
2. `onboarding::preflight()` issues the one `GET /user` per online launch: it is the only place a 401 and a network failure are told apart, and it self-heals a wrong `user_id`. Every auth and network verdict is reached before the alternate screen exists.
3. `ClickUpClient::fetch_all()` resolves the workspace, pages every assigned task, backfills missing parent tasks, then fetches the workspace's task types.
4. `App::apply_fetch()` stores tasks, resolves each task's group, updates `WorkspaceMeta`, timestamps the refresh in `LocalState`, and clears the undo slot.
5. `view::ViewCache::ensure()` builds every group's rows *and* the search list in one pass, keyed by `(query, tasks_revision, overlay_revision)`. A tab's count is the length of that tab's row vector, so a count can never disagree with its list. There is no `App::current_tasks()`; a second filter pipeline is exactly the drift this replaced.
6. `ui::render()` draws tabs, split-pane task list + preview, status bar, and any open modal.

### Key Design Decisions

**Two-layer data model**: ClickUp data (`Task`) and local-only data (`TaskOverlay`) are kept strictly separate and combined only when rows are built.

**Write back only status and priority**: the app is read-mostly. The *only* fields ever sent to ClickUp are `status` (`c`) and `priority` (`P`), each as a single-field `PUT /task/{id}` issued from a picker, with exactly one write in flight at a time and a single-slot undo (`u`). The local overlay — pins, snoozes, and the ordering they drive — is never synced to ClickUp and has no ClickUp representation. Nothing else about a task may be written: no names, descriptions, assignees, dates, or tags.

**Status → Group mapping**: `models::resolve_group()` decides in three steps — an explicit `[status_groups]` entry keyed by lowercased status name, then the ClickUp status `type` field, then `Backlog`. `GroupSource` records which rule won, because `ui` cannot re-derive it. `Waiting` has no type-based default on purpose. The override table is per-workspace user config, editable in-app: `m` writes one entry via `config::set_status_group`, `M` shows every status the app has seen and how it resolves.

**No hardcoded workspace vocabulary**: statuses, their colours, and task types all come from the workspace and are persisted in `workspace_meta.json`, so an offline start still renders real labels. There is no `Person` tab and no `custom_item_id` special case; `custom_item_id` is only a task-type id resolved to a display name.

**Subtask hierarchy**: `view.rs` builds ancestor chains for visible tasks, adding unassigned parents as context rows. Depth counts visible ancestors only. `SortKey` order is pin, due date, priority, lowercased name, id — applied at every level of the ancestry path.

**Fuzzy search**: `view::fuzzy_score()` is a custom subsequence scorer (not a library) with bonuses for consecutive runs and word boundaries. It searches name, list, status, description, and tags.

### Input Modes

The app uses a modal input system (`InputMode` in `app.rs`). `main.rs` dispatches keys per mode:
- **Normal**: navigation, tab switching, local actions (pin/snooze/open/yank), and the write bindings `c`/`P`/`u` plus the mapping bindings `m`/`M`.
- **Search**: typing builds the query, so `j`/`k` are *text*; results navigate with arrows only, and Enter opens the highlighted result.
- **Snooze**: ASCII digits only, Enter confirms.
- **Picker**: one mode for the status, priority, and group pickers; digits `0`-`4` are shortcuts in the priority picker only, since a list's statuses vary.
- **Help** / **StatusMap**: scrollable overlays, dismissable with Esc/q and their own toggle key.

### Theme

All colors live in `theme.rs` as `Color::Rgb` constants — no terminal-dependent ANSI, so the palette looks the same everywhere. Palette names describe the actual RGB (`GOLD`, `VIOLET`, `ORANGE`), never the ANSI slot they occupy. There is no table of per-status colours: a status renders in the colour its own workspace assigns, parsed by `color_from_hex` and lifted by `ensure_legible` when the chip would be invisible against the assumed background.

### Configuration & Storage

All files live in `~/.config/clickup-tui/` (XDG-style, all platforms):
- `config.toml` — `api_token`, `user_id`, `team_id`, `auto_refresh`, `[status_groups]` (read with `toml`, written with `toml_edit` so comments and unknown keys survive)
  - The environment variable `CLICKUP_API_TOKEN` is consulted before `api_token` (trimmed; whitespace-only counts as unset), and either may be an `op://` reference — see README "Token precedence".
- `local_state.json` — per-task pins and snooze dates + last refresh timestamp (JSON via `serde`)
- `tasks_cache.json` — full task list for offline/startup (JSON via `serde`)
- `workspace_meta.json` — workspace task types, statuses, and status colours, so an offline start renders real labels

`Config::config_dir()` resolves home via `$HOME` or `$USERPROFILE` (Windows compat).

### API Client

`ClickUpClient` in `api.rs` wraps reqwest and uses ClickUp API v2. It has internal `ClickUp*` deserialization structs that map to the domain `Task` model via `convert_task()`. The API token is passed as an `Authorization` header (not Bearer).

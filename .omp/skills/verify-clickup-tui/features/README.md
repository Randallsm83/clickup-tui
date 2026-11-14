# clickup-tui verification map

This directory is the maintained source for verifying the user-facing behavior of clickup-tui v0.2. Read the index before driving the app, then use the matching feature file as the recipe.

## Baseline preconditions

- From the repo root: `source ~/.config/zsh/agent-env.zsh`, `export CLICKUP_TUI_TOKEN_REF='op://…'` (the ClickUp personal-token item), and `S=.omp/skills/verify-clickup-tui/scripts/verify-clickup-tui`.
- `$S build` has run since the last source change, and `$S launch` printed a fresh `RUN_ID`.
- `$S doctor <RUN_ID>` passes: binary matches the checkout, token valid, workspace reachable, no live TUI for the run.
- The run's isolated `HOME` has no `local_state.json` and no `[status_groups]` yet: nothing pinned, `Snoozed (0)`, and every group comes from `api default`.
- The workspace has no status whose type maps to Waiting, so `Waiting (0)`. This holds for the `DH Clickup` user on 2026-11-13: My Action 28, Waiting 0, Backlog 21, Done 274, 318 tasks loaded.
- Never drive a TUI that this run did not start, and never use the user's own `~/.config/clickup-tui/`.

## Driving conventions

- Every recipe starts a fresh TUI with `$S drive <RUN_ID> <feature> <<'EOF' … EOF` and begins with `wait Loaded \d+ tasks 90`. The offline recipe is the one exception.
- Use the feature file name (without `.md`) as the `<feature>` argument, so evidence lands in `evidence/<RUN_ID>/<feature>/`.
- Prefer status messages, pane titles and the tab bar over row positions; row order comes from live data.
- The driver refuses `o`, `y`, `c`, `P` and `u`, refuses `Enter` outside the snooze prompt and the group picker, and refuses `type` outside search and the snooze prompt. Never work around a refusal.
- Pin, snooze and mapping change only the run's local files. Each recipe undoes its own change, so later recipes in the same run start from baseline.
- Run `offline` after at least one online recipe in the same run: it needs `tasks_cache.json`.

## Proof and skip reporting

- Capture the user action and the resulting state: a `snap` before and after, plus the status message asserted with `expect`.
- Local side effects also need a `state` copy. Persistence checks restart the TUI in the same run.
- A recipe passes only when its transcript ends with `RESULT PASS`.
- Report an unreachable path with the step, the `FAILED.txt` screen and the unmet precondition.
- Do not report a skipped entry point as verified through another path. These are not driven and must be reported as not verified:
  - status change (`c`), priority change (`P`) and undo (`u`): they write to the live workspace, and there is no test workspace;
  - open in browser (`o`, `Enter`) and copy (`y`): they act on the user's desktop;
  - the setup wizard (`--setup`, `--token`) and the print-and-exit flags.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior. It then uses exactly four H2 sections in this order.

1. `Sub-features` lists short IDs with one line for each behavior.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with verify-clickup-tui` starts with `Preconditions:` and uses labeled bullets that pair each user action with an exact step and observable result, followed by the full step script.
4. `Gotchas` lists traps that can waste or invalidate a verification run.

## Features

- [Browse task groups](./browse-groups.md) covers startup fetch, the five responsibility tabs, number and h/l navigation, g/G/Ctrl+d movement, pane focus, and refresh.
- [Global search](./search.md) covers opening search, fuzzy matching, result selection with Preview, editing the query, and cancel.
- [Pin a task](./pin.md) covers pin, unpin, the pin marker, pin-first ordering, and persistence across restart.
- [Snooze a task](./snooze.md) covers the snooze prompt, the Snoozed tab, unsnooze, invalid input and cancel.
- [Status mapping](./status-mapping.md) covers the `M` status map overlay and the `m` group picker that writes `[status_groups]` to `config.toml`.
- [Help overlay](./help.md) covers opening, scrolling and every close key.
- [Offline start](./offline.md) covers `--offline` over the cached task list. It currently fails; see its Gotchas.

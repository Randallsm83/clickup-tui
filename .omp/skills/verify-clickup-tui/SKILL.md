---
name: verify-clickup-tui
description: "Drive the clickup-tui v0.2 Rust terminal UI (ratatui) the way a user does: build it, run it in an isolated PTY against the real ClickUp workspace with every ClickUp write key blocked, press keys, and capture rendered-screen evidence. Use to prove tab grouping, search, pin, snooze, status mapping, help or --offline behavior after a change, or when the TUI looks wrong."
---

# Verify clickup-tui

clickup-tui (v0.2, `src/main.rs` event loop, `src/ui.rs` rendering) is a full-screen terminal app; the TUI is the only user surface. The binary also has print-and-exit flags (`--help`, `--version`, `--config-path`, `--show-user-id`) and a line-oriented setup wizard (`--setup`, `--token`), which this skill does not drive. There is no server and no port.

The app reads `$HOME/.config/clickup-tui/config.toml` and, before it, the `CLICKUP_API_TOKEN` environment variable (either may be an `op://` reference). It reads ClickUp with GETs (`/user`, `/team`, paged `/team/{id}/task`, `/task/{id}`, `/team/{id}/custom_item`, `/list/{id}` statuses). It can also write: `c` (status picker) and `P` (priority picker) commit a `PUT /task/{id}`, and `u` undoes the last such change. Local files beside the config: `local_state.json` (pins, snoozes), `tasks_cache.json`, `workspace_meta.json`, and `[status_groups]` written into `config.toml` by `m`.

All work goes through one helper, run from the repo root:

```bash
source ~/.config/zsh/agent-env.zsh
export CLICKUP_TUI_TOKEN_REF='op://…'   # the ClickUp personal-token item; see Launch
S=.omp/skills/verify-clickup-tui/scripts/verify-clickup-tui
```

State lives under `${XDG_STATE_HOME:-$HOME/.local/state}/verify-clickup-tui/` (called `$STATE` below): `build/` (scratch build), `runs/<RUN_ID>/home/` (isolated `HOME`), `evidence/<RUN_ID>/<feature>/` (proof). Nothing is written into the checkout.

The workspace is real work data, so every journey must stay read-only toward ClickUp. The driver enforces it: `key c`, `key P` and `key u` are always refused, so no status or priority picker can open and no write can be committed or undone. `Enter` is refused everywhere except the snooze prompt and the local `m` group picker. Pins, snoozes and status mappings land only in the run's isolated `HOME`, never in the user's `~/.config/clickup-tui/`.

## Launch

1. Build once per source change:

   ```bash
   $S build
   ```

   It copies `Cargo.toml`, `Cargo.lock` (if present) and `src/` to `$STATE/build/src`, builds with `CARGO_TARGET_DIR=$STATE/build/target`, and records the source hash and HEAD. Ready when it prints `OK: built …/clickup-tui (source <hash>, HEAD <rev>)`. The repo has no `Cargo.lock`, so dependencies resolve fresh like CI does.

2. Create an isolated run (one per verification session):

   ```bash
   $S launch            # or: $S launch my-run-id
   ```

   Export `CLICKUP_TUI_TOKEN_REF` first: it is the `op://` reference of the ClickUp personal-token item (the `clickup-fetch-via-1password` skill names it). The helper has no built-in default so that no vault reference lives in this repo. Launch writes `runs/<RUN_ID>/home/.config/clickup-tui/config.toml` (mode 600) holding that reference as `api_token`, never the token itself, with `team_id = ""` (the app uses the first workspace). It resolves `user_id` from `GET /api/v2/user` and prints `RUN_ID=<id>`. The run starts with no `local_state.json`, cache or `workspace_meta.json`, so nothing is pinned, snoozed or mapped.

Every `drive` starts a fresh TUI in its own PTY (160x45, `TERM=xterm-256color`, `HOME` set to the run home) and quits it at the end with `Ctrl+C`, which quits from every mode. The helper resolves the reference with `op read` under the real `HOME` and passes the token to the app as `CLICKUP_API_TOKEN` in the child's environment. The app's own `op://` resolution cannot work under the isolated `HOME`: `op` there reports "not signed in".

Ready inside a drive means the status bar shows `Loaded <N> tasks`. Before that it shows a spinner and `Fetching tasks... page <n>`. A fresh run took about 10-15 s for 318 tasks on 2026-11-13. If the fetch returns warnings, the status bar shows the warnings joined by ` | ` instead of `Loaded`; `Failed: …` means the fetch failed. Run Doctor in both cases.

## Doctor

```bash
$S doctor <RUN_ID>
```

Read-only. Exits non-zero on the first failure. Checks:

- The binary exists and was built from the checkout's current `Cargo.toml` and `src` (else `run build`).
- The run's config exists with mode 600.
- The token behind the reference is accepted by `GET /user` and matches the config's `user_id`.
- `GET /team` answers; the app uses the first team.
- No TUI from this run is still alive, so it refuses double-driving.

Healthy output ends with `OK: no live TUI for run <id>; isolated HOME …`.

## Drive

```bash
$S drive <RUN_ID> <feature> [-- APP_ARGS] <<'EOF'
wait Loaded \d+ tasks 90
key 2
expect Waiting \(\d+\)
snap waiting-tab
EOF
```

`scripts/tui_drive.py` (run via `uv run --with pyte==0.8.2`) spawns the binary in a PTY, renders it with pyte, and executes one step per stdin line:

| Step | Meaning |
| --- | --- |
| `wait REGEX [TIMEOUT_S]` | block until the rendered screen matches (default 30 s), then let it settle |
| `expect REGEX` / `expect-not REGEX` | assert on the current screen |
| `key NAME` | one key: `Enter Esc Tab BackTab Backspace Up Down C-d C-u C-c`, or exactly one printable non-space character |
| `type TEXT` | non-empty printable text, no control characters; only while the search box or the snooze prompt is open |
| `snap NAME` | write the screen to `evidence/<RUN_ID>/<feature>/NAME.txt` |
| `state NAME [FILE]` | copy `FILE` (default `local_state.json`) from the run's config dir to `evidence/…/NAME.FILE`; `api_token` lines are dropped |
| `sleep SECONDS` | keep reading output for a while |

Every step is checked before the app starts. A script with a statically invalid step exits 2 with `RESULT FAIL step N: … (nothing was started)`. Screen-dependent checks (`Enter`, `type`) run at the step and fail it with the reason:

- `key o` opens the user's real browser.
- `key y` overwrites the real clipboard.
- `key c` and `key P` open the status and priority pickers, whose commit PUTs to ClickUp.
- `key u` undoes such a write.
- `key Enter` is refused unless the snooze prompt (`Days: … [Esc] cancel  [Enter] confirm`) or a `Map status "…" to group` picker is open. In the list and in search, `Enter` opens the browser.
- Any other `key` argument that is not a name above or a single printable non-space character, for example `key cP` or `key Enterr`, is never sent verbatim.
- `type` is refused when empty or when it holds a control character: an embedded Esc or CR could leave the prompt and turn the following characters into list keys. It is also refused unless the search box or the snooze prompt is open, so typed letters can never land in normal mode as `c`, `P` or `u`.

Arguments after `--` go to the app, for example `-- --offline`.

Stable handles (from `src/ui.rs` and `src/app.rs`):

| Where | Handle |
| --- | --- |
| Tab bar | ` ClickUp Tasks ` box with `My Action (N)  \|  Waiting (N)  \|  Backlog (N)  \|  Done (N)  \|  Snoozed (N)`. A tab's count equals its list length, context parents included. |
| List | Title ` N tasks ` or ` No tasks `. Columns: pin (`* `), priority (`!!`, `! `, `- `), status, type, custom id, name. Subtasks are drawn with `└─`/`├─` guides. |
| Right pane | ` Details ` with `Group: <group> (<source>)` or `Snoozed until …`, `Pinned`, or `No task selected` |
| Status bar | `[j/k] nav [h/l] tabs [p]in [s]nooze [o]pen [y]ank [/]search [m]ap [r]efresh [?]help [q]uit` |
| Search | ` Global Search ` box with `/ <query>│`; list ` N results `, ` Type to search... ` or ` No matches `; right pane ` Preview `; footer `[↑/↓] select [Enter] open [Esc] cancel` |
| Snooze prompt | `Days: <digits>   [Esc] cancel  [Enter] confirm` |
| Group picker | `Map status "<status>" to group` with rows `My Action`, `Waiting`, `Backlog`, `Done`, `Clear mapping (use API default: <group>)`; `*` marks the current row; footer `[j/k] move  [Enter] select  [Esc] cancel` |
| Status map | ` Status mapping ` box with one row per status (name, count, type, group, `api default`/`config`/`fallback`); footer `[j/k] scroll  [Esc/q/M] close` |
| Help | ` Help ` box with `NAVIGATION`, `ACTIONS`, `CHANGING TASKS`, `GROUPING`, `GENERAL`, `PRIORITY`, `STATUS COLORS`; footer `[Esc/q/?] close help` |

Status messages: `Loaded N tasks`, `Task pinned`, `Task unpinned`, `Task snoozed for N days`, `Task unsnoozed`, `Invalid number`, `Mapped "<s>" -> <Group> (saved to config.toml)`, `Cleared mapping for "<s>" - now <Group> (api default)`. A message is cleared by the next key press, so assert it before pressing another key.

Each drive ends by sending `Ctrl+C` and waiting for exit; a child that ignores it gets SIGTERM by PID. The transcript ends with `RESULT PASS` or `RESULT FAIL <reason>` (exit 1, plus `FAILED.txt` holding the screen at failure).

Recipes per feature live in [features/README.md](features/README.md).

## Evidence

Each drive writes `$STATE/evidence/<RUN_ID>/<feature>/`:

- `transcript.log`: timestamped steps, binary path and app arguments, PID, HEAD, exit code, `RESULT`.
- `pty-raw.bin`: the raw terminal bytes.
- One text file per `snap`, with a `# clickup-tui rev=… snap=…` header.
- One copy per `state`.
- `FAILED.txt` on failure.

Proof standards:

- Drive the real binary through key presses. Never call app internals, and never hand-edit `local_state.json` or `config.toml` to produce a state.
- Snap before and after each action, and assert the status message the action produced.
- For pin, snooze and mapping, also capture the side effect with `state`. Where the map says so, restart the TUI in the same run (a second `drive`) to prove the state persisted.
- The data is live, so task names and counts drift. Assert on handles, messages and count deltas from a fresh run, not on specific task names.
- Writes to ClickUp (`c`, `P`, `u`) are out of scope: there is no test workspace or dry-run mode, so they stay unverified. Report them as not verified; never lift the driver's refusal to cover them.
- Evidence contains real work task titles. Keep it local under `$STATE`.

## Cleanup

```bash
$S cleanup <RUN_ID>
```

Cleanup does three things:

- Kills the run's TUI by its recorded PID if one is still alive (never by name).
- Deletes `runs/<RUN_ID>/`, including the config, cache, state and workspace metadata.
- Keeps `evidence/<RUN_ID>/` and prints the kept file count.

Run it after every run, including failed ones. `$STATE/build/` is a reusable cache; delete it by hand only to reclaim disk. Delete old evidence directories by hand when they are no longer needed.

## Helpers

- `scripts/verify-clickup-tui build | launch [RUN_ID] | doctor RUN_ID | drive RUN_ID FEATURE [-- APP_ARGS] < steps | cleanup RUN_ID` (bash; needs `cargo`, `uv`, `op`, `curl`, `jq`, `rsync`). Only `launch` reads `CLICKUP_TUI_TOKEN_REF`; `doctor` and `drive` take the reference from the run's `config.toml`.
- `scripts/tui_drive.py` is called by `drive`. Run it directly only with the same arguments `drive` passes (`--bin --home --pidfile --out --rev [-- APP_ARGS]`), under `uv run --with pyte==0.8.2`, with `CLICKUP_API_TOKEN` set.

Keep the feature map current with `/maintain-verification-skill` when keys, labels or groups change.

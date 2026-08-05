# clickup-tui

A terminal UI that organizes ClickUp tasks by **who has to act next**, not by due date.

![Spaceduck themed TUI](https://img.shields.io/badge/theme-spaceduck-purple)

<!-- screenshot: main view -->

## The problem

ClickUp's "My Work" sorts by due dates. In a developer workflow most due dates are
null or stale, so the sort carries almost no information. Worse, assignment does not
track responsibility: a task sitting in "in testing" is still assigned to you, but
the ball is in QA's court. You cannot tell, from a list of assigned tasks, which ones
you can actually move today.

This app answers that question instead. Every task you are assigned lands in exactly
one responsibility group:

| Group | What it means |
|-------|---------------|
| My Action | You are the one who has to move it |
| Waiting | Someone else has to move it |
| Backlog | Not picked up yet |
| Done | Finished, cancelled, or kept for reference |
| Snoozed | You hid it until a date (local only) |

Groups come from the ClickUp status **type**, not from a hardcoded list of status names:
`unstarted`/`open` becomes Backlog, `custom` becomes My Action, `done`/`closed` becomes
Done, and anything unrecognized falls back to Backlog. `Waiting` has no type-based
default on purpose — "somebody else owns this" is the judgement this app exists to
capture, and only you can make it, so you assign it yourself with the `m` key or the
`[status_groups]` table.
On top of the ClickUp data sits a local overlay — pins and snoozes — stored on your
machine and **never** sent to ClickUp. Within a group, a pin lifts a task above every
heuristic; after that the order is due date, then priority, then name. Subtasks are shown nested under their parents, and an
unassigned parent is pulled in as context when one of its children is visible.

## Install

### From source

```bash
git clone https://github.com/Randallsm83/clickup-tui
cd clickup-tui
cargo build --release
# binary: target/release/clickup-tui

# or install it onto your PATH
cargo install --path .
```

### From a release archive

Tagged releases publish one archive per target:

| Target | Archive |
|--------|---------|
| `x86_64-pc-windows-msvc` | `clickup-tui-x86_64-pc-windows-msvc.zip` |
| `x86_64-unknown-linux-gnu` | `clickup-tui-x86_64-unknown-linux-gnu.tar.gz` |
| `x86_64-apple-darwin` | `clickup-tui-x86_64-apple-darwin.tar.gz` |
| `aarch64-apple-darwin` | `clickup-tui-aarch64-apple-darwin.tar.gz` |

Download from [Releases](https://github.com/Randallsm83/clickup-tui/releases),
unpack, and put the single `clickup-tui` (`clickup-tui.exe` on Windows) binary
somewhere on your `PATH`.

## First run

Just run it:

```bash
clickup-tui
```

With no token configured, the setup wizard runs automatically, and when it finishes it
continues into the normal startup path **in the same process** — there is no "now run
it again" step. You can also force the wizard on an existing
config with `--setup`.

The wizard is plain line-oriented I/O, not a full-screen UI, and it asks for two
things:

1. **API token.** Get one from ClickUp: Settings > Apps > API Token. Input is not
   echoed; each accepted character prints an ASCII `*`. The token is validated with a
   live `GET /user` call, so a typo is caught immediately rather than at first
   refresh. You get three attempts.
2. **Workspace.** The wizard lists every workspace the token can see. One workspace is
   accepted without a question; several are always presented as a numbered choice and
   never auto-picked, because guessing would silently show the wrong workspace's tasks
   forever. Zero workspaces is a dead end with an actionable message.

Your numeric user id is not a question: it comes from the `GET /user` reply that
validated the token. The wizard then writes `config.toml` (owner-only, `0600`, on
unix) and starts the app.

Every auth and network verdict is reached before the alternate screen is entered, so
no credential error is ever reported from inside the TUI.

## Configuration

`~/.config/clickup-tui/config.toml` on every platform, including Windows — the home
directory comes from `$HOME`, falling back to `$USERPROFILE`.

Print the exact path with `clickup-tui --config-path`.

Writes made by the app go through `toml_edit`, so your comments, formatting, and any
unknown keys survive an in-app edit.

### Keys

| Key | Type | Default | Meaning |
|-----|------|---------|---------|
| `api_token` | string | `""` | ClickUp personal API token, or an `op://` reference |
| `user_id` | string | `""` | Your numeric ClickUp user id. Empty is fine: startup detects it and writes it back |
| `team_id` | string | `""` | Workspace id. Empty means "use the first workspace the token can see" |
| `auto_refresh` | bool | `true` | Refresh from ClickUp on startup |
| `[status_groups]` | table | empty | Per-status group overrides (below) |

### Token precedence

The environment variable `CLICKUP_API_TOKEN` is consulted **before** `api_token` in
`config.toml`. It is trimmed, and a whitespace-only value counts as unset.

### 1Password references

Either source — the environment variable or `api_token` — may hold a 1Password secret
reference instead of the literal token. Anything starting with `op://` is resolved at
startup by shelling out to `op read --no-newline`, so the secret never sits in
plaintext on disk:

```toml
api_token = "op://Private/ClickUp/credential"
```

This needs the [1Password CLI](https://developer.1password.com/docs/cli/) on your
`PATH`. The resolved value lives in a private field of the in-memory config, and there
is no code path that can write a resolved secret back to `config.toml`.

### `[status_groups]`

Statuses whose type-based default is wrong for you go in this table. Keys are bare,
lowercased status names and apply across every list; if two lists use one word with
opposite meanings, you have to pick one.

```toml
[status_groups]
"qa testing"  = "Waiting"
"to validate" = "Waiting"
"in progress" = "MyAction"
```

Allowed groups are `MyAction`, `Waiting`, `Backlog`, and `Done`. Parsing is forgiving:
case-insensitive, and spaces, underscores and hyphens are ignored, so `my action`,
`my_action` and `MYACTION` all work. `Snoozed` is rejected —
snoozing comes from the local overlay, so a status could never map onto it. An
unknown group name or a `Snoozed` mapping is skipped with a warning printed at
startup, not a hard failure.

You rarely need to edit this by hand:

- **`M`** opens a read-only overlay listing every status the app has seen, how often it
  appears, which group it resolves to, and whether that came from `config`, the
  `api default`, or `fallback`.
- **`m`** on a selected task opens a picker for that task's status. Choosing a group
  writes the `[status_groups]` entry to `config.toml` and re-resolves every loaded
  task immediately. The picker also offers "Clear mapping", which removes the entry
  and shows you which API default would take over.

Both are reading and writing the same table you would edit by hand; the file is
re-read from disk immediately before each edit so an external editor is not clobbered.

## CLI flags

```
clickup-tui - a TUI for organizing ClickUp tasks

Usage: clickup-tui [OPTIONS]

Options:
  -h, --help           Print this help text and exit
  -V, --version        Print version information and exit
      --setup          Run the interactive first-run setup wizard, then start
                       normally in the same process
      --token <TOKEN>  Non-interactive setup seed: supply the API token the
                       wizard would otherwise prompt for. Implies --setup.
                       This is NOT a per-run override of an existing config;
                       the wizard still validates the token, resolves the
                       workspace, and rewrites config.toml.
                       WARNING: the value is visible to other processes via the
                       process list and may land in your shell history, so
                       prefer interactive --setup unless you are scripting a
                       non-TTY environment such as CI.
      --offline        Skip all network access and show cached tasks read-only
      --show-user-id   Print the configured ClickUp user id and exit. Output is
                       the bare number plus a newline, so USER_ID=$(clickup-tui
                       --show-user-id) works
      --config-path    Print the path of config.toml and exit
```

Repeated flags are accepted rather than rejected: the boolean flags are idempotent,
and a repeated `--token` keeps the last value. When several terminal actions are
combined the highest-priority one wins: `--help` > `--version` > `--config-path` >
`--show-user-id`. An unrecognized argument is a usage error (exit 2) regardless of
what else is present.

## Keybindings

### Normal mode

| Key | Action |
|-----|--------|
| `j` / `k`, `Down` / `Up` | Move the selection, or scroll the focused pane |
| `g` / `G` | First / last row |
| `Ctrl+d` / `Ctrl+u` | Half page down / up |
| `h` / `l` | Previous / next tab |
| `1`-`5` | Jump to tab (My Action, Waiting, Backlog, Done, Snoozed) |
| `Tab` | Switch pane focus (task list / preview) |
| `o`, `Enter` | Open the selected task in the browser |
| `y` | Copy the selected task to the clipboard |
| `p` | Toggle pin |
| `s` | Snooze (prompts for a number of days) |
| `S` | Unsnooze |
| `/` | Global fuzzy search |
| `r` | Refresh from ClickUp |
| `c` | Change status (opens the status picker) |
| `P` | Change priority (opens the priority picker) |
| `u` | Undo the last change |
| `m` | Map the selected task's status to a group |
| `M` | Show every status and how it is grouped |
| `?` | Help overlay |
| `q`, `Ctrl+C` | Quit |

Bindings are exact: `Ctrl+u` is half-page-up, never undo, because the modifier arms
are matched before the plain-character arms. `Ctrl+C` quits
from any mode.

### Search (`/`)

Typing builds the query. `j` and `k` are query text, **not** navigation — use
`Down`/`Up` to move through results. `Enter` opens the highlighted result in the
browser and returns to normal mode; `Esc` cancels; `Backspace` deletes.

Search is fuzzy across name, list, status, description, and tags, over all tasks
regardless of which tab you are on.

### Snooze (`s`)

Digits only; anything else is ignored. `Enter` confirms, `Esc` cancels, `Backspace`
deletes.

### Pickers (`c`, `P`, `m`)

`j`/`k` or `Down`/`Up` move, `Enter` commits, `Esc` closes. In the **priority** picker
only, `0`-`4` apply a value directly without a second keypress: the five rows are
fixed. Status pickers are not numbered, because a list's statuses vary and numbering
them would be a shortcut to the wrong row.

### Help (`?`) and status map (`M`)

Both scroll with `j`/`k`, arrows, `g`/`G`, and `Ctrl+d`/`Ctrl+u`. `Esc` or `q` closes;
`?` and `M` respectively toggle their own overlay closed.

## Changing tasks

Two fields can be written back to ClickUp, and only through their pickers:

- **`c`** — status. The legal statuses come from the task's own list, fetched lazily
  the first time you open the picker for that list and cached afterwards. Nothing is
  hardcoded, so the picker always offers exactly what ClickUp will accept.
- **`P`** — priority. Urgent, High, Normal, Low, or Clear.

Each change is applied locally at once and sent as a single-field `PUT`, and the status
bar shows `Saving ...`. Exactly one write may be in flight at a time; pressing a write
key while one is pending is refused with "A change is still saving", which makes
same-task races impossible. The `PUT` response is the whole updated task, so it is swapped in
without a follow-up read.

If the server coerces the value — a status changed by an automation, or another
writer winning — the status bar says so and tells you to press `r`. If the write
fails, the task is rolled back to exactly its pre-keypress state.

### Undo

**`u`** consumes a single undo slot. There is no redo, and no stack: one slot,
holding the previous value of the last successful user-initiated change. After a successful change the status
bar reads `Changed ... (u to undo)`.

The slot is cleared when it is consumed, when a refresh completes (the pre-refresh
value is no longer meaningful), and on exit. An undo does not arm another undo, so `u`
cannot be used to toggle a field back and forth. A *failed* write leaves the slot
alone: it refers to an earlier, still-applied change.

## Offline behaviour

Every online launch issues one `GET /user`. That is the single place a rejected token
and an unreachable network are told apart:

- **Token rejected (401)** — the session opens read-only over your cached tasks with a
  sticky orange banner: `OFFLINE - token rejected (401). Showing cached tasks. Quit
  (q) and run: clickup-tui --setup`.
- **Anything else** — treated as transient. The session is offline for now, with no
  sticky banner.
- **`--offline`** — no network access at all, with the banner `OFFLINE - started with
  --offline. Showing cached tasks.`

The banner is sticky because the condition is: it never clears itself. A transient
status message temporarily outranks it in the status bar, so a write refused while
offline does not look like a dead keybinding.

Offline, the write keys (`c`, `P`, `u`) refuse with "Not available offline - ClickUp is
unreachable or the token was rejected". Everything local still
works: navigation, search, pin, snooze, unsnooze, `y`, `o`, `m`, `M`. Pressing `r`
retries; a successful refresh clears the offline state, the auth flag, and the banner, and after a 401 it re-resolves the token first, so rotating a
1Password secret and pressing `r` is enough.

If the app is offline and there is **no** cache to fall back on, it refuses to start
and prints what to do about it, rather than opening an empty screen.

A flaky refresh mid-session does **not** flip the session read-only; only a rejected
token or the startup preflight does.

## Data storage

Four files, all under `~/.config/clickup-tui/`:

| File | Contents |
|------|----------|
| `config.toml` | Token (or `op://` reference), `user_id`, `team_id`, `auto_refresh`, `[status_groups]` |
| `local_state.json` | Per-task pins and snooze dates, plus the last-refresh timestamp |
| `tasks_cache.json` | The last fetched task list, for offline and instant startup |
| `workspace_meta.json` | Task types, statuses and their colours, so an offline start still renders real labels |

Nothing leaves your machine except requests to ClickUp's API. Of your data, only
**status** and **priority** are ever written back, and only through the pickers
described above. The local overlay — pins and snoozes, and the ordering they drive — is
never synced to ClickUp and has no ClickUp representation.

## Theme

The [Spaceduck](https://github.com/pineapplegiant/spaceduck) palette, as RGB colors
rather than terminal-dependent ANSI. Task status colours are the real chip colours
reported by your workspace, not a fixed table.

## License

MIT

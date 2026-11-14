# Help overlay

`?` opens a centered, scrollable ` Help ` popup over the tab view. It has sections `NAVIGATION`, `ACTIONS`, `CHANGING TASKS`, `GROUPING`, `GENERAL`, `PRIORITY` and `STATUS COLORS`, the last listing the workspace's own status colours. `Esc`, `q` or `?` closes it without quitting the app.

## Sub-features

- `help-open` shows the popup with footer `[Esc/q/?] close help`.
- `help-scroll` scrolls with `j`/`k`, arrows, `g`/`G`, `Ctrl+d`/`Ctrl+u`.
- `help-close-esc` closes with `Esc`.
- `help-close-q` closes with `q` and does not quit.
- `help-close-toggle` closes with a second `?`.

## How to get to it (user POV)

- Press `?` from the tab view. The status bar hint lists `[?]help`.

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md).

- **Open.** Press `?`. Step `key ?`. The popup shows ` Help ` and `NAVIGATION`, and the status bar reads `[Esc/q/?] close help`.
- **Scroll.** Press `G`. Step `key G`. `NAVIGATION` scrolls out of view and `STATUS COLORS` is visible.
- **Close with Esc.** Step `key Esc`. The popup is gone and `[j/k] nav` is back.
- **Close with q.** Steps `key ?`, `key q`. The popup closes and the app keeps running: ` ClickUp Tasks ` is still drawn.
- **Close with ?.** Steps `key ?`, `key ?`. The popup closes.

```bash
$S drive <RUN_ID> help <<'EOF'
wait Loaded \d+ tasks 90
key ?
expect ┌ Help 
expect NAVIGATION
expect \[Esc/q/\?\] close help
snap 1-open
key G
expect-not NAVIGATION
expect STATUS COLORS
snap 2-scrolled-to-bottom
key Esc
expect-not ┌ Help 
expect \[j/k\] nav
key ?
expect NAVIGATION
key q
expect-not ┌ Help 
expect ClickUp Tasks
snap 3-closed-with-q
key ?
expect ┌ Help 
key ?
expect-not ┌ Help 
snap 4-closed-with-toggle
EOF
```

If `q` had quit, the following `key ?` would fail with `AppGone`. The transcript ends with `TUI exited with 0` only after the driver's own `Ctrl+C`.

## Gotchas

- The popup covers the middle of the screen, but tab-bar and list text stay visible at its sides. Assert on `┌ Help ` and `NAVIGATION`, not on missing task rows.
- `STATUS COLORS` rows come from `workspace_meta.json`, filled by the first fetch. They change with the workspace.

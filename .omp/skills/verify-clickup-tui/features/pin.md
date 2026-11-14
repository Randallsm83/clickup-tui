# Pin a task

`p` toggles a local pin on the selected task. A pinned task shows `* ` at the start of its row, sorts above every other task in its group, and Details shows `Pinned`. Pins live only in `local_state.json` beside the config, never in ClickUp, and survive restarts and refreshes.

## Sub-features

- `pin-on` pins the selected task: status `Task pinned`, row marker `* `, row moves to the top of the group.
- `pin-stored` writes `"pinned": true` for that task id to `local_state.json`.
- `pin-persist` shows the marker and top position again after the app restarts and refetches.
- `pin-off` unpins with a second `p`: status `Task unpinned`, marker gone, `"pinned": false` stored.

## How to get to it (user POV)

- Select a task in any tab with `j`/`k`, then press `p`. Press `p` again to unpin.

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md): fresh run, nothing pinned yet.
- My Action has at least two rows.

- **Baseline.** Start the app. Steps `wait Loaded \d+ tasks 90`, `expect-not (?m)^ │\* `. No row is pinned.
- **Pin.** Select the second My Action row and press `p`. Steps `key j`, `key p`. Status `Task pinned`, and the first list row now starts with `│* `.
- **Stored.** Copy local state. Step `state 2-after-pin`. The JSON has `"pinned": true` for one task id.
- **Persist.** Quit and start again in the same run with a second `drive`. Steps `wait Loaded \d+ tasks 90`, `expect (?m)^ │\* `, `expect │Pinned +[│║█▲▼]`. The pinned task is still the first row, and since the selection starts on row 1, Details shows `Pinned`.
- **Unpin.** Press `p` on that first row. Steps `key g`, `key p`. Status `Task unpinned`, no row starts with `│* `, and `state 4-after-unpin` shows `"pinned": false`.

```bash
$S drive <RUN_ID> pin <<'EOF'
wait Loaded \d+ tasks 90
expect-not (?m)^ │\* 
snap 1-before
key j
key p
expect Task pinned
expect (?m)^ │\* 
snap 2-pinned
state 2-after-pin
EOF

$S drive <RUN_ID> pin <<'EOF'
wait Loaded \d+ tasks 90
expect (?m)^ │\* 
expect │Pinned +[│║█▲▼]
snap 3-after-restart
key g
key p
expect Task unpinned
expect-not (?m)^ │\* 
snap 4-unpinned
state 4-after-unpin
EOF
```

Then confirm the side effect from the copies. `jq '.overlays | map_values(.pinned)' "$STATE/evidence/<RUN_ID>/pin/2-after-pin.local_state.json"` shows one id with `true`, and the same query on `4-after-unpin.local_state.json` shows that id with `false`. Compare `1-before.txt` and `2-pinned.txt`: the second row moved to the top. The second transcript logs `started …` with a new PID, which proves the restart.

## Gotchas

- The selection stays at the same row index after pinning, while the pinned task moves to row 1. Details then shows whichever task now sits at the old index.
- Pinning a parent lifts its subtasks with it, since the tree is sorted as a whole.
- The pin marker `* ` is in the list pane's first column. Anchor the regex to the start of the line (`(?m)^ │\* `), because Details text can also contain `│* ` bullets.
- Pins are keyed by ClickUp task id. A task that leaves the fetch keeps its entry in `local_state.json`.
- `cleanup` deletes the run's `local_state.json`; only the `state` copies in evidence remain.

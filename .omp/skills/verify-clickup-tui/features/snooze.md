# Snooze a task

`s` asks for a number of days and moves the selected task to the Snoozed tab until then. `S` (shift) brings a snoozed task back to its own group. Snoozes are local only, stored in `local_state.json`.

## Sub-features

- `snooze-prompt` opens the `Days:` prompt in the status bar.
- `snooze-cancel` leaves the prompt with `Esc` and changes nothing.
- `snooze-invalid` shows `Invalid number` when `Enter` is pressed with no digits.
- `snooze-digits` accepts digits only; other characters are ignored.
- `snooze-confirm` snoozes with digits and `Enter`: status `Task snoozed for N days`, `Snoozed (1)`.
- `snooze-tab` lists the task in Snoozed, with Details `Snoozed until <date>`.
- `snooze-stored` writes `snoozed_until` for that task id.
- `snooze-undo` unsnoozes with `S`: status `Task unsnoozed`, `Snoozed (0)`.

## How to get to it (user POV)

- Select a task, press `s`, type the days, press `Enter`.
- Press `5` to see snoozed tasks; select one and press `S` to unsnooze.

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md): fresh run, `Snoozed (0)`.
- The first My Action row is assigned to the user, not a context parent. True on 2026-11-13 (`CUST-2554`); check `1-selected.txt`.

- **Prompt.** Press `s` on the first My Action row. Step `key s`. The status bar shows `Days:` with `[Esc] cancel  [Enter] confirm`.
- **Cancel.** Press `Esc`. Step `key Esc`. The normal hint `[j/k] nav` returns; still `Snoozed (0)`.
- **Invalid.** Press `s` then `Enter`. Steps `key s`, `key Enter`. The status reads `Invalid number`; still `Snoozed (0)`.
- **Confirm.** Press `s`, type `3x`, then `Enter`. Steps `key s`, `type 3x`, `key Enter`. The prompt shows `Days: 3` (the `x` is dropped), then the status reads `Task snoozed for 3 days` and the tab bar shows `Snoozed (1)`.
- **Stored.** Step `state 4-after-snooze`. One overlay has a `snoozed_until` about three days ahead.
- **Snoozed tab.** Press `5`. Step `key 5`. The list title is ` 1 tasks ` and Details shows `Snoozed until`.
- **Unsnooze.** Press `S`. Step `key S`. Status `Task unsnoozed`, `Snoozed (0)`, and the list shows ` No tasks `.

```bash
$S drive <RUN_ID> snooze <<'EOF'
wait Loaded \d+ tasks 90
expect Snoozed \(0\)
snap 1-selected
key s
expect Days:.*\[Esc\] cancel  \[Enter\] confirm
snap 2-prompt
key Esc
expect \[j/k\] nav
expect Snoozed \(0\)
key s
key Enter
expect Invalid number
expect Snoozed \(0\)
snap 3-invalid
key s
type 3x
expect Days: 3 +\[Esc\]
key Enter
expect Task snoozed for 3 days
expect Snoozed \(1\)
snap 4-snoozed
state 4-after-snooze
key 5
expect ┌ 1 tasks
expect Snoozed until
snap 5-snoozed-tab
key S
expect Task unsnoozed
expect Snoozed \(0\)
expect ┌ No tasks
snap 6-unsnoozed
state 6-after-unsnooze
EOF
```

Then `jq '.overlays' "$STATE/evidence/<RUN_ID>/snooze/4-after-snooze.local_state.json"` shows one id with a `snoozed_until` timestamp, and `6-after-unsnooze.local_state.json` shows it as `null`.

## Gotchas

- `S` is shift+s; `key S` sends the capital letter, which is what the app reads.
- Snooze a task that is assigned to you. Snoozing a context parent (an unassigned parent shown above your subtask, in a muted color) prints `Task snoozed for N days` and stores the date, but nothing moves: Snoozed only lists your own tasks, and the parent stays as context. This was observed on 2026-11-13 with `CUST-2027`, the parent of `CUST-2279`.
- `Enter` here is safe; with the group picker it is the only place the map sends `Enter`.
- If a journey fails between snooze and unsnooze, the run keeps the snooze. Run `cleanup` and `launch` a new run instead of continuing from a dirty state.
- Counts can shift between runs because the data is live. Assert `Snoozed (N)` deltas, not the other groups' counts.
- In the prompt the status bar shows the `Days:` line, so the app's `Snooze for how many days?` message is never visible.

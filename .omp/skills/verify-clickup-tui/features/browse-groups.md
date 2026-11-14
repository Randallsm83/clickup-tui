# Browse task groups

On start the app fetches every task assigned to the user, page by page, and sorts each one into one of five responsibility tabs: My Action, Waiting, Backlog, Done and Snoozed. Each tab shows a count. The user moves between tabs, moves the selection, reads the selected task in the Details pane, scrolls that pane, and refreshes from ClickUp.

## Sub-features

- `browse-load` shows `Fetching tasks... page N` while loading, then `Loaded N tasks` with counts in the tab bar.
- `browse-tab-number` switches tabs with `1`-`5`.
- `browse-tab-cycle` cycles tabs with `l` and `h`, wrapping at both ends.
- `browse-move` moves the selection with `j`/`k`, `g`/`G` (first/last) and `Ctrl+d`/`Ctrl+u` (half page), updating Details.
- `browse-empty` shows ` No tasks ` and `No task selected` for an empty tab.
- `browse-focus` moves focus to Details with `Tab`, where `j`/`k` scroll it.
- `browse-refresh` refetches with `r` and shows `Loaded N tasks` again.

## How to get to it (user POV)

- Start `clickup-tui`; the My Action tab is shown and fills when the fetch ends.
- Press `1`-`5`, or `h`/`l`, to change tabs.
- Press `j`/`k`, `Down`/`Up`, `g`/`G`, `Ctrl+d`/`Ctrl+u` to move; `Tab` to switch pane focus.
- Press `r` to refresh.

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md): fresh run, doctor passes, `Snoozed (0)`.
- Done and My Action each have more than half a screen of tasks (true on 2026-11-13: 274 and 28).
- The first My Action row's Details is longer than the pane, so it shows a `▲`/`▼` scrollbar. True on 2026-11-13 (`CUST-2554`, long description); check `06-first-row.txt`.

- **Load.** Start the app. Step `wait Loaded \d+ tasks 90`. The status bar shows `Loaded N tasks`, and the tab bar shows `My Action (N)  |  Waiting (N)  |  Backlog (N)  |  Done (N)  |  Snoozed (0)`. The right pane is ` Details `.
- **Number keys.** Press `4`. Step `key 4`. The list title becomes ` N tasks ` with N ≥ 1, and the status message is gone.
- **Empty tab.** Press `5`. Step `key 5`. The list title is ` No tasks ` and Details shows `No task selected`.
- **Wrap forward.** Press `l` on Snoozed, the last tab. Step `key l`. The view returns to My Action (` N tasks `, Details shows a task).
- **Wrap backward.** Press `h` on My Action. Step `key h`. The view is Snoozed again: ` No tasks `.
- **Pane focus.** On the first My Action row, press `Tab` then `j` twice. Steps `key 1`, `snap`, `key Tab`, `key j`, `key j`, `snap`. Details scrolls by two lines while the list is unchanged.
- **Move.** Press `Tab` back, then `G`, `g`, `Ctrl+d`. Steps `key Tab`, `key G`, `snap`, `key g`, `key C-d`, `snap`. Details shows a different task in the first-row, last-row and half-page snaps.
- **Refresh.** Press `r`. Steps `key r`, `wait Loaded \d+ tasks 90`. The status bar shows `Loaded N tasks` again.

```bash
$S drive <RUN_ID> browse-groups <<'EOF'
wait Loaded \d+ tasks 90
expect My Action \(\d+\)  \|  Waiting \(\d+\)  \|  Backlog \(\d+\)  \|  Done \(\d+\)  \|  Snoozed \(0\)
expect Details
snap 01-loaded
key 4
expect-not Loaded \d+ tasks
expect ┌ [1-9]\d* tasks
snap 02-done
key 5
expect ┌ No tasks
expect No task selected
snap 03-snoozed-empty
key l
expect ┌ [1-9]\d* tasks
expect-not No task selected
snap 04-wrap-to-my-action
key h
expect ┌ No tasks
snap 05-wrap-back-to-snoozed
key 1
snap 06-first-row
key Tab
key j
key j
snap 07-details-scrolled
key Tab
key G
snap 08-last-row
key g
key C-d
snap 09-half-page
key r
wait Loaded \d+ tasks 90
snap 10-refreshed
EOF
```

Then compare the Details pane in `06-first-row.txt` and `07-details-scrolled.txt` (same task and same list, Details text shifted up two lines), and in `06-first-row.txt`, `08-last-row.txt` and `09-half-page.txt` (three different tasks).

## Gotchas

- The highlighted row, the active tab and the focused pane are shown only by color. Text snaps cannot show them, so prove them through the list title and the Details content.
- Details scrolls only when its content is longer than the pane. On a task with a short description, `Tab` then `j` changes nothing on screen.
- A tab's count equals its list length, including unassigned parent tasks pulled in as context rows above a subtask, which are shown in a muted color.
- Waiting was `(0)` on 2026-11-13 because no status maps to Waiting by default. Use Done for the non-empty check, and [status-mapping](./status-mapping.md) to fill Waiting.
- The first fetch pages through every assigned task and backfills parents, so it can take 10-20 s. Keep the `wait` at 90 s.
- If the fetch returns warnings, the ready line is the warnings joined by ` | ` instead of `Loaded N tasks`, and the `wait` times out. Read `FAILED.txt`.
- `o`/`Enter` (open in browser) and `y` (copy) act on the user's real desktop; the driver refuses them.
- Any key clears the status message.
- A refresh replaces the task set from ClickUp, so counts may move between `01-loaded` and `10-refreshed` if someone edits tasks meanwhile.

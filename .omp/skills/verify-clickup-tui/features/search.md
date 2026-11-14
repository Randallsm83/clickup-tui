# Global search

`/` opens a full-screen fuzzy search across every fetched task in every tab. Results update as the user types, ranked by match quality, with a Preview pane for the highlighted result. `Esc` returns to the tab view.

## Sub-features

- `search-open` opens ` Global Search ` with an empty query: list title ` Type to search... `, Preview `No task selected`.
- `search-filter` lists ` N results ` as characters are typed.
- `search-select` moves the highlight with `Down`/`Up` and updates ` Preview `.
- `search-text-jk` treats `j` and `k` as query text, not navigation.
- `search-edit` widens results again on `Backspace`.
- `search-none` shows ` No matches ` for a query nothing matches.
- `search-cancel` closes search with `Esc` and restores the tab view.

## How to get to it (user POV)

- Press `/` from the tab view.
- Type a query; use `Down`/`Up` to pick a result; `Esc` to leave.
- `Enter` opens the highlighted result in the browser (not driven here).

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md).
- At least two fetched tasks match `fort` (true for the `DH Clickup` user, whose FORT-* tasks are assigned; 194 matched on 2026-11-13).

- **Open.** Press `/`. Step `key /`. The box title is ` Global Search `, the footer reads `[↑/↓] select [Enter] open [Esc] cancel`, the list title is ` Type to search... `, and Preview shows `No task selected`.
- **Filter.** Type `fort`. Step `type fort`. The box shows `/ fort│` and the list title is ` N results ` with N ≥ 1.
- **Select.** Press `Down`. Step `key Down`. The ` Preview ` content changes to the second result.
- **No match.** Type `ǂǂ` (U+01C2, absent from every task). Step `type ǂǂ`. The box shows `/ fortǂǂ│` and the list title is ` No matches `.
- **Edit.** Press `Backspace` twice. Steps `key Backspace` ×2. The box shows `/ fort│` and ` N results ` returns with the same N as in `2-filtered`.
- **j/k are text.** Type `jk`. Step `type jk`. The box shows `/ fortjk│`. Remove them with two `Backspace`.
- **Cancel.** Press `Esc`. Step `key Esc`. The tab bar ` ClickUp Tasks ` and the normal hint `[j/k] nav` are back.

```bash
$S drive <RUN_ID> search <<'EOF'
wait Loaded \d+ tasks 90
key /
expect Global Search
expect \[↑/↓\] select \[Enter\] open \[Esc\] cancel
expect ┌ Type to search\.\.\.
expect No task selected
snap 1-open-empty
type fort
expect / fort│
expect ┌ [1-9]\d* results
snap 2-filtered
key Down
snap 3-second-result
type ǂǂ
expect / fortǂǂ│
expect ┌ No matches
snap 4-no-match
key Backspace
key Backspace
expect / fort│
expect ┌ [1-9]\d* results
snap 5-edited-back
type jk
expect / fortjk│
snap 6-jk-as-text
key Backspace
key Backspace
key Esc
expect ClickUp Tasks
expect \[j/k\] nav
snap 7-cancelled
EOF
```

Then compare the ` N results ` count in `2-filtered.txt` and `5-edited-back.txt` (equal), and the Preview pane in `2-filtered.txt` and `3-second-result.txt` (different).

## Gotchas

- `Enter` in search opens the highlighted task's URL in the user's real browser; the driver refuses it.
- An empty query lists nothing (` Type to search... `), not every task.
- Matching is fuzzy (characters in order, not a substring) over name, list, status, description and tags. Short ASCII queries therefore match many tasks through long descriptions. Use a character no task contains (`ǂ`) for the no-match state.
- The box draws a `│` cursor right after the query, so `/ fort│` tells `fort` apart from a longer query that starts with it.
- Search covers every group, including Done and snoozed tasks, and replaces the tab view until `Esc`.

# Status mapping

Groups come from each ClickUp status's type unless the user overrides them. `M` opens a read-only ` Status mapping ` overlay listing every status seen, how many tasks have it, its type, the group it resolves to, and where that came from (`config`, `api default` or `fallback`). `m` on a task opens a `Map status "<status>" to group` picker. Choosing a group writes `[status_groups]` to `config.toml` and re-groups every task at once. `Clear mapping` removes the entry again.

## Sub-features

- `map-overlay` opens the status map with `M`, which scrolls with `j`/`k` and closes with `Esc`, `q` or `M`.
- `map-picker` opens the group picker for the selected task's status with `m`. `*` marks the current choice: `Clear mapping (use API default: <group>)` when unmapped.
- `map-set` maps the status to a group: status `Mapped "<s>" -> <Group> (saved to config.toml)`, tab counts move, and `config.toml` gains the entry.
- `map-source` shows `config` as the source in the status map for a mapped status.
- `map-clear` clears the mapping: status `Cleared mapping for "<s>" - now <Group> (api default)`, and the entry leaves `config.toml`.

## How to get to it (user POV)

- Press `M` anywhere in the tab view.
- Select a task, press `m`, move with `j`/`k`, press `Enter` (or `Esc` to cancel).

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md): no `[status_groups]`, `Waiting (0)`.
- The first My Action row is assigned to the user, and its status resolves to My Action by `api default`. Its status is the only one that will land in Waiting, so the first Waiting row after mapping carries the same status. True on 2026-11-13: `CUST-2554`, status `development`, the only task with that status.

- **Overlay.** Press `M`. Step `key M`. ` Status mapping ` shows rows ending in `api default`, with footer `[j/k] scroll  [Esc/q/M] close`. Press `M` again; it closes.
- **Picker.** Press `m` on the first My Action row. Step `key m`. A `Map status "<s>" to group` picker shows `My Action`, `Waiting`, `Backlog`, `Done` and `* Clear mapping (use API default: My Action)`.
- **Map to Waiting.** Move up three rows to `Waiting` and press `Enter`. Steps `key k` ×3, `key Enter`. The status reads `Mapped "<s>" -> Waiting (saved to config.toml)` and the tab bar shows `Waiting (N)` with N ≥ 1.
- **Stored.** Step `state 3-after-map config.toml`. The copy has `[status_groups]` with `"<s>" = "Waiting"`.
- **Source.** Press `M`. Step `key M`. The status's row now ends with `Waiting` and source `config`.
- **Clear.** Close the overlay, open Waiting, and press `m` on its first row. Then move down three rows to `Clear mapping` and press `Enter`. Steps `key Esc`, `key 2`, `key m`, `key j` ×3, `key Enter`. The picker first shows `* Waiting`, and the status then reads `Cleared mapping for "<s>" - now My Action (api default)` with `Waiting (0)`.
- **Stored again.** Step `state 6-after-clear config.toml`. The entry is gone.

```bash
$S drive <RUN_ID> status-mapping <<'EOF'
wait Loaded \d+ tasks 90
expect Waiting \(0\)
key M
expect Status mapping
expect \[j/k\] scroll  \[Esc/q/M\] close
expect api default│
snap 1-status-map
key M
expect-not Status mapping
key m
expect Map status ".*" to group
expect \* Clear mapping \(use API default: My Action\)
snap 2-picker
key k
key k
key k
key Enter
expect Mapped ".*" -> Waiting \(saved to config\.toml\)
expect Waiting \([1-9]\d*\)
snap 3-mapped
state 3-after-map config.toml
key M
expect Waiting +config +│
snap 4-status-map-config
key Esc
key 2
expect ┌ [1-9]\d* tasks
key m
expect │\* Waiting
snap 5-picker-on-waiting
key j
key j
key j
key Enter
expect Cleared mapping for ".*" - now My Action \(api default\)
expect Waiting \(0\)
snap 6-cleared
state 6-after-clear config.toml
EOF
```

Then `grep -A2 status_groups "$STATE/evidence/<RUN_ID>/status-mapping/3-after-map.config.toml"` shows the mapped status, and the same grep on `6-after-clear.config.toml` shows no entry under the table.

## Gotchas

- Mapping applies to the status name in every list, so mapping a common status (`in review`) moves many tasks at once. That is fine in an isolated run, but the Waiting tab's first row then may not carry the status you mapped.
- The picker cursor starts on the current choice and stops at the ends (no wrap). From `Clear mapping` (row 5), `k` ×3 reaches `Waiting`; from `Waiting` (row 2), `j` ×3 reaches `Clear mapping`.
- `Snoozed` is not offered: snoozing comes from the local overlay, not from a status.
- `state … config.toml` drops the `api_token` line, so the vault reference never reaches evidence.
- `m` writes only the run's `config.toml`. The `c`/`P` pickers, which write to ClickUp, look similar but are refused by the driver.

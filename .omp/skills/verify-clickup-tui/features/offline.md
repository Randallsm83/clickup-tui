# Offline start

`clickup-tui --offline` is documented (README "Offline behaviour", `--help`) to skip all network access and open read-only over the cached task list. It should show the sticky banner `OFFLINE - started with --offline. Showing cached tasks.` and refuse the write keys with `Not available offline - …`. Navigation, search, pin, snooze, `m` and `M` keep working.

## Sub-features

- `offline-start` opens over `tasks_cache.json` with the `OFFLINE - started with --offline` banner and no fetch.
- `offline-sticky` keeps the banner; it never clears itself and no `Loaded N tasks` appears.
- `offline-local` keeps local features working, for example search over the cached tasks.
- `offline-no-cache` refuses to start without a cache: `--offline was given, but there are no cached tasks to show.`
- `offline-write-refusal` refuses `c`, `P` and `u` with `Not available offline - …` (not driven; the driver refuses those keys).

## How to get to it (user POV)

- Run `clickup-tui --offline` after at least one online start has written the cache.

## Driving it with verify-clickup-tui

Preconditions:

- Baseline from [README.md](./README.md), plus at least one online recipe already run in this run, so `tasks_cache.json` exists.

- **Start offline.** Launch with `--offline`. Steps `sleep 2`, then `expect OFFLINE - started with --offline\. Showing cached tasks\.` and `expect-not Fetching tasks`. The banner is in the status bar and the cached counts fill the tab bar.
- **Stays offline.** Wait 20 s. Steps `sleep 20`, `expect OFFLINE - started with --offline`, `expect-not Loaded \d+ tasks`. No fetch happened.
- **Local search.** Press `/` and type `fort`. Steps `key /`, `type fort`, `expect ┌ [1-9]\d* results`. Results come from the cache.

```bash
$S drive <RUN_ID> offline -- --offline <<'EOF'
sleep 2
snap 1-start
expect My Action \([1-9]\d*\)
expect OFFLINE - started with --offline\. Showing cached tasks\.
expect-not Fetching tasks
sleep 20
snap 2-after-20s
expect OFFLINE - started with --offline
expect-not Loaded \d+ tasks
key /
type fort
expect ┌ [1-9]\d* results
snap 3-search-offline
EOF
```

## Gotchas

- **Fails on 0061470 (finding).** With the default `auto_refresh = true`, `--offline` still fetches. `run_app` starts a fetch when `auto_refresh || tasks.is_empty()` and never checks the forced-offline flag (`src/main.rs:323`). `1-start.txt` shows `Fetching tasks... page 1` at 2 s instead of the banner, and by about 20 s the status bar reads `Loaded N tasks`. A successful fetch then sets `offline = false` and clears the banner (`src/main.rs:492-494`), so the session is fully online and the write keys are live. This was observed on 2026-11-13 (run `v2explore`, `offline-probe`). The recipe fails at `expect OFFLINE - started with --offline…` until this is fixed. Do not change the recipe to pass.
- Reading the code, `auto_refresh = false` in `config.toml` would skip that startup fetch. That is a different user setting, not a fix for `--offline`, and it is not driven here.
- Without `tasks_cache.json` the app exits before the TUI with `--offline was given, but there are no cached tasks to show.`, so the driver sees `AppGone` at the first key.
- The write-refusal message cannot be driven: the driver refuses `c`, `P` and `u` in every mode, so no route can reach a live write.

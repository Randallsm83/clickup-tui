---
name: formal-verify-write-back
description: "Model-check how clickup-tui writes a status or priority back to ClickUp: the optimistic write, the single in-flight PUT, refresh generations, rollback and the undo slot. Use before finishing any change to App::can_write, start_write, request_undo, confirm_picker, picker_digit, write_succeeded, write_failed, apply_fetch or set_tasks, to RunCtx::start_fetch, is_current or dispatch, to handle_fetch or handle_update in src/main.rs, to events::spawn_fetch or spawn_update, or to ClickUpClient::update_task or send_with_retry; also when a bug report says a saved change disappeared, reverted, or undo wrote the wrong value."
---

# Verify the write-back protocol

clickup-tui shows a status or priority change at once, sends it to ClickUp as one PUT, and replaces the whole task list when a refresh lands. Keys, refresh results and write results reach the event loop in any order. Unit tests in `src/app.rs` check each step alone. This skill checks every order of the steps, in a small TLA+ model, and then replays the model's steps on the real `App` so that the model cannot drift from the code unnoticed.

Sync commit: `0061470d3f063c07aa85e4f3a01e6de62f956546`

The model and the replay were last confirmed to describe the code at this commit. Move it only as "When the covered code changed" says.

## The rules

Each rule is one config in `model/`. "Settled" means no refresh and no write is on its way to or from ClickUp.

| Rule | What it says | Harm when it breaks |
| --- | --- | --- |
| `OneWriteInFlight` | At most one PUT is in flight, and it is the one `pending_write` describes. | An acknowledgement is matched to another change, so rollback and undo use the wrong task's old value. |
| `UndoRestoresLastChange` | An armed undo slot names the task of the last change ClickUp acknowledged, and the value that task showed before the change. | `u` writes a value to a shared ClickUp task that the user did not choose and never saw there. |
| `ViewMatchesClickUp` | Once settled, the list shows the status and priority ClickUp stores. | A saved change looks lost, the user acts on a status that is not the real one, and the stale list is saved to `tasks_cache.json`. |
| `ViewMatchesAfterCleanRefresh` | The rule above, only after a refresh that began with nothing saving and that no change followed. | The same harm, caused by the refresh path alone. |
| `ViewMatchesAfterUndisturbedWrite` | The rule above, only for runs where no refresh was in flight during a write. | The same harm, caused by the write path alone. |
| `ViewMatchesAfterLostAck` | `ViewMatchesAfterUndisturbedWrite`, when ClickUp may store a write that the app is then told failed. | The app says "Change failed, reverted" while ClickUp holds the change. |

`ViewMatchesClickUp` is the promise. The current code breaks it (finding F1 below), so the two narrower rules guard the parts that hold today. `ViewMatchesAfterLostAck` fails too (finding F2).

## Does your change touch the verified code

It does when the diff changes a function in this table, or adds another place that writes `App::pending_write`, `App::undo`, `RunCtx::generation`, a task's `status` or `priority`, or that starts a refresh or a PUT. Line numbers are those of the sync commit.

| Model (`model/WriteBack.tla`) | Code | Kept in step by |
| --- | --- | --- |
| `local` | `status` and `priority` of `App::tasks` (`Task`, `src/models.rs:202`) | replay |
| `pending` | `App::pending_write` (`src/app.rs:286`), `PendingWrite` (`:201`) | replay |
| `undo` | `App::undo` (`src/app.rs:288`), `UndoEntry` (`:209`) | replay |
| `gen` | `RunCtx::generation` (`src/main.rs:64`) | reading |
| `fetches` | tasks started by `events::spawn_fetch` (`src/events.rs:91`) whose `FetchEvent` is not handled yet | reading |
| `updates` | tasks started by `events::spawn_update` (`src/events.rs:186`) whose `UpdateEvent` is not handled yet | reading |
| `server` | ClickUp itself | not applicable |
| `StartWrite` | `App::can_write` (`src/app.rs:489`), `App::start_write` (`:666`), then `RunCtx::dispatch` (`src/main.rs:122`) | replay, and reading for `dispatch` |
| `UserChange` | `App::confirm_picker_with` (`src/app.rs:445`) and `App::picker_digit` (`:580`), called at `src/main.rs:609` and `:615` | replay |
| `UserUndo` | `App::request_undo` (`src/app.rs:654`), called at `src/main.rs:696` | replay |
| `UserRefresh` | `RunCtx::start_fetch` (`src/main.rs:91`), called for `r` at `:687` and at startup at `:324` | reading |
| `FetchRead` | one page GET in `ClickUpClient::fetch_all_tasks` (`src/api.rs:555`) | reading |
| `FetchDone` | `FetchEvent::Done` arm of `handle_fetch` (`src/main.rs:465`): `RunCtx::is_current` (`:116`), then `App::apply_fetch` (`src/app.rs:944`) and `set_tasks` (`:933`) | replay for `apply_fetch`, reading for the generation guard |
| `FetchLost` | `handle.abort()` in `start_fetch`, and the `FetchEvent::Failed` arm of `handle_fetch` | reading |
| `ServerApply` | ClickUp storing the `PUT /task/{id}` from `ClickUpClient::update_task` (`src/api.rs:508`) | not applicable |
| `UpdateDone` | `handle_update` (`src/main.rs:533`), then `App::write_succeeded` (`src/app.rs:1171`) | replay |
| `UpdateFailed` | `handle_update`, then `App::write_failed` (`src/app.rs:1226`) | replay |
| `LostAcks = TRUE` | `send_with_retry` (`src/api.rs:311`) returns an error after a 2xx whose body cannot be read, `put_json` (`:441`) on a body it cannot decode, and any transport error that arrives after ClickUp processed the PUT | reading |
| one action is one step | `handle_event` (`src/main.rs:443`) runs to completion on the one event loop, `run_app` (`:312`) | reading |

"replay" means `conformance/src/main.rs` calls that code and checks what the model says about it. "reading" means only a person or agent comparing the model with the code keeps them in step: `src/main.rs` is a binary's root, so `RunCtx` and the `handle_*` functions cannot be called from outside it.

## Run it

From the repository root. `mise` and `cargo` must be on `PATH`; in this user's agent shells run `source ~/.config/zsh/agent-env.zsh` first.

```sh
.omp/skills/formal-verify-write-back/run.sh              # every rule, then the replay: about 25 seconds once built
.omp/skills/formal-verify-write-back/run.sh --self-test  # each rule against a broken model: about 15 seconds
```

`run.sh` needs TLC 1.7.4 at `~/.cache/tlaplus/tla2tools-1.7.4.jar` (or `TLA2TOOLS_JAR`) and checks its SHA-256. When the jar is missing it prints the `curl` command that fetches it from the tlaplus v1.7.4 GitHub release. Java comes from `mise exec java@temurin-21.0.13+9.0.LTS`; mise downloads that JDK if it is not installed. The replay builds with `cargo run --locked` from `conformance/Cargo.lock`; the first build compiles the dependencies, which adds about 15 seconds when the crates are already downloaded and needs the network when they are not. Set `FV_SKIP_CONFORMANCE=1` to check the model alone.

Nothing is written inside the repository. TLC output, the checked copy of the model and the replay output go to `${XDG_STATE_HOME:-~/.local/state}/verify-clickup-tui/formal-write-back/<time>-<pid>/`, and the build to `${XDG_STATE_HOME:-~/.local/state}/formal-clickup-tui/target`. The replay sets `HOME` to a directory under the system temp directory before it creates an `App`.

## Read the result

| Line | Meaning |
| --- | --- |
| `PASS <rule>` | TLC visited every state inside the bounds and the rule held. |
| `FAIL <rule> [KNOWN F1]` | The rule fails with the trace length recorded in `findings.tsv`. Nothing new. |
| `FAIL <rule> [NEW]` | A rule that held now fails. The numbered step names follow. |
| `FAIL <rule> [CHANGED F1: ...]` | A recorded finding fails by a different path. Treat it as new. |
| `PASS <rule> [STALE RECORD: ...]` | A recorded finding no longer fails. Confirm the fix, then delete its line in `findings.tsv` and its `replay_` function. |
| `DIVERGES <action>: <statement>` | The real `App` no longer does what the model's action says. The model is out of date for that action. Start with the first such line; later ones often follow from it. |
| `REPRODUCED [KNOWN F1] ...` | The finding's path, replayed on the real `App`, still ends with the list and ClickUp apart. |
| `NOT REPRODUCED [STALE RECORD: F1] ...` | The real `App` no longer shows the finding. If the rule still fails in the model, the model is behind the code. |
| `NOTICE covered code changed ...` | A covered file differs from the sync commit, by a commit or an uncommitted edit. The exit status does not change, and the replay only sees `App`. Do "When the covered code changed" before trusting a `PASS`. |

Exit status 0 means every rule holds, 3 means only recorded findings fail, 1 means something differs from the record, 2 means a tool could not run.

The baseline at the sync commit is exit status 3: four `PASS`, `FAIL ViewMatchesClickUp [KNOWN F1]`, `FAIL ViewMatchesAfterLostAck [KNOWN F2]`, `CONFORMS 21 statements`, two `REPRODUCED`.

Read every TLC result with the pstack `/statechart` skill: it turns a failing rule into its shortest path in plain words, and a passing model into a chart of the states. The spec and configs in the evidence directory are what it needs.

### A real bug, or a modeling error

1. Take the numbered steps of the failing rule and translate each one with the table above into the code's words.
2. Replay them on the real `App`: add a function next to `replay_view_matches_clickup` in `conformance/src/main.rs`, one call per step, and print whether the list and ClickUp differ at the end.
3. If the replay ends apart, the bug is real. Report it with the steps in the code's words. Do not weaken the rule or the model, and do not change product code unless the user asks. Once the owner knows, record it in `findings.tsv` so later runs can tell it from a new failure.
4. If the replay does not reproduce it, the model is wrong at some step. Find the step the code refuses or does differently, correct that action in `model/WriteBack.tla`, and add a `says(...)` statement for it in `conformance()` so the same drift is caught next time.

## Recorded findings

**F1: a refresh that overlaps a write can put the old value back.** `ViewMatchesClickUp`, 8 states. In the code's words:

1. The list shows task `a` with status `alpha`, and ClickUp stores `alpha`.
2. The user picks `beta` (`c`, Enter). `start_write` shows `beta` and one PUT leaves.
3. The user presses `r`. `start_fetch` starts generation 1.
4. The refresh receives the page with task `a` while ClickUp still stores `alpha`.
5. ClickUp stores `beta`.
6. `write_succeeded` runs. The list shows `beta` and undo is armed.
7. `FetchEvent::Done` arrives. Its generation is current, so `apply_fetch` replaces the list with what the refresh read: `alpha`. Undo is cleared.

Nothing is in flight, the list shows `alpha`, ClickUp stores `beta`, and `tasks_cache.json` is written with `alpha`. The same happens when the change is made while a refresh is already running, as the startup refresh is at the start of every session with `auto_refresh` on, the default. Nothing corrects it until the next refresh. `run.sh --self-test` shows that the rule holds in a model where a refresh that overlapped a write is dropped; the code has no such check.

**F2: a write that ClickUp stored can be reported as failed and rolled back.** `ViewMatchesAfterLostAck`, 4 states. The user picks `beta`, ClickUp stores it, and the app gets `UpdateEvent::Failed`: the response body could not be read or decoded, or the last retry hit a transport error after ClickUp processed the PUT. `write_failed` shows `alpha` again with "Change failed, reverted", and ClickUp stores `beta`.

Both are reproduced on the real `App` by the replay. F1 calls `apply_fetch` directly: the generation guard in `handle_fetch` passes for it because the refresh is the newest one started, which the replay cannot execute and the table marks as "reading".

## When the covered code changed

1. See what moved, and for each function in the table decide whether the model's action still says what the code does:

   ```sh
   git diff "$(sed -n 's/^Sync commit: `\(.*\)`$/\1/p' .omp/skills/formal-verify-write-back/SKILL.md)" -- src/app.rs src/main.rs src/events.rs src/api.rs src/models.rs
   ```

2. Where the code now does something else, change the action in `model/WriteBack.tla` and the matching `says(...)` statement in `conformance/src/main.rs` together, whether or not the change was intended: the model must say what the code does. A new field that takes part in the protocol becomes a variable; a new key or event becomes an action in `Next`.
3. Run `run.sh`. If a rule now fails as `[NEW]` or `[CHANGED]`, the code change broke it: go to "A real bug, or a modeling error". Then run `run.sh --self-test`. A `STALE` line there means an edit in the `mutant` list of `run.sh` no longer matches the model text; update it so each rule is still shown failing.
4. When a finding is fixed, its rule passes and its replay stops reproducing. Delete its line in `findings.tsv`, its `replay_` function and its entry above. When F1 is fixed, `ViewMatchesClickUp` holds on its own and the two narrower rules may go.
5. Move `Sync commit:` to the new commit, and update the line numbers in the table, only after `run.sh` exits 0 or 3 at that commit and every row of the table has been compared with the code. `run.sh` cannot make that comparison for the rows marked "reading".

For a larger catch-up after several unverified changes, use the pstack `/maintain-formal-verification-skill` skill.

## Bounds and assumptions

- 2 tasks, 3 values, 2 refreshes and 3 writes (changes and undos together) per run; tasks and values are interchangeable, so TLC checks one of each set of look-alike states: 93,361 distinct states per full config. A pass covers every order of steps inside these bounds, not longer runs.
- `LostAcks` is TRUE (the wider environment) for `OneWriteInFlight`, `UndoRestoresLastChange`, `ViewMatchesAfterCleanRefresh` and `ViewMatchesAfterLostAck`, and FALSE for `ViewMatchesClickUp` and `ViewMatchesAfterUndisturbedWrite`, so that F1 and F2 each fail one config of their own.
- One written field per task. Status and priority share `start_write`, `write_succeeded` and `write_failed`; the replay confirms that for one priority change.
- Nobody else edits the tasks, and ClickUp stores exactly the value it is sent or rejects it.
- The set of loaded tasks is fixed, and the session is online.
- Opening a picker and confirming it are one step: the value and the pre-keypress task are both taken at confirmation.
- The refresh reads each task once, at any moment between its start and its result.

## Not covered

- A task that leaves the list while a write is in flight, offline and 401 handling, and the status lookup for the picker. Unit tests in `src/app.rs` cover single steps of these.
- Changes by other people between a refresh and a write, and ClickUp coercing a status.
- Quitting with a write in flight (`shutdown`, `src/main.rs:382`), and anything after the process exits.
- Whether `src/main.rs` calls the `App` methods as the table says: read, not executed.
- The JSON a PUT carries and how retries are timed.
- Panics, rendering, the snooze and pin overlay, and config writes.

## Files

- `model/WriteBack.tla`: the model. `model/<Rule>.cfg`: one config per rule, all with the same bounds.
- `findings.tsv`: recorded findings, one per line: id, config, states in TLC's shortest trace.
- `conformance/`: a standalone crate that compiles `src/api.rs`, `app.rs`, `config.rs`, `models.rs`, `theme.rs` and `view.rs` unchanged through `#[path]`.
- `run.sh`: the one command.

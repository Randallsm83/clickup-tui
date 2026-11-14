----------------------------- MODULE WriteBack -----------------------------
(***************************************************************************)
(* How clickup-tui changes a task's status or priority in ClickUp.         *)
(*                                                                         *)
(* A change is shown at once and sent as one PUT.  A refresh replaces the  *)
(* whole task list.  One undo slot can send the previous value back.       *)
(* Keys and network results are handled one at a time by the event loop    *)
(* in src/main.rs, so each action below is one handled event, or one step  *)
(* of ClickUp or of a network task.                                        *)
(*                                                                         *)
(* The model tracks one written field per task.  Status and priority take  *)
(* the same path through the code.  SKILL.md maps every name to the code.  *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Tasks,       \* task ids
    Values,      \* values the field can hold
    MaxFetches,  \* refreshes the user starts in one run
    MaxWrites,   \* writes (changes and undos) the user starts in one run
    LostAcks,    \* TRUE: ClickUp may apply a PUT that the app is told failed
    None,        \* an empty Option
    Unread       \* a task the refresh has not received yet

VARIABLES
    server,      \* the field as ClickUp stores it
    local,       \* the field as the task list shows it: App::tasks
    pending,     \* App::pending_write
    undo,        \* App::undo
    gen,         \* RunCtx::generation
    fetches,     \* refresh tasks whose result is not handled yet
    updates,     \* PUTs whose result is not handled yet
    writes,      \* writes started so far, for the bound only
    \* The next three exist only to state the rules.  The code has no such fields.
    acked,       \* the user's last acknowledged change: its task and the value shown before it
    refreshed,   \* the newest refresh was applied and the user changed nothing since it began
    overlapped   \* a refresh and a write have been in flight at the same time

vars == <<server, local, pending, undo, gen, fetches, updates, writes,
          acked, refreshed, overlapped>>

Kinds == {"User", "Undo"}
UndoEntries == [task : Tasks, value : Values]

TypeOK ==
    /\ server \in [Tasks -> Values]
    /\ local \in [Tasks -> Values]
    /\ pending \in [value : Values, previous : Values, kind : Kinds] \cup {None}
    /\ undo \in UndoEntries \cup {None}
    /\ gen \in 0..MaxFetches
    /\ fetches \subseteq [gen : 1..MaxFetches,
                          snap : [Tasks -> Values \cup {Unread}],
                          clean : BOOLEAN]
    /\ updates \subseteq [task : Tasks, value : Values, applied : BOOLEAN,
                          kind : Kinds, shown : Values]
    /\ writes \in 0..MaxWrites
    /\ acked \in UndoEntries \cup {None}
    /\ refreshed \in BOOLEAN
    /\ overlapped \in BOOLEAN

Init ==
    /\ server \in [Tasks -> Values]
    /\ local = server
    /\ pending = None
    /\ undo = None
    /\ gen = 0
    /\ fetches = {}
    /\ updates = {}
    /\ writes = 0
    /\ acked = None
    /\ refreshed = TRUE
    /\ overlapped = FALSE

----------------------------------------------------------------------------
(* The user                                                                *)

\* App::start_write, then RunCtx::dispatch sends the PUT.
StartWrite(t, v, kind) ==
    /\ pending = None                          \* App::can_write refuses otherwise
    /\ writes < MaxWrites
    /\ pending' = [value |-> v, previous |-> local[t], kind |-> kind]
    /\ local' = [local EXCEPT ![t] = v]
    /\ updates' = updates \cup {[task |-> t, value |-> v, applied |-> FALSE,
                                 kind |-> kind, shown |-> local[t]]}
    /\ writes' = writes + 1
    /\ fetches' = {[f EXCEPT !.clean = FALSE] : f \in fetches}
    /\ refreshed' = FALSE
    /\ overlapped' = (overlapped \/ fetches # {})
    /\ UNCHANGED <<server, gen, acked>>

\* Enter in the status picker or a digit in the priority picker:
\* App::confirm_picker, App::picker_digit.
UserChange(t, v) ==
    /\ StartWrite(t, v, "User")
    /\ UNCHANGED undo

\* The u key: App::request_undo.
UserUndo ==
    /\ undo # None
    /\ StartWrite(undo.task, undo.value, "Undo")
    /\ undo' = None

\* The r key, and the refresh at startup: RunCtx::start_fetch.  The older
\* refresh is aborted only as a best effort, so it stays in fetches.
UserRefresh ==
    /\ gen < MaxFetches
    /\ gen' = gen + 1
    /\ fetches' = fetches \cup {[gen |-> gen + 1,
                                 snap |-> [t \in Tasks |-> Unread],
                                 clean |-> pending = None]}
    /\ refreshed' = FALSE
    /\ overlapped' = (overlapped \/ pending # None)
    /\ UNCHANGED <<server, local, pending, undo, updates, writes, acked>>

----------------------------------------------------------------------------
(* A refresh task: events::spawn_fetch running ClickUpClient::fetch_all    *)

\* The page that holds task t arrives.
FetchRead(f, t) ==
    /\ f.snap[t] = Unread
    /\ fetches' = (fetches \ {f}) \cup {[f EXCEPT !.snap[t] = server[t]]}
    /\ UNCHANGED <<server, local, pending, undo, gen, updates, writes,
                   acked, refreshed, overlapped>>

\* FetchEvent::Done is handled: handle_fetch in src/main.rs.
FetchDone(f) ==
    /\ \A t \in Tasks : f.snap[t] # Unread
    /\ fetches' = fetches \ {f}
    /\ IF f.gen = gen                          \* RunCtx::is_current
          THEN /\ local' = f.snap              \* App::apply_fetch -> set_tasks
               /\ undo' = None                 \* App::apply_fetch
          ELSE UNCHANGED <<local, undo>>
    /\ refreshed' = (refreshed \/ (f.gen = gen /\ f.clean))
    /\ UNCHANGED <<server, pending, gen, updates, writes, acked, overlapped>>

\* The refresh was aborted or failed (FetchEvent::Failed): no task changes.
FetchLost(f) ==
    /\ fetches' = fetches \ {f}
    /\ UNCHANGED <<server, local, pending, undo, gen, updates, writes,
                   acked, refreshed, overlapped>>

----------------------------------------------------------------------------
(* A write task: events::spawn_update running ClickUpClient::update_task   *)

\* ClickUp stores the value.
ServerApply(u) ==
    /\ ~u.applied
    /\ server' = [server EXCEPT ![u.task] = u.value]
    /\ updates' = (updates \ {u}) \cup {[u EXCEPT !.applied = TRUE]}
    /\ UNCHANGED <<local, pending, undo, gen, fetches, writes,
                   acked, refreshed, overlapped>>

\* UpdateEvent::Done is handled: App::write_succeeded.
UpdateDone(u) ==
    /\ u.applied
    /\ updates' = updates \ {u}
    /\ pending' = None
    /\ local' = [local EXCEPT ![u.task] = u.value]     \* the PUT response is swapped in
    /\ undo' = IF pending # None /\ pending.kind = "User"
                  THEN [task |-> u.task, value |-> pending.previous]
                  ELSE undo
    /\ acked' = IF u.kind = "User"
                   THEN [task |-> u.task, value |-> u.shown]
                   ELSE acked
    /\ UNCHANGED <<server, gen, fetches, writes, refreshed, overlapped>>

\* UpdateEvent::Failed is handled: App::write_failed rolls the task back.
UpdateFailed(u) ==
    /\ ~u.applied \/ LostAcks
    /\ updates' = updates \ {u}
    /\ pending' = None
    /\ local' = IF pending # None
                   THEN [local EXCEPT ![u.task] = pending.previous]
                   ELSE local
    /\ UNCHANGED <<server, undo, gen, fetches, writes, acked, refreshed, overlapped>>

----------------------------------------------------------------------------

\* Named, so that a trace says which step ran.
RefreshReadsTask == \E f \in fetches, t \in Tasks : FetchRead(f, t)
RefreshResultHandled == \E f \in fetches : FetchDone(f)
RefreshLost == \E f \in fetches : FetchLost(f)
ClickUpStoresValue == \E u \in updates : ServerApply(u)
WriteAcknowledged == \E u \in updates : UpdateDone(u)
WriteReportedFailed == \E u \in updates : UpdateFailed(u)

Next ==
    \/ \E t \in Tasks, v \in Values : UserChange(t, v)
    \/ UserUndo
    \/ UserRefresh
    \/ RefreshReadsTask
    \/ RefreshResultHandled
    \/ RefreshLost
    \/ ClickUpStoresValue
    \/ WriteAcknowledged
    \/ WriteReportedFailed

Spec == Init /\ [][Next]_vars

\* Tasks are interchangeable, and so are values: TLC checks one of each look-alike state.
Symmetry == Permutations(Tasks) \cup Permutations(Values)

----------------------------------------------------------------------------
(* The rules                                                               *)

\* Nothing is on its way to or from ClickUp.
Settled == fetches = {} /\ updates = {}

\* At most one PUT is in flight, and it is the one the app is waiting for.
OneWriteInFlight ==
    /\ Cardinality(updates) <= 1
    /\ (pending = None) <=> (updates = {})
    /\ \A u \in updates : pending # None /\ pending.value = u.value

\* An armed undo sends the last acknowledged change's old value to that task.
UndoRestoresLastChange == undo # None => undo = acked

\* Once nothing is in flight, the list shows what ClickUp stores.
ViewMatchesClickUp == Settled => local = server

\* The same, only for a refresh that began with nothing saving and that no
\* change followed.
ViewMatchesAfterCleanRefresh == (Settled /\ refreshed) => local = server

\* The same, only for runs where no refresh was in flight during a write.
ViewMatchesAfterUndisturbedWrite == (Settled /\ ~overlapped) => local = server

=============================================================================

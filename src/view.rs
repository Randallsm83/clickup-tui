//! The single shared view computation.
//!
//! Every group's rows are built in one pass, so a tab count is literally the
//! length of that tab's row vector. There is no second filter pipeline that can
//! drift out of agreement with the list — the count/list disagreement was a
//! real bug, and this makes it unrepresentable.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::models::{LocalState, Task, TaskGroup, GROUP_COUNT};

/// One rendered line of a task list.
///
/// Holds an index rather than a cloned `Task`: rebuilding used to clone every
/// task six times per frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Index into `App::tasks`.
    pub task_index: usize,
    /// Nesting depth among *visible* ancestors only.
    pub depth: usize,
    /// Bit `d` set means the ancestor at depth `d` still has a later sibling,
    /// so its vertical guide must be drawn through this row.
    pub trunk: u32,
    /// Last among its siblings, so its guide is a corner rather than a tee.
    pub last_child: bool,
    /// An ancestor pulled in for context, not itself assigned to the user.
    pub is_context: bool,
    pub pinned: bool,
    pub snoozed_until: Option<DateTime<Utc>>,
}

/// Deepest level that still gets a distinct guide bit. Beyond this the guides
/// repeat rather than shifting out of a `u32`; the indent itself is unaffected.
const MAX_GUIDE_DEPTH: usize = 30;

/// Fill in each row's tree-guide shape from the DFS-ordered row list.
///
/// One backwards pass: a row is the last child when no later row shares its
/// depth within the same parent, and an ancestor needs a continuation guide
/// when it does.
fn annotate_tree(rows: &mut [Row]) {
    // Bit `d` set means "a later row at depth `d` is a sibling of whatever we
    // are looking at now".
    let mut open: u32 = 0;
    for row in rows.iter_mut().rev() {
        let depth = row.depth.min(MAX_GUIDE_DEPTH);
        // Rows below this one that are deeper are its own descendants, not a
        // later sibling of anything at or above this level.
        open &= bits_below(depth + 1);
        row.last_child = open & (1 << depth) == 0;
        row.trunk = open & bits_below(depth);
        open |= 1 << depth;
    }
}

/// Mask of the `n` lowest bits.
fn bits_below(n: usize) -> u32 {
    if n >= 32 {
        u32::MAX
    } else {
        (1u32 << n) - 1
    }
}

/// Sort key for one task, applied at every level of its ancestry path.
///
/// Field order *is* comparator order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SortKey {
    /// 0 = pinned. An explicit human override beats every heuristic.
    pub pin: u8,
    /// Epoch ms; `i64::MAX` when unset so undated tasks sort last.
    /// A deadline is an external fact, whereas priority is a label someone set
    /// once — so it outranks priority.
    pub due: i64,
    /// 1..=4 (1 = Urgent); `u8::MAX` when unset so unset never outranks Urgent.
    pub priority: u8,
    /// Lowercased: humans scan alphabetically, not by task id.
    pub name: String,
    /// Final disambiguator, keeping the order total and stable.
    pub id: String,
}

impl SortKey {
    fn for_task(task: &Task, pinned: bool) -> Self {
        Self {
            pin: if pinned { 0 } else { 1 },
            due: task.due_date.unwrap_or(i64::MAX),
            priority: task.priority.unwrap_or(u8::MAX),
            name: task.name.to_lowercase(),
            id: task.id.clone(),
        }
    }
}

/// Rows for every group, plus the flat search result list.
#[derive(Debug, Default)]
pub struct ViewCache {
    key: Option<ViewKey>,
    groups: Vec<Vec<Row>>,
    search: Vec<Row>,
    next_snooze_expiry: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewKey {
    query: String,
    tasks_revision: u64,
    overlay_revision: u64,
}

impl ViewKey {
    fn matches(&self, query: &str, tasks_revision: u64, overlay_revision: u64) -> bool {
        self.query == query
            && self.tasks_revision == tasks_revision
            && self.overlay_revision == overlay_revision
    }
}

impl ViewCache {
    /// Rebuild only when the inputs actually changed. A revision counter is
    /// O(1) to compare, unlike hashing hundreds of tasks every frame.
    pub fn ensure(
        &mut self,
        tasks: &[Task],
        local_state: &LocalState,
        user_id: Option<u64>,
        query: &str,
        tasks_revision: u64,
        overlay_revision: u64,
    ) {
        self.ensure_at(
            tasks,
            local_state,
            user_id,
            query,
            tasks_revision,
            overlay_revision,
            Utc::now(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_at(
        &mut self,
        tasks: &[Task],
        local_state: &LocalState,
        user_id: Option<u64>,
        query: &str,
        tasks_revision: u64,
        overlay_revision: u64,
        now: DateTime<Utc>,
    ) {
        let inputs_match = self
            .key
            .as_ref()
            .is_some_and(|key| key.matches(query, tasks_revision, overlay_revision));
        let before_next_expiry = self.next_snooze_expiry.is_none_or(|expiry| now < expiry);
        if inputs_match && before_next_expiry {
            return;
        }
        self.groups = build_all_groups_at(tasks, local_state, user_id, query, now);
        self.search = build_search_rows(tasks, local_state, query, now);
        self.next_snooze_expiry = local_state
            .overlays
            .values()
            .filter_map(|overlay| overlay.snoozed_until)
            .filter(|expiry| *expiry > now)
            .min();
        self.key = Some(ViewKey {
            query: query.to_string(),
            tasks_revision,
            overlay_revision,
        });
    }

    pub fn time_invalidated(&self, now: DateTime<Utc>) -> bool {
        self.next_snooze_expiry.is_some_and(|expiry| now >= expiry)
    }

    pub fn rows(&self, group: TaskGroup) -> &[Row] {
        self.groups
            .get(group.index())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn counts(&self) -> [usize; GROUP_COUNT] {
        let mut out = [0usize; GROUP_COUNT];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.groups.get(i).map(Vec::len).unwrap_or(0);
        }
        out
    }

    pub fn search_rows(&self) -> &[Row] {
        &self.search
    }
}

/// Build every group's rows in one pass.
///
/// Counts *include* injected ancestor-context rows, because a tab count must
/// equal what the user can actually see in that tab.
#[cfg(test)]
pub fn build_all_groups(
    tasks: &[Task],
    local_state: &LocalState,
    user_id: Option<u64>,
    query: &str,
) -> Vec<Vec<Row>> {
    build_all_groups_at(tasks, local_state, user_id, query, Utc::now())
}

fn build_all_groups_at(
    tasks: &[Task],
    local_state: &LocalState,
    user_id: Option<u64>,
    query: &str,
    now: DateTime<Utc>,
) -> Vec<Vec<Row>> {
    let index_by_id: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();

    let mut groups: Vec<Vec<Row>> = vec![Vec::new(); GROUP_COUNT];

    for group in TaskGroup::all() {
        let rows = build_group(
            *group,
            tasks,
            &index_by_id,
            local_state,
            user_id,
            query,
            now,
        );
        groups[group.index()] = rows;
    }
    groups
}

fn active_snooze(
    task_id: &str,
    local_state: &LocalState,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    local_state
        .overlays
        .get(task_id)
        .and_then(|overlay| overlay.snoozed_until)
        .filter(|until| *until > now)
}

fn effective_group(task: &Task, local_state: &LocalState, now: DateTime<Utc>) -> TaskGroup {
    if active_snooze(&task.id, local_state, now).is_some() {
        TaskGroup::Snoozed
    } else {
        task.group()
    }
}

fn matches_query(task: &Task, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let q = query.to_lowercase();
    task.name.to_lowercase().contains(&q)
        || task.list_name.to_lowercase().contains(&q)
        || task.status.to_lowercase().contains(&q)
        || task
            .description
            .as_ref()
            .is_some_and(|d| d.to_lowercase().contains(&q))
}

#[allow(clippy::too_many_arguments)]
fn build_group(
    group: TaskGroup,
    tasks: &[Task],
    index_by_id: &HashMap<&str, usize>,
    local_state: &LocalState,
    user_id: Option<u64>,
    query: &str,
    now: DateTime<Utc>,
) -> Vec<Row> {
    let is_mine = |t: &Task| user_id.map(|uid| t.is_assigned_to(uid)).unwrap_or(true);

    // 1. Direct hits: assigned to me, in this group, matching the query.
    let mut included: Vec<usize> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();

    for (i, task) in tasks.iter().enumerate() {
        if effective_group(task, local_state, now) != group
            || !is_mine(task)
            || !matches_query(task, query)
        {
            continue;
        }

        // 2. Pull in the ancestor chain for context, outermost first.
        let mut chain: Vec<usize> = Vec::new();
        let mut walked: HashSet<usize> = HashSet::new();
        let mut parent = task.parent_id.as_deref();
        while let Some(pid) = parent {
            let Some(&pidx) = index_by_id.get(pid) else {
                break;
            };
            // Cyclic parent data must not loop forever.
            if !walked.insert(pidx) {
                break;
            }
            chain.push(pidx);
            if !is_mine(&tasks[pidx]) {
                break;
            }
            parent = tasks[pidx].parent_id.as_deref();
        }
        for pidx in chain.into_iter().rev() {
            if seen.insert(pidx) {
                included.push(pidx);
            }
        }
        if seen.insert(i) {
            included.push(i);
        }
    }

    // 3. Depth counts only visible ancestors.
    let depth_of = |idx: usize| -> usize {
        let mut depth = 0usize;
        let mut walked: HashSet<usize> = HashSet::new();
        let mut parent = tasks[idx].parent_id.as_deref();
        while let Some(pid) = parent {
            let Some(&pidx) = index_by_id.get(pid) else {
                break;
            };
            if !seen.contains(&pidx) || !walked.insert(pidx) {
                break;
            }
            depth += 1;
            parent = tasks[pidx].parent_id.as_deref();
        }
        depth
    };

    // 4. Sort by the root-to-self ancestry path. `Vec<SortKey>` compares
    //    lexicographically with shorter-is-less, which places a parent
    //    immediately before its children and after any earlier sibling
    //    subtree — exactly correct tree ordering. A pinned root therefore
    //    lifts its whole family, and a pinned child sorts first among its
    //    siblings without tearing the family apart.
    let path_of = |idx: usize| -> Vec<SortKey> {
        let mut path: Vec<SortKey> = Vec::new();
        let mut walked: HashSet<usize> = HashSet::new();
        let mut cursor = Some(idx);
        while let Some(c) = cursor {
            if !walked.insert(c) {
                break;
            }
            let task = &tasks[c];
            path.push(SortKey::for_task(task, local_state.is_pinned(&task.id)));
            cursor = task
                .parent_id
                .as_deref()
                .and_then(|pid| index_by_id.get(pid).copied())
                .filter(|pidx| seen.contains(pidx));
        }
        path.reverse();
        path
    };

    let mut decorated: Vec<(Vec<SortKey>, usize)> =
        included.into_iter().map(|i| (path_of(i), i)).collect();
    decorated.sort_by(|a, b| a.0.cmp(&b.0));

    let mut rows: Vec<Row> = decorated
        .into_iter()
        .map(|(_, idx)| {
            let task = &tasks[idx];
            let overlay = local_state.get_overlay(&task.id);
            Row {
                task_index: idx,
                depth: depth_of(idx),
                trunk: 0,
                last_child: true,
                is_context: !is_mine(task),
                pinned: overlay.pinned,
                snoozed_until: active_snooze(&task.id, local_state, now),
            }
        })
        .collect();
    // The sort above put the rows in DFS order, which is what makes the tree
    // shape derivable from the flat list.
    annotate_tree(&mut rows);
    rows
}

/// Flat, fuzzy-ranked search across every task regardless of group.
fn build_search_rows(
    tasks: &[Task],
    local_state: &LocalState,
    query: &str,
    now: DateTime<Utc>,
) -> Vec<Row> {
    if query.is_empty() {
        return Vec::new();
    }
    let query_chars: Vec<char> = query.to_lowercase().chars().collect();

    let mut scored: Vec<(i32, usize)> = tasks
        .iter()
        .enumerate()
        .filter_map(|(i, task)| {
            let score = fuzzy_score(&task.name, &query_chars)
                .or_else(|| fuzzy_score(&task.list_name, &query_chars))
                .or_else(|| fuzzy_score(&task.status, &query_chars))
                .or_else(|| {
                    task.description
                        .as_ref()
                        .and_then(|d| fuzzy_score(d, &query_chars))
                })
                .or_else(|| {
                    task.tags
                        .iter()
                        .find_map(|tag| fuzzy_score(tag, &query_chars))
                })?;
            Some((score, i))
        })
        .collect();

    // Higher score first; task id breaks ties so the order is stable.
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| tasks[a.1].id.cmp(&tasks[b.1].id))
    });

    scored
        .into_iter()
        .map(|(_, idx)| {
            let overlay = local_state.get_overlay(&tasks[idx].id);
            Row {
                task_index: idx,
                depth: 0,
                trunk: 0,
                last_child: true,
                is_context: false,
                pinned: overlay.pinned,
                snoozed_until: active_snooze(&tasks[idx].id, local_state, now),
            }
        })
        .collect()
}

/// Subsequence match with bonuses for consecutive runs and word boundaries.
fn fuzzy_score(text: &str, query_chars: &[char]) -> Option<i32> {
    if query_chars.is_empty() {
        return Some(0);
    }

    let text_lower = text.to_lowercase();
    let text_chars: Vec<char> = text_lower.chars().collect();

    let mut query_idx = 0;
    let mut score = 0i32;
    let mut last_match_idx: Option<usize> = None;
    let mut consecutive_bonus = 0;

    for (text_idx, &tc) in text_chars.iter().enumerate() {
        if query_idx < query_chars.len() && tc == query_chars[query_idx] {
            if let Some(last) = last_match_idx {
                if text_idx == last + 1 {
                    consecutive_bonus += 5;
                }
            }
            if text_idx == 0 || !text_chars[text_idx - 1].is_alphanumeric() {
                score += 10;
            }
            score += 1;
            last_match_idx = Some(text_idx);
            query_idx += 1;
        }
    }

    (query_idx == query_chars.len()).then_some(score + consecutive_bonus)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GroupSource;

    fn task(id: &str, name: &str, parent: Option<&str>) -> Task {
        Task {
            id: id.to_string(),
            name: name.to_string(),
            status: "in progress".to_string(),
            list_name: "L".to_string(),
            list_id: "1".to_string(),
            status_color: String::new(),
            status_kind: "custom".to_string(),
            due_date: None,
            date_updated: None,
            priority: None,
            url: String::new(),
            tags: Vec::new(),
            description: None,
            custom_item_id: None,
            custom_id: None,
            parent_id: parent.map(str::to_string),
            top_level_parent: None,
            assignee_ids: vec![1],
            assignee_names: Vec::new(),
            resolved: Some((TaskGroup::MyAction, GroupSource::StatusType)),
        }
    }

    fn ids(rows: &[Row], tasks: &[Task]) -> Vec<String> {
        rows.iter()
            .map(|r| tasks[r.task_index].id.clone())
            .collect()
    }

    #[test]
    fn counts_agree_with_rows_for_every_group() {
        let tasks = vec![task("a", "Alpha", None), task("b", "Beta", None)];
        let state = LocalState::default();
        let groups = build_all_groups(&tasks, &state, Some(1), "");

        let mut cache = ViewCache::default();
        cache.ensure(&tasks, &state, Some(1), "", 1, 1);

        let counts = cache.counts();
        let total: usize = counts.iter().sum();
        let rendered: usize = groups.iter().map(Vec::len).sum();
        assert_eq!(total, rendered, "counts must equal rows produced");
        for group in TaskGroup::all() {
            assert_eq!(
                counts[group.index()],
                cache.rows(*group).len(),
                "count for {:?} must equal its row vector length",
                group
            );
        }
    }

    #[test]
    fn a_child_sorts_immediately_after_its_parent() {
        // Two families; the child must stay with its parent, not float away.
        let tasks = vec![
            task("p1", "Alpha parent", None),
            task("p2", "Beta parent", None),
            task("c1", "Zulu child", Some("p1")),
        ];
        let state = LocalState::default();
        let rows = build_all_groups(&tasks, &state, Some(1), "");
        let my_action = &rows[TaskGroup::MyAction.index()];
        assert_eq!(ids(my_action, &tasks), vec!["p1", "c1", "p2"]);
        assert_eq!(my_action[1].depth, 1, "the child renders indented");
    }

    #[test]
    fn a_pinned_task_precedes_an_unpinned_one() {
        let tasks = vec![task("a", "Alpha", None), task("z", "Zulu", None)];
        let mut state = LocalState::default();
        state.toggle_pin("z");
        let rows = build_all_groups(&tasks, &state, Some(1), "");
        assert_eq!(
            ids(&rows[TaskGroup::MyAction.index()], &tasks),
            vec!["z", "a"]
        );
    }

    #[test]
    fn earlier_due_date_wins_then_priority() {
        let mut a = task("a", "Alpha", None);
        let mut b = task("b", "Beta", None);
        a.due_date = Some(2_000);
        b.due_date = Some(1_000);
        let rows = build_all_groups(&[a, b], &LocalState::default(), Some(1), "");
        let tasks = [task("a", "Alpha", None), task("b", "Beta", None)];
        assert_eq!(
            rows[TaskGroup::MyAction.index()]
                .iter()
                .map(|r| tasks[r.task_index].id.clone())
                .collect::<Vec<_>>(),
            vec!["b", "a"],
            "an earlier deadline outranks alphabetical order"
        );

        // With no due dates, Urgent beats Normal.
        let mut a = task("a", "Alpha", None);
        let mut b = task("b", "Beta", None);
        a.priority = Some(3);
        b.priority = Some(1);
        let rows = build_all_groups(&[a, b], &LocalState::default(), Some(1), "");
        assert_eq!(
            rows[TaskGroup::MyAction.index()]
                .iter()
                .map(|r| tasks[r.task_index].id.clone())
                .collect::<Vec<_>>(),
            vec!["b", "a"]
        );
    }

    #[test]
    fn cyclic_parent_data_terminates() {
        let mut a = task("a", "Alpha", Some("b"));
        let b = task("b", "Beta", Some("a"));
        a.parent_id = Some("b".to_string());
        // Must not hang or overflow.
        let rows = build_all_groups(&[a, b], &LocalState::default(), Some(1), "");
        assert_eq!(rows[TaskGroup::MyAction.index()].len(), 2);
    }

    #[test]
    fn unassigned_ancestors_are_pulled_in_as_context() {
        let mut parent = task("p", "Parent", None);
        parent.assignee_ids = vec![99]; // someone else's
        let child = task("c", "Child", Some("p"));
        let tasks = vec![parent, child];
        let rows = build_all_groups(&tasks, &LocalState::default(), Some(1), "");
        let my_action = &rows[TaskGroup::MyAction.index()];
        assert_eq!(my_action.len(), 2);
        assert!(my_action[0].is_context, "the parent is context, not mine");
        assert!(!my_action[1].is_context);
    }

    #[test]
    fn rows_only_keep_active_future_snoozes() {
        let tasks = vec![task("past", "Past", None), task("future", "Future", None)];
        let mut state = LocalState::default();
        state.snooze("past", Utc::now() - chrono::Duration::hours(1));
        state.snooze("future", Utc::now() + chrono::Duration::hours(1));

        let groups = build_all_groups(&tasks, &state, Some(1), "");
        let past = &groups[TaskGroup::MyAction.index()][0];
        let future = &groups[TaskGroup::Snoozed.index()][0];

        assert_eq!(tasks[past.task_index].id, "past");
        assert_eq!(past.snoozed_until, None);
        assert!(future.snoozed_until.is_some());
    }

    #[test]
    fn cached_view_rebuilds_when_a_snooze_expires() {
        let tasks = vec![task("s", "Snoozed", None)];
        let now = Utc::now();
        let expires = now + chrono::Duration::minutes(5);
        let mut state = LocalState::default();
        state.snooze("s", expires);
        let mut cache = ViewCache::default();

        cache.ensure_at(&tasks, &state, Some(1), "", 1, 1, now);
        assert_eq!(cache.rows(TaskGroup::Snoozed).len(), 1);
        assert!(!cache.time_invalidated(now));
        assert!(cache.time_invalidated(expires + chrono::Duration::milliseconds(1)));

        cache.ensure_at(
            &tasks,
            &state,
            Some(1),
            "",
            1,
            1,
            expires + chrono::Duration::milliseconds(1),
        );
        assert!(cache.rows(TaskGroup::Snoozed).is_empty());
        assert_eq!(cache.rows(TaskGroup::MyAction)[0].snoozed_until, None);
    }
    #[test]
    fn view_key_matches_borrowed_query_and_revisions() {
        let key = ViewKey {
            query: "needle".to_string(),
            tasks_revision: 3,
            overlay_revision: 5,
        };
        assert!(key.matches("needle", 3, 5));
        assert!(!key.matches("other", 3, 5));
        assert!(!key.matches("needle", 4, 5));
        assert!(!key.matches("needle", 3, 6));
    }

    /// The guide shape is what makes a child readable as a child. A tee means
    /// "more siblings follow", a corner means "this subtree ends here", and a
    /// trunk bit keeps an outer branch's line running past an inner subtree.
    #[test]
    fn tree_guides_distinguish_last_child_from_a_continuing_branch() {
        let tasks = vec![
            task("p1", "Alpha", None),
            task("c1", "Alpha child one", Some("p1")),
            task("c2", "Alpha child two", Some("p1")),
            task("p2", "Beta", None),
        ];
        let state = LocalState::default();
        let rows = &build_all_groups(&tasks, &state, Some(1), "")[TaskGroup::MyAction.index()];

        assert_eq!(ids(rows, &tasks), vec!["p1", "c1", "c2", "p2"]);
        // p1 has p2 after it, so p1 is not last; p2 is.
        assert!(!rows[0].last_child);
        assert!(rows[3].last_child);
        // c1 has a sibling after it, c2 does not.
        assert!(!rows[1].last_child);
        assert!(rows[2].last_child);
        // Both children sit under a root that still has a later sibling, so
        // depth 0 needs a continuation line drawn through them.
        assert_eq!(rows[1].trunk, 0b1);
        assert_eq!(rows[2].trunk, 0b1);
        // A root has no ancestor to draw a trunk for.
        assert_eq!(rows[0].trunk, 0);
    }

    /// A subtree under the *last* root must not leave a dangling vertical line
    /// running down the left of the pane.
    #[test]
    fn a_final_subtree_draws_no_trunk() {
        let tasks = vec![
            task("p1", "Alpha", None),
            task("p2", "Beta", None),
            task("c1", "Beta child", Some("p2")),
        ];
        let state = LocalState::default();
        let rows = &build_all_groups(&tasks, &state, Some(1), "")[TaskGroup::MyAction.index()];

        assert_eq!(ids(rows, &tasks), vec!["p1", "p2", "c1"]);
        assert_eq!(rows[2].depth, 1);
        assert_eq!(rows[2].trunk, 0, "nothing follows p2, so no line continues");
        assert!(rows[2].last_child);
    }
}

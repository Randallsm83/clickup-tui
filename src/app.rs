//! TUI application state and logic

use crate::api::ListStatus;
use crate::config::Config;
use crate::models::{
    priority_label, GroupSource, LocalState, Task, TaskGroup, WorkspaceMeta, WriteValue,
    GROUP_COUNT,
};
use crate::view::{Row, ViewCache};
use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use ratatui::widgets::ListState;
use std::collections::HashMap;
use std::fs;

fn half_page(viewport_height: u16) -> u16 {
    (viewport_height / 2).max(1)
}

/// Refusal shown when a write binding is pressed with no live connection.
const OFFLINE_REFUSAL: &str = "Not available offline - ClickUp is unreachable or the token was rejected. Quit (q) and run: clickup-tui --setup";
/// Exactly one write may be in flight, which makes same-task races impossible.
const BUSY_REFUSAL: &str = "A change is still saving - wait for it to finish";
/// A cache written before `list_id` existed cannot resolve its legal statuses.
const UNKNOWN_LIST_REFUSAL: &str = "Status list unknown for this cached task - press r to refresh";
const NO_TARGET: &str = "No task selected - nothing to change";
const GONE_TARGET: &str = "That task is no longer loaded - press r to refresh";

/// The priority rows, in the fixed order the picker always shows, with the
/// digit that applies each directly.
const PRIORITY_ROWS: [(char, Option<u8>); 5] = [
    ('1', Some(1)),
    ('2', Some(2)),
    ('3', Some(3)),
    ('4', Some(4)),
    ('0', None),
];

fn priority_row_label(digit: char, value: Option<u8>) -> String {
    format!("{digit} {}", priority_label(value).unwrap_or("Clear"))
}

/// The priority a picker digit applies, or `None` for a key that means nothing.
fn priority_for_digit(digit: char) -> Option<Option<u8>> {
    PRIORITY_ROWS
        .iter()
        .find(|(key, _)| *key == digit)
        .map(|(_, value)| *value)
}

/// Fill a status picker from a list's legal statuses, selecting the current one.
fn apply_status_rows(picker: &mut Picker, statuses: &[ListStatus], current: &str) {
    if statuses.is_empty() {
        picker.state = PickerState::Error("This list reports no statuses".to_string());
        return;
    }
    picker.rows = statuses
        .iter()
        .map(|status| PickerRow {
            label: status.status.clone(),
            color: status.color.clone(),
            value: PickerValue::Status(status.status.clone()),
            is_current: status.status.eq_ignore_ascii_case(current),
        })
        .collect();
    picker.selected = picker.rows.iter().position(|r| r.is_current).unwrap_or(0);
    picker.state = PickerState::Ready;
}

/// Input mode for the application
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    #[default]
    Normal,
    Search,
    Snooze,
    Help,
    /// A modal list popup. `App::picker` carries the content.
    Picker,
    /// Read-only overlay listing every observed status and its mapping.
    StatusMap,
}

/// Which pane has focus
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedPane {
    #[default]
    TaskList,
    Preview,
}

/// Which flavour of picker is open. One mode, one key arm, one render function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Group,
    Status,
    Priority,
}

/// The value a picker row commits when confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerValue {
    /// `None` clears the mapping and falls back to the API default.
    Group(Option<TaskGroup>),
    Status(String),
    Priority(Option<u8>),
}

/// Whether the picker's rows are ready, still loading, or failed to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerState {
    Loading,
    Ready,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct PickerRow {
    pub label: String,
    /// Hex colour from the API, or empty for rows the API does not colour.
    pub color: String,
    pub value: PickerValue,
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupPickerContext {
    pub status: String,
    pub status_kind: String,
}

/// A modal list popup. Carries its own `ListState` so it scrolls independently
/// of the task list.
#[derive(Debug, Clone)]
pub struct Picker {
    pub kind: PickerKind,
    pub title: String,
    pub task_id: String,
    pub list_id: String,
    pub group_context: Option<GroupPickerContext>,
    pub rows: Vec<PickerRow>,
    pub selected: usize,
    pub state: PickerState,
    pub list_state: ListState,
}

impl Picker {
    pub fn new(kind: PickerKind, title: String, task: &Task) -> Self {
        Self {
            kind,
            title,
            task_id: task.id.clone(),
            list_id: task.list_id.clone(),
            group_context: None,
            rows: Vec::new(),
            selected: 0,
            state: PickerState::Loading,
            list_state: ListState::default(),
        }
    }

    pub fn select_next(&mut self) {
        if !self.rows.is_empty() && self.selected + 1 < self.rows.len() {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn selected_value(&self) -> Option<&PickerValue> {
        self.rows.get(self.selected).map(|r| &r.value)
    }
}

/// Work the event loop must perform for the app. `App` owns neither the HTTP
/// client nor the channel, so it asks for transport by returning one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    /// Load the legal statuses for a list, for the open status picker.
    FetchStatuses { list_id: String },
    /// Send one field update for one task.
    Write { task_id: String, value: WriteValue },
}

/// Whether a write came from a user action or from consuming the undo slot.
/// An undo must never arm a redo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    User,
    Undo,
}

/// A write that has been applied locally and sent to ClickUp but not yet
/// acknowledged. `previous` is the exact pre-keypress task, for rollback.
///
/// It carries no task id: exactly one write is ever in flight, so the
/// acknowledgement's own id is authoritative.
#[derive(Debug, Clone)]
pub struct PendingWrite {
    pub value: WriteValue,
    pub previous: Box<Task>,
    pub kind: WriteKind,
}

/// The single undo slot. Cleared on exit, on a completed refresh, and once consumed.
#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub task_id: String,
    /// The write that restores the previous state. Its `describe()` is what the
    /// status line reports, so there is no second copy of the wording to drift.
    pub value: WriteValue,
}

/// One row of the `M` overlay: a status, how often it appears, and how it resolves.
#[derive(Debug, Clone)]
pub struct StatusMapRow {
    pub status: String,
    pub count: usize,
    /// API status type, or empty when the workspace metadata has not loaded.
    pub kind: String,
    pub group: TaskGroup,
    pub source: GroupSource,
}

/// Application state
pub struct App {
    /// All tasks from ClickUp
    pub tasks: Vec<Task>,
    /// Local state (pins, snoozes)
    pub local_state: LocalState,
    /// Workspace-derived task types and statuses
    pub workspace_meta: WorkspaceMeta,
    /// Status name (lowercased) -> group. Cloned from `Config` at construction
    /// and mutated in place by the `m` remap, so a failed disk write still
    /// takes effect for the session.
    pub status_groups: HashMap<String, TaskGroup>,
    /// Current tab/group
    pub current_group: TaskGroup,
    /// Selected task index within current group
    pub selected_index: usize,
    /// Search/filter query
    pub search_query: String,
    /// Current input mode
    pub input_mode: InputMode,
    /// Snooze input buffer
    pub snooze_input: String,
    /// Task captured when snooze mode opens; selection changes cannot retarget it.
    pub snooze_target_id: Option<String>,
    /// Transient status message. Cleared on the next keypress.
    pub status_message: Option<String>,
    /// Whether app should quit
    pub should_quit: bool,
    /// Whether data is loading
    pub is_loading: bool,
    /// Selected index in global search results
    pub search_selected_index: usize,
    /// Show help screen
    pub show_help: bool,
    /// Current user's ID (for checking task assignment)
    pub user_id: Option<u64>,
    /// Which pane is focused
    pub focused_pane: FocusedPane,
    /// Preview pane scroll offset
    pub preview_scroll: u16,
    /// Loading-spinner frame counter
    pub spinner_frame: usize,
    /// Help overlay scroll offset
    pub help_scroll: u16,
    /// Status-map overlay scroll offset
    pub status_map_scroll: u16,
    /// Running read-only because ClickUp is unreachable or the token was rejected.
    pub offline: bool,
    /// The offline state was caused by 401 specifically, so `r` should re-resolve the token.
    #[allow(dead_code)] // Phase 5 populates this.
    pub auth_failed: bool,
    /// Sticky banner. Unlike `status_message`, `clear_status()` must NOT clear this.
    #[allow(dead_code)] // Phase 5 populates this.
    pub error_banner: Option<String>,
    /// Open modal picker, if any
    pub picker: Option<Picker>,
    /// Legal statuses per list id. In-memory only; never written to disk.
    pub status_cache: HashMap<String, Vec<ListStatus>>,
    /// The single in-flight write, if any
    pub pending_write: Option<PendingWrite>,
    /// The single undo slot
    pub undo: Option<UndoEntry>,
    /// Bumped whenever `tasks` changes, for view-cache invalidation
    pub tasks_revision: u64,
    /// Bumped whenever pins/snoozes change, for view-cache invalidation
    pub overlay_revision: u64,
    /// Cached rows for every group plus the search list. Rebuilt only when
    /// `tasks_revision` / `overlay_revision` / the query change.
    pub view: ViewCache,
    /// Derived scroll state for the task list. `selected_index` stays the
    /// single authoritative selection; ratatui owns the offset.
    pub list_state: ListState,
    /// Derived scroll state for the search results.
    pub search_list_state: ListState,
    /// Measured inner height of the rendered task-list pane.
    pub task_list_viewport_height: u16,
    /// Measured inner height of the rendered preview pane.
    pub preview_viewport_height: u16,
    /// Measured inner height of the rendered help overlay.
    pub help_viewport_height: u16,
    /// Measured inner height of the rendered status-map overlay.
    pub status_map_viewport_height: u16,
}

impl App {
    /// Construct the app. Called once, after the startup preflight has decided
    /// whether we are online, so `user_id` is already corrected.
    pub fn new(config: &Config, offline: bool) -> Self {
        Self {
            tasks: Vec::new(),
            local_state: LocalState::default(),
            workspace_meta: WorkspaceMeta::default(),
            status_groups: config.status_groups.clone(),
            current_group: TaskGroup::MyAction,
            selected_index: 0,
            search_query: String::new(),
            input_mode: InputMode::Normal,
            snooze_input: String::new(),
            snooze_target_id: None,
            status_message: None,
            should_quit: false,
            is_loading: false,
            search_selected_index: 0,
            show_help: false,
            user_id: config.user_id.parse().ok(),
            focused_pane: FocusedPane::TaskList,
            preview_scroll: 0,
            spinner_frame: 0,
            help_scroll: 0,
            status_map_scroll: 0,
            offline,
            auth_failed: false,
            error_banner: None,
            picker: None,
            status_cache: HashMap::new(),
            pending_write: None,
            undo: None,
            tasks_revision: 0,
            overlay_revision: 0,
            view: ViewCache::default(),
            list_state: ListState::default(),
            search_list_state: ListState::default(),
            task_list_viewport_height: 0,
            preview_viewport_height: 0,
            help_viewport_height: 0,
            status_map_viewport_height: 0,
        }
    }

    /// Re-resolve every task's group. `Task::resolved` is `#[serde(skip)]`, so
    /// this must run after anything that introduces or replaces tasks or the
    /// task silently falls into Backlog.
    pub fn recompute_groups(&mut self) {
        for task in &mut self.tasks {
            task.resolve(&self.status_groups);
        }
        self.tasks_revision = self.tasks_revision.wrapping_add(1);
    }

    /// Single-task form, for write-back and rollback.
    pub fn recompute_group_for(&mut self, task_id: &str) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
            task.resolve(&self.status_groups);
        }
        self.tasks_revision = self.tasks_revision.wrapping_add(1);
    }

    /// Open the group remapper for the selected task's status (`m`).
    pub fn open_group_picker(&mut self) {
        self.ensure_view();
        let Some(task) = self.selected_task_ref() else {
            self.status_message = Some("No task selected - nothing to map".to_string());
            return;
        };
        let task = task.clone();
        let status = task.status.clone();
        let key = status.to_lowercase();
        let current = self.status_groups.get(&key).copied();

        // What the API default would be with the override removed.
        let empty = HashMap::new();
        let (api_default, _) = crate::models::resolve_group(&status, &task.status_kind, &empty);

        let mut rows: Vec<PickerRow> = TaskGroup::mappable()
            .iter()
            .map(|g| PickerRow {
                label: g.label().to_string(),
                color: String::new(),
                value: PickerValue::Group(Some(*g)),
                is_current: current == Some(*g),
            })
            .collect();
        rows.push(PickerRow {
            label: format!("Clear mapping (use API default: {})", api_default.label()),
            color: String::new(),
            value: PickerValue::Group(None),
            is_current: current.is_none(),
        });

        let selected = rows.iter().position(|r| r.is_current).unwrap_or(0);
        let mut picker = Picker::new(
            PickerKind::Group,
            format!("Map status \"{}\" to group", status),
            &task,
        );
        picker.group_context = Some(GroupPickerContext {
            status,
            status_kind: task.status_kind.clone(),
        });
        picker.rows = rows;
        picker.selected = selected;
        picker.state = PickerState::Ready;
        self.picker = Some(picker);
        self.input_mode = InputMode::Picker;
    }

    pub fn picker_select_next(&mut self) {
        if let Some(p) = self.picker.as_mut() {
            p.select_next();
        }
    }

    pub fn picker_select_prev(&mut self) {
        if let Some(p) = self.picker.as_mut() {
            p.select_prev();
        }
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
        self.input_mode = InputMode::Normal;
    }

    /// Commit the highlighted picker row.
    pub fn confirm_picker(&mut self) -> Option<AppCommand> {
        self.confirm_picker_with(crate::config::set_status_group)
    }

    fn confirm_picker_with<F>(&mut self, persist: F) -> Option<AppCommand>
    where
        F: FnOnce(&str, Option<TaskGroup>) -> Result<()>,
    {
        let Some(picker) = self.picker.as_ref() else {
            self.input_mode = InputMode::Normal;
            return None;
        };
        let Some(value) = picker.selected_value().cloned() else {
            self.close_picker();
            return None;
        };
        let target_id = picker.task_id.clone();
        let group_context = picker.group_context.clone();
        self.close_picker();

        match (value, group_context) {
            (PickerValue::Group(group), Some(context)) => {
                self.commit_group_mapping(&target_id, &context, group, persist);
                None
            }
            (PickerValue::Group(_), None) => {
                self.status_message = Some("Group mapping context is unavailable".to_string());
                None
            }
            // The session can go offline while the modal is open: a refresh
            // started before `c` can be rejected before Enter is pressed.
            (PickerValue::Status(status), _) => {
                if !self.can_write() {
                    return None;
                }
                self.start_write(target_id, WriteValue::Status(status), WriteKind::User)
            }
            (PickerValue::Priority(priority), _) => {
                if !self.can_write() {
                    return None;
                }
                self.start_write(target_id, WriteValue::Priority(priority), WriteKind::User)
            }
        }
    }

    /// Whether a write may start right now. Sets the refusal message itself, so
    /// every entry point refuses identically.
    fn can_write(&mut self) -> bool {
        if self.offline {
            self.status_message = Some(OFFLINE_REFUSAL.to_string());
            return false;
        }
        if self.pending_write.is_some() {
            self.status_message = Some(BUSY_REFUSAL.to_string());
            return false;
        }
        true
    }

    /// The task a write binding would act on, or `None` with the reason shown.
    fn write_target(&mut self) -> Option<Task> {
        self.ensure_view();
        match self.selected_task_ref().cloned() {
            Some(task) => Some(task),
            None => {
                self.status_message = Some(NO_TARGET.to_string());
                None
            }
        }
    }

    fn show_picker(&mut self, picker: Picker) {
        self.picker = Some(picker);
        self.input_mode = InputMode::Picker;
    }

    /// Open the status picker (`c`). Legal statuses are fetched lazily on the
    /// first open per list: eagerly loading every list would cost one request
    /// per list for a feature used a handful of times a session.
    pub fn open_status_picker(&mut self) -> Option<AppCommand> {
        if !self.can_write() {
            return None;
        }
        let task = self.write_target()?;
        if task.list_id.is_empty() {
            self.status_message = Some(UNKNOWN_LIST_REFUSAL.to_string());
            return None;
        }

        let mut picker = Picker::new(
            PickerKind::Status,
            format!("Set status for \"{}\"", task.name),
            &task,
        );
        match self.status_cache.get(&task.list_id) {
            Some(statuses) => {
                apply_status_rows(&mut picker, statuses, &task.status);
                self.show_picker(picker);
                None
            }
            None => {
                self.show_picker(picker);
                Some(AppCommand::FetchStatuses {
                    list_id: task.list_id,
                })
            }
        }
    }

    /// Open the priority picker (`P`). The five rows are fixed, so no fetch.
    pub fn open_priority_picker(&mut self) {
        if !self.can_write() {
            return;
        }
        let Some(task) = self.write_target() else {
            return;
        };
        let mut picker = Picker::new(
            PickerKind::Priority,
            format!("Set priority for \"{}\"", task.name),
            &task,
        );
        picker.rows = PRIORITY_ROWS
            .iter()
            .map(|(digit, value)| PickerRow {
                label: priority_row_label(*digit, *value),
                color: String::new(),
                value: PickerValue::Priority(*value),
                is_current: task.priority == *value,
            })
            .collect();
        picker.selected = picker.rows.iter().position(|r| r.is_current).unwrap_or(0);
        picker.state = PickerState::Ready;
        self.show_picker(picker);
    }

    /// A digit pressed inside the picker. Only the priority picker has
    /// shortcuts: its row set is fixed, unlike a list's statuses.
    pub fn picker_digit(&mut self, digit: char) -> Option<AppCommand> {
        let picker = self.picker.as_ref()?;
        if picker.kind != PickerKind::Priority {
            return None;
        }
        let value = priority_for_digit(digit)?;
        let target_id = picker.task_id.clone();
        self.close_picker();
        // Same reason as `confirm_picker_with`: the modal may have outlived the
        // connection that was live when it opened.
        if !self.can_write() {
            return None;
        }
        self.start_write(target_id, WriteValue::Priority(value), WriteKind::User)
    }

    /// Report a status lookup that cannot fill the open picker. The lookup is
    /// one-shot, so without this the modal would sit on "Loading..." forever.
    fn fail_status_picker(&mut self, list_id: &str, message: String) {
        if let Some(picker) = self.picker.as_mut() {
            if picker.kind == PickerKind::Status
                && picker.list_id == list_id
                && picker.state == PickerState::Loading
            {
                picker.state = PickerState::Error(message);
            }
        }
    }

    /// Legal statuses arrived. They are cached regardless of what the user did
    /// meanwhile; the open picker is filled only if it is still the same target.
    pub fn statuses_loaded(&mut self, list_id: &str, statuses: Vec<ListStatus>) {
        if statuses.is_empty() {
            // Caching this would be permanent: only a write's HTTP 400 evicts an
            // entry, and nothing can be written from an empty picker.
            self.fail_status_picker(list_id, "This list reports no statuses".to_string());
            return;
        }
        self.status_cache.insert(list_id.to_string(), statuses);

        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        if picker.kind != PickerKind::Status || picker.list_id != list_id {
            return;
        }
        let task_id = picker.task_id.clone();
        let Some(current) = self
            .tasks
            .iter()
            .find(|t| t.id == task_id && t.list_id == list_id)
            .map(|t| t.status.clone())
        else {
            self.fail_status_picker(
                list_id,
                "That task moved or is no longer loaded - press r to refresh".to_string(),
            );
            return;
        };
        let Some(statuses) = self.status_cache.get(list_id) else {
            return;
        };
        let mut picker = self.picker.take().expect("checked above");
        apply_status_rows(&mut picker, statuses, &current);
        self.picker = Some(picker);
    }

    /// The status lookup failed. Surfaced in the picker rather than swallowed.
    /// A late loser must never overwrite rows a newer winner already supplied.
    pub fn statuses_failed(&mut self, list_id: &str, error: &crate::api::ApiError) {
        self.fail_status_picker(list_id, format!("Could not load statuses: {error}"));
    }

    /// Consume the undo slot (`u`). Single slot, no redo.
    pub fn request_undo(&mut self) -> Option<AppCommand> {
        if !self.can_write() {
            return None;
        }
        let Some(entry) = self.undo.take() else {
            self.status_message = Some("Nothing to undo".to_string());
            return None;
        };
        self.start_write(entry.task_id, entry.value, WriteKind::Undo)
    }

    /// Apply one field locally and describe the write the loop must send.
    fn start_write(
        &mut self,
        task_id: String,
        value: WriteValue,
        kind: WriteKind,
    ) -> Option<AppCommand> {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) else {
            self.status_message = Some(GONE_TARGET.to_string());
            return None;
        };
        let previous = Box::new(task.clone());
        match &value {
            WriteValue::Status(status) => task.status = status.clone(),
            WriteValue::Priority(priority) => task.priority = *priority,
        }
        self.recompute_group_for(&task_id);

        self.status_message = Some(format!("Saving {}...", value.describe()));
        self.pending_write = Some(PendingWrite {
            value: value.clone(),
            previous,
            kind,
        });
        Some(AppCommand::Write { task_id, value })
    }

    /// Persist (or clear) a status -> group override and re-resolve every task.
    fn commit_group_mapping<F>(
        &mut self,
        task_id: &str,
        context: &GroupPickerContext,
        group: Option<TaskGroup>,
        persist: F,
    ) where
        F: FnOnce(&str, Option<TaskGroup>) -> Result<()>,
    {
        if !self.tasks.iter().any(|task| task.id == task_id) {
            self.status_message =
                Some("Task selected for mapping no longer exists - press r to refresh".to_string());
            return;
        }
        let status = context.status.as_str();
        let status_kind = context.status_kind.as_str();
        let key = status.to_lowercase();

        // The in-memory map is authoritative for the session, so a failed disk
        // write still takes effect.
        match group {
            Some(g) => {
                self.status_groups.insert(key, g);
            }
            None => {
                self.status_groups.remove(&key);
            }
        }
        self.recompute_groups();

        let write = persist(status, group);
        self.status_message = Some(match (group, write) {
            (Some(g), Ok(())) => {
                format!(
                    "Mapped \"{}\" -> {} (saved to config.toml)",
                    status,
                    g.label()
                )
            }
            (Some(g), Err(e)) => format!(
                "Mapped \"{}\" -> {} for this session only - could not save: {}",
                status,
                g.label(),
                e
            ),
            (None, Ok(())) => {
                let empty = HashMap::new();
                let (fallback, _) = crate::models::resolve_group(status, status_kind, &empty);
                format!(
                    "Cleared mapping for \"{}\" - now {} (api default)",
                    status,
                    fallback.label()
                )
            }
            (None, Err(e)) => format!(
                "Cleared \"{}\" for this session only - could not save: {}",
                status, e
            ),
        });
    }

    /// Every status present in the loaded tasks, with how it resolves.
    /// Sorted `fallback` first so unmapped statuses are the first thing seen.
    pub fn status_map_rows(&self) -> Vec<StatusMapRow> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for task in &self.tasks {
            *counts.entry(task.status.as_str()).or_insert(0) += 1;
        }

        let mut rows: Vec<StatusMapRow> = counts
            .into_iter()
            .map(|(status, count)| {
                let kind = self
                    .workspace_meta
                    .status(status)
                    .map(|m| m.kind.clone())
                    .unwrap_or_default();
                let (group, source) =
                    crate::models::resolve_group(status, &kind, &self.status_groups);
                StatusMapRow {
                    status: status.to_string(),
                    count,
                    kind,
                    group,
                    source,
                }
            })
            .collect();

        rows.sort_by(|a, b| {
            fn rank(s: GroupSource) -> u8 {
                match s {
                    GroupSource::Fallback => 0,
                    GroupSource::StatusType => 1,
                    GroupSource::UserConfig => 2,
                }
            }
            rank(a.source)
                .cmp(&rank(b.source))
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a.status.cmp(&b.status))
        });
        rows
    }

    pub fn open_status_map(&mut self) {
        self.status_map_scroll = 0;
        self.input_mode = InputMode::StatusMap;
    }

    pub fn close_status_map(&mut self) {
        self.status_map_scroll = 0;
        self.input_mode = InputMode::Normal;
    }

    /// Scroll the status map, clamped to the row count so it cannot run off
    /// the end of the content indefinitely.
    pub fn scroll_status_map(&mut self, delta: i32) {
        let max = u16::try_from(self.status_map_rows().len().saturating_sub(1)).unwrap_or(u16::MAX);
        let next = if delta >= 0 {
            self.status_map_scroll.saturating_add(delta as u16)
        } else {
            self.status_map_scroll.saturating_sub((-delta) as u16)
        };
        self.status_map_scroll = next.min(max);
    }

    pub fn scroll_status_map_page_down(&mut self) {
        self.scroll_status_map(i32::from(half_page(self.status_map_viewport_height)));
    }

    pub fn scroll_status_map_page_up(&mut self) {
        self.scroll_status_map(-i32::from(half_page(self.status_map_viewport_height)));
    }

    pub fn status_map_to_start(&mut self) {
        self.status_map_scroll = 0;
    }

    pub fn status_map_to_end(&mut self) {
        self.status_map_scroll =
            u16::try_from(self.status_map_rows().len().saturating_sub(1)).unwrap_or(u16::MAX);
    }

    /// Move focus to next pane (Ctrl+l)
    pub fn focus_next_pane(&mut self) {
        self.focused_pane = match self.focused_pane {
            FocusedPane::TaskList => FocusedPane::Preview,
            FocusedPane::Preview => FocusedPane::TaskList,
        };
    }

    /// Scroll preview down
    pub fn scroll_preview_down(&mut self) {
        self.preview_scroll = self.preview_scroll.saturating_add(1);
    }

    /// Scroll preview up
    pub fn scroll_preview_up(&mut self) {
        self.preview_scroll = self.preview_scroll.saturating_sub(1);
    }

    /// Reset preview scroll when task changes
    pub fn reset_preview_scroll(&mut self) {
        self.preview_scroll = 0;
    }

    /// Load local state from disk
    pub fn load_local_state(&mut self) -> Result<()> {
        let path = Config::state_path()?;
        if path.exists() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read state from {}", path.display()))?;
            self.local_state = serde_json::from_str(&content)
                .with_context(|| format!("Failed to parse state from {}", path.display()))?;
        }
        Ok(())
    }

    /// Save local state to disk
    pub fn save_local_state(&self) -> Result<()> {
        let path = Config::state_path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let content = serde_json::to_string_pretty(&self.local_state)?;
        fs::write(&path, content)?;
        Ok(())
    }

    /// Load cached tasks from disk
    pub fn load_cached_tasks(&mut self) -> Result<()> {
        let path = Config::cache_path()?;
        if path.exists() {
            let content = fs::read_to_string(&path)?;
            self.tasks = serde_json::from_str(&content)?;
            // `Task::resolved` is skipped on the wire, so without this every
            // offline start renders the whole workspace in Backlog.
            self.recompute_groups();
        }
        Ok(())
    }

    /// Load workspace metadata from disk, so an offline start still renders
    /// real type labels and real status colours.
    pub fn load_workspace_meta(&mut self) -> Result<()> {
        let path = Config::workspace_meta_path()?;
        if path.exists() {
            let content = fs::read_to_string(&path)?;
            self.workspace_meta = serde_json::from_str(&content)?;
            // `status_colors` is skipped on the wire; without this every cached
            // status renders in the fallback colour.
            self.workspace_meta.rebuild_status_colors();
        }
        Ok(())
    }

    /// Persist workspace metadata alongside the task cache.
    pub fn save_workspace_meta(&self) -> Result<()> {
        let path = Config::workspace_meta_path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let content = serde_json::to_string_pretty(&self.workspace_meta)?;
        fs::write(&path, content)?;
        Ok(())
    }

    /// Save tasks to cache
    pub fn save_tasks_cache(&self) -> Result<()> {
        let path = Config::cache_path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let content = serde_json::to_string_pretty(&self.tasks)?;
        fs::write(&path, content)?;
        Ok(())
    }

    /// Set tasks and update local state timestamp
    pub fn set_tasks(&mut self, tasks: Vec<Task>) {
        self.tasks = tasks;
        self.local_state.last_refresh = Some(Utc::now());
        self.selected_index = 0;
        self.recompute_groups();
    }

    /// Absorb a completed refresh: tasks, workspace metadata, and warnings.
    ///
    /// Metadata is rebuilt from scratch rather than merged, so a type or status
    /// deleted in ClickUp stops being reported here too.
    pub fn apply_fetch(&mut self, outcome: crate::api::FetchOutcome) {
        // A completed refresh makes the pre-refresh field value meaningless.
        self.undo = None;
        if let crate::api::CustomItemsOutcome::Success(items) = outcome.custom_items {
            let mut task_types: HashMap<u32, String> =
                items.into_iter().map(|item| (item.id, item.name)).collect();
            // The endpoint omits the built-in default type.
            task_types.entry(0).or_insert_with(|| "Task".to_string());
            self.workspace_meta.task_types = task_types;
        }

        self.workspace_meta.statuses.clear();
        for task in &outcome.tasks {
            self.workspace_meta
                .observe_status(&task.status, &task.status_color, &task.status_kind);
        }
        self.workspace_meta.rebuild_status_colors();

        self.set_tasks(outcome.tasks);

        // Warnings must outrank the "Loaded N" line, otherwise a page-cap or
        // custom_item failure is silently invisible. Owning the message here
        // keeps every caller (and Phase 2's FetchEvent::Done) from clobbering it.
        self.status_message = Some(if outcome.warnings.is_empty() {
            format!("Loaded {} tasks", self.tasks.len())
        } else {
            outcome.warnings.join(" | ")
        });
    }

    /// Rebuild the view if its inputs changed. Must be the first statement of
    /// `ui::render` and of every method that reads rows; on a cache hit it is
    /// one tuple comparison.
    pub fn ensure_view(&mut self) {
        self.view.ensure(
            &self.tasks,
            &self.local_state,
            self.user_id,
            &self.search_query,
            self.tasks_revision,
            self.overlay_revision,
        );
        // Selection can outlive a shrinking list (a refresh, a remap, a snooze).
        let len = self.view.rows(self.current_group).len();
        if self.selected_index >= len {
            self.selected_index = len.saturating_sub(1);
        }
        let search_len = self.view.search_rows().len();
        if self.search_selected_index >= search_len {
            self.search_selected_index = search_len.saturating_sub(1);
        }
    }

    /// Rows of the current group. Call `ensure_view` first.
    pub fn rows(&self) -> &[Row] {
        self.view.rows(self.current_group)
    }

    /// Per-group counts. By construction these equal `rows().len()` for each
    /// group — there is no second pipeline that can drift.
    pub fn counts(&self) -> [usize; GROUP_COUNT] {
        self.view.counts()
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.rows().get(self.selected_index)
    }

    pub fn search_rows(&self) -> &[Row] {
        self.view.search_rows()
    }

    pub fn selected_search_row(&self) -> Option<&Row> {
        self.search_rows().get(self.search_selected_index)
    }

    /// The task a row refers to.
    pub fn row_task(&self, row: &Row) -> &Task {
        &self.tasks[row.task_index]
    }

    /// The selected task, as a borrow. Call `ensure_view` first.
    pub fn selected_task_ref(&self) -> Option<&Task> {
        self.selected_row().map(|r| self.row_task(r))
    }

    /// The selected task's id, for mutators that then need `&mut self`.
    fn selected_task_id(&mut self) -> Option<String> {
        self.ensure_view();
        self.selected_task_ref().map(|t| t.id.clone())
    }

    /// The selected search hit's task, as a borrow.
    pub fn selected_search_task(&self) -> Option<&Task> {
        self.selected_search_row().map(|r| self.row_task(r))
    }

    /// Move search selection up
    pub fn search_select_prev(&mut self) {
        self.search_selected_index = self.search_selected_index.saturating_sub(1);
    }

    /// Move search selection down
    pub fn search_select_next(&mut self) {
        self.ensure_view();
        let last = self.search_rows().len().saturating_sub(1);
        if self.search_selected_index < last {
            self.search_selected_index += 1;
        }
    }

    /// Move selection up
    pub fn select_prev(&mut self) {
        self.selected_index = self.selected_index.saturating_sub(1);
    }

    /// Move selection down
    pub fn select_next(&mut self) {
        self.ensure_view();
        let last = self.rows().len().saturating_sub(1);
        if self.selected_index < last {
            self.selected_index += 1;
        }
    }

    /// Jump to the first row.
    pub fn select_first(&mut self) {
        self.selected_index = 0;
        self.reset_preview_scroll();
    }

    /// Jump to the last row.
    pub fn select_last(&mut self) {
        self.ensure_view();
        self.selected_index = self.rows().len().saturating_sub(1);
        self.reset_preview_scroll();
    }

    /// Half a page down in whichever pane has focus.
    pub fn page_down(&mut self) {
        match self.focused_pane {
            FocusedPane::TaskList => {
                self.ensure_view();
                let last = self.rows().len().saturating_sub(1);
                let amount = usize::from(half_page(self.task_list_viewport_height));
                self.selected_index = self.selected_index.saturating_add(amount).min(last);
                self.reset_preview_scroll();
            }
            FocusedPane::Preview => {
                let amount = half_page(self.preview_viewport_height);
                self.preview_scroll = self.preview_scroll.saturating_add(amount);
            }
        }
    }

    /// Half a page up in whichever pane has focus.
    pub fn page_up(&mut self) {
        match self.focused_pane {
            FocusedPane::TaskList => {
                let amount = usize::from(half_page(self.task_list_viewport_height));
                self.selected_index = self.selected_index.saturating_sub(amount);
                self.reset_preview_scroll();
            }
            FocusedPane::Preview => {
                let amount = half_page(self.preview_viewport_height);
                self.preview_scroll = self.preview_scroll.saturating_sub(amount);
            }
        }
    }

    /// Scroll the help overlay. Clamped to a generous ceiling so it cannot run
    /// away; Phase 3 replaces this with the measured content height.
    pub fn scroll_help(&mut self, delta: i32) {
        const HELP_SCROLL_MAX: u16 = 200;
        let next = if delta >= 0 {
            self.help_scroll.saturating_add(delta as u16)
        } else {
            self.help_scroll.saturating_sub((-delta) as u16)
        };
        self.help_scroll = next.min(HELP_SCROLL_MAX);
    }

    pub fn scroll_help_page_down(&mut self) {
        self.scroll_help(i32::from(half_page(self.help_viewport_height)));
    }

    pub fn scroll_help_page_up(&mut self) {
        self.scroll_help(-i32::from(half_page(self.help_viewport_height)));
    }

    /// Advance the loading spinner.
    pub fn tick_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    /// Current spinner glyph. ASCII, because emoji cell width varies by
    /// terminal and would desynchronise the status bar.
    pub fn spinner(&self) -> char {
        const FRAMES: [char; 4] = ['|', '/', '-', '\\'];
        FRAMES[self.spinner_frame % FRAMES.len()]
    }

    /// Classify a failed refresh. A rejected token is sticky and arms the
    /// re-auth path; anything else is transient and must not look permanent.
    pub fn note_fetch_failure(&mut self, error: &crate::api::ApiError) {
        use crate::api::ApiError;
        match error {
            ApiError::Unauthorized => {
                self.offline = true;
                self.auth_failed = true;
                self.error_banner = Some(
                    "OFFLINE - token rejected (401). Showing cached tasks. \
                     Press r to retry after rotating the token."
                        .to_string(),
                );
            }
            // Everything else — including a dropped connection — is transient.
            // A flaky refresh must not flip the session read-only; only a
            // rejected token (above) or the startup preflight sets `offline`.
            _ => {
                self.status_message = Some(format!("Failed: {error}"));
            }
        }
    }

    /// A write was acknowledged. The PUT response is the full updated task, so
    /// it is swapped in wholesale rather than refetched.
    pub fn write_succeeded(&mut self, task_id: &str, updated: Task) {
        let pending = self.pending_write.take();

        let Some(slot) = self.tasks.iter().position(|t| t.id == task_id) else {
            // The task went away while the write was in flight. Re-inserting it
            // would resurrect something the user can no longer see in ClickUp.
            self.status_message = Some(
                "Change saved, but that task is no longer loaded - press r to refresh".to_string(),
            );
            return;
        };

        // The server may coerce a value, or another writer may have won.
        let coerced = match pending.as_ref().map(|p| &p.value) {
            Some(WriteValue::Status(want)) if !want.eq_ignore_ascii_case(&updated.status) => {
                Some(format!(
                    "Server set status to \"{}\", not \"{}\" - press r to refresh",
                    updated.status, want
                ))
            }
            _ => None,
        };

        self.tasks[slot] = updated;
        // `convert_task` yields `resolved: None`, so without this the task
        // drops into Backlog — the opposite of what the user asked for.
        self.recompute_group_for(task_id);

        if let Some(pending) = pending.as_ref() {
            if pending.kind == WriteKind::User {
                let restore = match &pending.value {
                    WriteValue::Status(_) => WriteValue::Status(pending.previous.status.clone()),
                    WriteValue::Priority(_) => WriteValue::Priority(pending.previous.priority),
                };
                self.undo = Some(UndoEntry {
                    task_id: task_id.to_string(),
                    value: restore,
                });
            }
        }

        self.status_message = Some(match (coerced, pending) {
            (Some(conflict), _) => conflict,
            (None, Some(pending)) if pending.kind == WriteKind::Undo => {
                format!("Undone - {}", pending.value.describe())
            }
            (None, Some(pending)) => format!("Changed {} (u to undo)", pending.value.describe()),
            (None, None) => "Saved".to_string(),
        });
    }

    /// A write failed. Roll back to exactly the pre-keypress state.
    ///
    /// The undo slot is untouched: it refers to an *earlier*, still-applied
    /// change, and a reverted write leaves that change exactly as it was.
    pub fn write_failed(&mut self, task_id: &str, error: &crate::api::ApiError) {
        use crate::api::ApiError;
        let Some(pending) = self.pending_write.take() else {
            self.status_message = Some(format!("Change failed: {error}"));
            return;
        };

        // A 400 means the status is not legal for this task's current list —
        // the list moved, or its statuses changed. Drop that one entry so the
        // next attempt refetches; nothing else invalidates the cache.
        if matches!(error, ApiError::Api { code: 400, .. }) && !pending.previous.list_id.is_empty()
        {
            self.status_cache.remove(&pending.previous.list_id);
        }

        let Some(slot) = self.tasks.iter_mut().find(|t| t.id == task_id) else {
            self.status_message = Some(format!(
                "Change failed and that task is no longer loaded: {error}"
            ));
            return;
        };
        *slot = *pending.previous;
        self.recompute_group_for(task_id);
        self.status_message = Some(format!("Change failed, reverted: {error}"));
    }

    /// Switch to a tab/group
    pub fn switch_group(&mut self, group: TaskGroup) {
        self.current_group = group;
        self.selected_index = 0;
    }

    /// Switch to next tab
    pub fn next_tab(&mut self) {
        let idx = (self.current_group.index() + 1) % TaskGroup::all().len();
        if let Some(group) = TaskGroup::from_index(idx) {
            self.switch_group(group);
        }
    }

    /// Switch to previous tab
    pub fn prev_tab(&mut self) {
        let len = TaskGroup::all().len();
        let idx = (self.current_group.index() + len - 1) % len;
        if let Some(group) = TaskGroup::from_index(idx) {
            self.switch_group(group);
        }
    }

    /// Toggle pin on selected task
    pub fn toggle_pin(&mut self) {
        let Some(id) = self.selected_task_id() else {
            return;
        };
        self.local_state.toggle_pin(&id);
        let pinned = self.local_state.is_pinned(&id);
        self.status_message = Some(if pinned {
            "Task pinned".to_string()
        } else {
            "Task unpinned".to_string()
        });
        self.overlay_revision = self.overlay_revision.wrapping_add(1);
        if let Err(e) = self.save_local_state() {
            self.status_message = Some(format!("Failed to save: {e}"));
        }
    }

    /// Start snooze input mode
    pub fn start_snooze(&mut self) {
        if let Some(id) = self.selected_task_id() {
            self.snooze_target_id = Some(id);
            self.input_mode = InputMode::Snooze;
            self.snooze_input.clear();
            self.status_message = Some("Snooze for how many days? (Enter number)".to_string());
        }
    }

    fn apply_snooze_to_target(
        &mut self,
        days: i64,
        now: chrono::DateTime<Utc>,
    ) -> std::result::Result<String, &'static str> {
        let id = self
            .snooze_target_id
            .clone()
            .ok_or("No snooze target selected")?;
        if !self.tasks.iter().any(|task| task.id == id) {
            return Err("Task selected for snooze no longer exists - press r to refresh");
        }
        self.local_state.snooze(&id, now + Duration::days(days));
        self.overlay_revision = self.overlay_revision.wrapping_add(1);
        Ok(id)
    }

    /// Confirm snooze with entered days
    pub fn confirm_snooze(&mut self) {
        match self.snooze_input.parse::<i64>() {
            Ok(days) => match self.apply_snooze_to_target(days, Utc::now()) {
                Ok(_) => {
                    self.status_message = Some(format!("Task snoozed for {days} days"));
                    if let Err(e) = self.save_local_state() {
                        self.status_message = Some(format!("Failed to save: {e}"));
                    }
                }
                Err(message) => self.status_message = Some(message.to_string()),
            },
            Err(_) => {
                self.status_message = Some("Invalid number".to_string());
            }
        }
        self.input_mode = InputMode::Normal;
        self.snooze_input.clear();
        self.snooze_target_id = None;
    }

    /// Unsnooze selected task
    pub fn unsnooze(&mut self) {
        let Some(id) = self.selected_task_id() else {
            return;
        };
        self.local_state.unsnooze(&id);
        self.status_message = Some("Task unsnoozed".to_string());
        self.overlay_revision = self.overlay_revision.wrapping_add(1);
        if let Err(e) = self.save_local_state() {
            self.status_message = Some(format!("Failed to save: {e}"));
        }
    }

    /// Open selected task in browser
    pub fn open_in_browser(&mut self) {
        self.ensure_view();
        let Some(url) = self.selected_task_ref().map(|t| t.url.clone()) else {
            return;
        };
        self.status_message = Some(match open::that(&url) {
            Ok(()) => "Opened in browser".to_string(),
            Err(e) => format!("Failed to open: {e}"),
        });
    }

    /// Copy selected task details to clipboard
    pub fn copy_to_clipboard(&mut self) {
        self.ensure_view();
        let Some(task) = self.selected_task_ref() else {
            return;
        };

        let mut parts = vec![format!("[{}]", task.status)];
        if let Some(type_label) = self.workspace_meta.type_label(task.custom_item_id) {
            parts.push(format!("[{type_label}]"));
        }
        if let Some(custom_id) = &task.custom_id {
            parts.push(custom_id.clone());
        }
        parts.push(task.name.clone());
        let text = parts.join(" ");

        self.status_message = Some(match arboard::Clipboard::new() {
            Ok(mut clipboard) => match clipboard.set_text(&text) {
                Ok(()) => "Copied task details".to_string(),
                Err(e) => format!("Failed to copy: {e}"),
            },
            Err(e) => format!("Clipboard error: {e}"),
        });
    }

    /// Start search mode
    pub fn start_search(&mut self) {
        self.input_mode = InputMode::Search;
        self.search_query.clear();
        self.search_selected_index = 0;
    }

    /// Exit search/snooze mode
    pub fn cancel_input(&mut self) {
        self.input_mode = InputMode::Normal;
        self.search_query.clear();
        self.snooze_input.clear();
        self.snooze_target_id = None;
    }

    /// Handle character input based on mode
    pub fn handle_char(&mut self, c: char) {
        match self.input_mode {
            InputMode::Search => {
                self.search_query.push(c);
                self.search_selected_index = 0;
            }
            InputMode::Snooze => {
                if c.is_ascii_digit() {
                    self.snooze_input.push(c);
                }
            }
            InputMode::Normal | InputMode::Help | InputMode::Picker | InputMode::StatusMap => {}
        }
    }

    /// Handle backspace in input modes
    pub fn handle_backspace(&mut self) {
        match self.input_mode {
            InputMode::Search => {
                self.search_query.pop();
                self.search_selected_index = 0;
            }
            InputMode::Snooze => {
                self.snooze_input.pop();
            }
            InputMode::Normal | InputMode::Help | InputMode::Picker | InputMode::StatusMap => {}
        }
    }

    /// Clear status message
    pub fn clear_status(&mut self) {
        self.status_message = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, status: &str) -> Task {
        Task {
            id: id.to_string(),
            name: id.to_string(),
            status: status.to_string(),
            list_name: "List".to_string(),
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
            parent_id: None,
            top_level_parent: None,
            assignee_ids: vec![1],
            assignee_names: Vec::new(),
            resolved: Some((TaskGroup::MyAction, GroupSource::StatusType)),
        }
    }

    #[test]
    fn snooze_confirmation_keeps_the_opened_task_target() {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task("a", "alpha"), task("b", "beta")]);
        app.start_snooze();

        let mut missing = App::new(&Config::default(), false);
        missing.set_tasks(vec![task("gone", "alpha")]);
        missing.start_snooze();
        missing.snooze_input = "2".to_string();
        missing.set_tasks(vec![task("b", "beta")]);
        missing.confirm_snooze();
        assert!(missing.local_state.overlays.is_empty());
        assert_eq!(
            missing.status_message.as_deref(),
            Some("Task selected for snooze no longer exists - press r to refresh")
        );
        assert_eq!(missing.snooze_target_id, None);
        app.set_tasks(vec![task("b", "beta"), task("a", "alpha")]);

        let now = Utc::now();
        assert_eq!(app.apply_snooze_to_target(2, now), Ok("a".to_string()));
        assert!(app.local_state.is_snoozed("a", now));
        assert!(!app.local_state.is_snoozed("b", now));

        let mut cancelled = App::new(&Config::default(), false);
        cancelled.set_tasks(vec![task("cancelled", "alpha")]);
        cancelled.start_snooze();
        cancelled.cancel_input();
        assert_eq!(cancelled.snooze_target_id, None);
    }

    #[test]
    fn group_picker_keeps_target_and_rejects_a_disappeared_task() {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task("a", "alpha"), task("b", "beta")]);
        app.open_group_picker();
        let target_id = app.picker.as_ref().unwrap().task_id.clone();

        app.set_tasks(vec![task("b", "beta"), task("a", "alpha")]);
        assert_eq!(target_id, "a");
        assert_eq!(
            app.picker.as_ref().unwrap().group_context,
            Some(GroupPickerContext {
                status: "alpha".to_string(),
                status_kind: "custom".to_string(),
            })
        );

        app.set_tasks(vec![task("b", "beta")]);
        let mappings_before = app.status_groups.clone();
        app.confirm_picker_with(|_, _| panic!("missing target must not be persisted"));
        assert_eq!(app.status_groups, mappings_before);
        assert_eq!(
            app.status_message.as_deref(),
            Some("Task selected for mapping no longer exists - press r to refresh")
        );
    }

    #[test]
    fn group_picker_maps_the_opened_status_after_refresh_changes_task_status() {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task("a", "status x"), task("b", "other")]);
        app.open_group_picker();
        app.picker.as_mut().unwrap().selected = app
            .picker
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|row| row.value == PickerValue::Group(Some(TaskGroup::Waiting)))
            .unwrap();

        app.set_tasks(vec![task("b", "other"), task("a", "status y")]);
        app.confirm_picker_with(|status, group| {
            assert_eq!(status, "status x");
            assert_eq!(group, Some(TaskGroup::Waiting));
            Ok(())
        });

        assert_eq!(app.status_groups.get("status x"), Some(&TaskGroup::Waiting));
        assert!(!app.status_groups.contains_key("status y"));
    }
    #[test]
    fn half_page_uses_measured_viewport_with_minimum_one() {
        assert_eq!(half_page(0), 1);
        assert_eq!(half_page(1), 1);
        assert_eq!(half_page(7), 3);
        assert_eq!(half_page(20), 10);
    }
    #[test]
    fn successful_empty_custom_items_replaces_cached_task_types() {
        let mut app = App::new(&Config::default(), false);
        app.workspace_meta
            .task_types
            .insert(42, "Cached".to_string());

        app.apply_fetch(crate::api::FetchOutcome {
            tasks: Vec::new(),
            custom_items: crate::api::CustomItemsOutcome::Success(Vec::new()),
            warnings: Vec::new(),
        });

        assert_eq!(app.workspace_meta.task_types.len(), 1);
        assert_eq!(app.workspace_meta.type_label(Some(0)), Some("Task"));
    }

    #[test]
    fn failed_custom_items_preserves_cached_task_types() {
        let mut app = App::new(&Config::default(), false);
        app.workspace_meta
            .task_types
            .insert(42, "Cached".to_string());

        app.apply_fetch(crate::api::FetchOutcome {
            tasks: Vec::new(),
            custom_items: crate::api::CustomItemsOutcome::Failed,
            warnings: vec!["Could not load task types".to_string()],
        });

        assert_eq!(app.workspace_meta.type_label(Some(42)), Some("Cached"));
    }

    // ---- Phase 4: status/priority write-back -------------------------------

    fn task_in(id: &str, status: &str, list_id: &str) -> Task {
        Task {
            list_id: list_id.to_string(),
            ..task(id, status)
        }
    }

    fn statuses(names: &[&str]) -> Vec<ListStatus> {
        names
            .iter()
            .map(|n| ListStatus {
                status: (*n).to_string(),
                color: "#101010".to_string(),
            })
            .collect()
    }

    /// One task "a" with status "alpha" in list "1".
    fn ready_app() -> App {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task("a", "alpha")]);
        app
    }

    /// A cached-status app with an optimistic `alpha` -> `beta` write in flight.
    fn app_with_status_write() -> App {
        let mut app = ready_app();
        app.status_cache
            .insert("1".to_string(), statuses(&["alpha", "beta"]));
        app.open_status_picker();
        app.picker_select_next();
        app.confirm_picker();
        app
    }

    #[test]
    fn priority_picker_rows_are_fixed_and_digits_apply_directly() {
        let mut app = ready_app();
        app.open_priority_picker();
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.kind, PickerKind::Priority);
        assert_eq!(picker.state, PickerState::Ready);
        assert_eq!(
            picker
                .rows
                .iter()
                .map(|r| r.label.as_str())
                .collect::<Vec<_>>(),
            ["1 Urgent", "2 High", "3 Normal", "4 Low", "0 Clear"]
        );
        assert_eq!(
            picker
                .rows
                .iter()
                .map(|r| r.value.clone())
                .collect::<Vec<_>>(),
            vec![
                PickerValue::Priority(Some(1)),
                PickerValue::Priority(Some(2)),
                PickerValue::Priority(Some(3)),
                PickerValue::Priority(Some(4)),
                PickerValue::Priority(None),
            ]
        );

        for (digit, want) in [
            ('1', Some(1)),
            ('2', Some(2)),
            ('3', Some(3)),
            ('4', Some(4)),
            ('0', None),
        ] {
            let mut app = ready_app();
            app.open_priority_picker();
            assert_eq!(
                app.picker_digit(digit),
                Some(AppCommand::Write {
                    task_id: "a".to_string(),
                    value: WriteValue::Priority(want),
                })
            );
            assert_eq!(app.tasks[0].priority, want);
            assert!(app.picker.is_none());
            assert_eq!(app.input_mode, InputMode::Normal);
        }

        let mut app = ready_app();
        app.open_priority_picker();
        assert_eq!(app.picker_digit('5'), None);
        assert!(app.picker.is_some());
    }

    #[test]
    fn status_picker_has_no_digit_shortcuts() {
        let mut app = ready_app();
        app.status_cache
            .insert("1".to_string(), statuses(&["alpha", "beta"]));
        app.open_status_picker();
        assert_eq!(app.picker_digit('1'), None);
        assert!(app.pending_write.is_none());
        assert!(app.picker.is_some());
    }

    #[test]
    fn status_picker_refuses_a_cached_task_without_a_list() {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task_in("a", "alpha", "")]);

        assert_eq!(app.open_status_picker(), None);
        assert!(app.picker.is_none());
        assert_eq!(app.input_mode, InputMode::Normal);
        assert_eq!(
            app.status_message.as_deref(),
            Some("Status list unknown for this cached task - press r to refresh")
        );
    }

    #[test]
    fn status_picker_loads_lazily_once_then_opens_from_cache() {
        let mut app = ready_app();

        assert_eq!(
            app.open_status_picker(),
            Some(AppCommand::FetchStatuses {
                list_id: "1".to_string()
            })
        );
        assert_eq!(app.picker.as_ref().unwrap().state, PickerState::Loading);

        app.statuses_loaded("1", statuses(&["beta", "alpha"]));
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.state, PickerState::Ready);
        assert_eq!(picker.rows.len(), 2);
        assert_eq!(picker.selected, 1, "current status must start selected");
        assert!(picker.rows[1].is_current);

        app.close_picker();
        assert_eq!(app.open_status_picker(), None, "second open must use cache");
        assert_eq!(app.picker.as_ref().unwrap().state, PickerState::Ready);
    }

    #[test]
    fn status_load_failure_shows_in_the_picker_and_is_not_cached() {
        let mut app = ready_app();
        app.open_status_picker();
        app.statuses_failed("1", &crate::api::ApiError::RateLimited);

        match &app.picker.as_ref().unwrap().state {
            PickerState::Error(message) => assert!(message.contains("429")),
            other => panic!("expected an error state, got {other:?}"),
        }
        assert!(!app.status_cache.contains_key("1"));
    }

    #[test]
    fn a_status_result_never_populates_a_different_target() {
        let mut app = App::new(&Config::default(), false);
        app.set_tasks(vec![task_in("a", "alpha", "1"), task_in("b", "beta", "2")]);
        app.open_status_picker();
        app.close_picker();
        app.selected_index = 1;
        app.open_status_picker();

        app.statuses_loaded("1", statuses(&["alpha"]));

        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.task_id, "b");
        assert_eq!(picker.state, PickerState::Loading);
        assert!(app.status_cache.contains_key("1"), "cache still fills");
    }

    #[test]
    fn a_picker_commit_refuses_a_session_that_went_offline() {
        // A refresh can fail with 401 while the modal is open: the token the
        // write would use has already been rejected.
        let mut app = ready_app();
        app.status_cache
            .insert("1".to_string(), statuses(&["alpha", "beta"]));
        app.open_status_picker();
        app.picker.as_mut().unwrap().selected = 1;
        app.offline = true;

        assert_eq!(app.confirm_picker(), None);
        assert!(app.picker.is_none(), "the modal must close either way");
        assert!(app.pending_write.is_none());
        assert_eq!(app.tasks[0].status, "alpha", "no optimistic mutation");
        assert_eq!(app.status_message.as_deref(), Some(OFFLINE_REFUSAL));

        let mut app = ready_app();
        app.open_priority_picker();
        app.offline = true;

        assert_eq!(app.picker_digit('1'), None);
        assert!(app.picker.is_none());
        assert!(app.pending_write.is_none());
        assert_eq!(app.tasks[0].priority, None, "no optimistic mutation");
        assert_eq!(app.status_message.as_deref(), Some(OFFLINE_REFUSAL));
    }

    #[test]
    fn a_late_status_failure_never_disturbs_a_ready_picker() {
        // `c` Esc `c` leaves two lookups outstanding; the loser may fail after
        // the winner has already filled the picker.
        let mut app = ready_app();
        app.open_status_picker();
        app.statuses_loaded("1", statuses(&["alpha", "beta"]));

        app.statuses_failed("1", &crate::api::ApiError::RateLimited);

        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.state, PickerState::Ready);
        assert_eq!(picker.rows.len(), 2, "visible rows stay committable");
    }

    #[test]
    fn an_empty_status_list_is_never_cached() {
        // Only a write's HTTP 400 invalidates an entry, and nothing can be
        // written from an empty picker - caching one would be permanent.
        let mut app = ready_app();
        app.open_status_picker();

        app.statuses_loaded("1", Vec::new());

        match &app.picker.as_ref().unwrap().state {
            PickerState::Error(message) => assert!(message.contains("no statuses")),
            other => panic!("expected an error state, got {other:?}"),
        }
        assert!(!app.status_cache.contains_key("1"));

        app.close_picker();
        assert_eq!(
            app.open_status_picker(),
            Some(AppCommand::FetchStatuses {
                list_id: "1".to_string()
            }),
            "the next open must refetch"
        );
    }

    #[test]
    fn a_status_result_whose_target_moved_reports_instead_of_hanging() {
        // The lookup is one-shot: nothing else will arrive for this picker.
        let mut app = ready_app();
        app.open_status_picker();
        app.set_tasks(vec![task_in("a", "alpha", "9")]);

        app.statuses_loaded("1", statuses(&["alpha"]));

        match &app.picker.as_ref().unwrap().state {
            PickerState::Error(message) => assert!(message.contains("press r to refresh")),
            other => panic!("expected an error state, got {other:?}"),
        }

        let mut app = ready_app();
        app.open_status_picker();
        app.set_tasks(Vec::new());

        app.statuses_loaded("1", statuses(&["alpha"]));

        assert!(matches!(
            app.picker.as_ref().unwrap().state,
            PickerState::Error(_)
        ));
    }

    #[test]
    fn writes_are_refused_offline() {
        const REFUSAL: &str = "Not available offline - ClickUp is unreachable or the token was rejected. Quit (q) and run: clickup-tui --setup";
        let mut app = ready_app();
        app.offline = true;
        app.undo = Some(UndoEntry {
            task_id: "a".to_string(),
            value: WriteValue::Priority(None),
        });

        assert_eq!(app.open_status_picker(), None);
        assert_eq!(app.status_message.as_deref(), Some(REFUSAL));
        app.open_priority_picker();
        assert!(app.picker.is_none());
        assert_eq!(app.request_undo(), None);
        assert!(app.undo.is_some(), "a refused undo is not consumed");
        assert_eq!(app.status_message.as_deref(), Some(REFUSAL));
    }

    #[test]
    fn only_one_write_may_be_in_flight() {
        let mut app = app_with_status_write();
        assert!(app.pending_write.is_some());
        app.undo = Some(UndoEntry {
            task_id: "a".to_string(),
            value: WriteValue::Status("alpha".to_string()),
        });

        assert_eq!(app.open_status_picker(), None);
        assert!(app.picker.is_none());
        assert_eq!(
            app.status_message.as_deref(),
            Some("A change is still saving - wait for it to finish")
        );
        app.open_priority_picker();
        assert!(app.picker.is_none());
        assert_eq!(app.request_undo(), None);
        assert!(app.undo.is_some());
    }

    #[test]
    fn confirming_a_status_mutates_locally_and_regroups() {
        let mut app = ready_app();
        app.status_groups
            .insert("beta".to_string(), TaskGroup::Waiting);
        app.status_cache
            .insert("1".to_string(), statuses(&["alpha", "beta"]));
        app.open_status_picker();
        app.picker_select_next();
        let revision = app.tasks_revision;

        assert_eq!(
            app.confirm_picker(),
            Some(AppCommand::Write {
                task_id: "a".to_string(),
                value: WriteValue::Status("beta".to_string()),
            })
        );
        assert_eq!(app.tasks[0].status, "beta");
        assert_eq!(app.tasks[0].group(), TaskGroup::Waiting);
        assert_ne!(app.tasks_revision, revision);
        assert!(app.picker.is_none());
        assert_eq!(app.input_mode, InputMode::Normal);

        let pending = app.pending_write.as_ref().unwrap();
        assert_eq!(pending.previous.status, "alpha");
        assert_eq!(pending.value, WriteValue::Status("beta".to_string()));
    }

    #[test]
    fn a_successful_write_swaps_the_response_and_arms_undo() {
        let mut app = app_with_status_write();
        let mut updated = task("a", "BETA");
        updated.priority = Some(2);
        updated.resolved = None;

        app.write_succeeded("a", updated);

        assert!(app.pending_write.is_none());
        assert_eq!(app.tasks[0].priority, Some(2));
        assert!(
            app.tasks[0].resolved.is_some(),
            "the swapped task must be regrouped"
        );
        let undo = app.undo.as_ref().unwrap();
        assert_eq!(undo.task_id, "a");
        assert_eq!(undo.value, WriteValue::Status("alpha".to_string()));
        assert!(app.status_message.as_deref().unwrap().contains("u to undo"));
    }

    #[test]
    fn a_coerced_status_is_reported_as_a_conflict() {
        let mut app = app_with_status_write();
        app.write_succeeded("a", task("a", "gamma"));

        let message = app.status_message.as_deref().unwrap();
        assert!(message.contains("gamma"), "{message}");
        assert!(message.contains("beta"), "{message}");
        assert!(!message.contains("u to undo"), "{message}");
    }

    #[test]
    fn a_vanished_target_is_not_resurrected_by_an_acknowledgement() {
        let mut app = app_with_status_write();
        app.tasks.clear();

        app.write_succeeded("a", task("a", "beta"));

        assert!(app.tasks.is_empty());
        assert!(app.pending_write.is_none());
        assert!(app.status_message.as_deref().unwrap().contains("refresh"));
    }

    #[test]
    fn a_failed_write_rolls_back_exactly_and_keeps_an_older_undo() {
        let mut app = ready_app();
        app.undo = Some(UndoEntry {
            task_id: "a".to_string(),
            value: WriteValue::Priority(None),
        });
        app.open_priority_picker();
        app.picker_digit('1');
        assert_eq!(app.tasks[0].priority, Some(1));

        app.write_failed("a", &crate::api::ApiError::Network("boom".to_string()));

        assert_eq!(app.tasks[0].priority, None);
        assert_eq!(app.tasks[0].status, "alpha");
        assert!(app.pending_write.is_none());
        assert!(
            app.undo.is_some(),
            "a failed write must not discard an earlier undo"
        );
        assert!(app.status_message.as_deref().unwrap().contains("boom"));
    }

    #[test]
    fn http_400_invalidates_only_the_target_list_cache() {
        let mut app = app_with_status_write();
        app.status_cache
            .insert("2".to_string(), statuses(&["other"]));

        app.write_failed(
            "a",
            &crate::api::ApiError::Api {
                code: 400,
                message: "status not found".to_string(),
            },
        );

        assert!(!app.status_cache.contains_key("1"));
        assert!(app.status_cache.contains_key("2"));
    }

    #[test]
    fn http_404_keeps_the_task_and_asks_for_a_refresh() {
        let mut app = app_with_status_write();

        app.write_failed("a", &crate::api::ApiError::NotFound);

        assert_eq!(app.tasks.len(), 1);
        assert_eq!(app.tasks[0].status, "alpha");
        assert!(app.status_cache.contains_key("1"), "404 is not a 400");
        assert!(app.status_message.as_deref().unwrap().contains("refresh"));
    }

    #[test]
    fn undo_is_consumed_immediately_and_never_arms_a_redo() {
        let mut app = app_with_status_write();
        app.write_succeeded("a", task("a", "beta"));

        assert_eq!(
            app.request_undo(),
            Some(AppCommand::Write {
                task_id: "a".to_string(),
                value: WriteValue::Status("alpha".to_string()),
            })
        );
        assert!(app.undo.is_none());
        assert_eq!(app.tasks[0].status, "alpha", "undo is optimistic too");

        app.write_succeeded("a", task("a", "alpha"));
        assert!(app.undo.is_none(), "an undo must not arm a redo");

        assert_eq!(app.request_undo(), None);
        assert_eq!(app.status_message.as_deref(), Some("Nothing to undo"));
    }

    #[test]
    fn a_failed_undo_returns_to_the_state_immediately_before_u() {
        let mut app = app_with_status_write();
        app.write_succeeded("a", task("a", "beta"));
        app.request_undo();

        app.write_failed("a", &crate::api::ApiError::RateLimited);

        assert_eq!(app.tasks[0].status, "beta");
        assert!(app.undo.is_none(), "the slot stays consumed");
        assert!(app.pending_write.is_none());
    }

    #[test]
    fn undo_survives_a_failed_refresh_and_dies_with_a_successful_one() {
        let mut app = ready_app();
        app.undo = Some(UndoEntry {
            task_id: "a".to_string(),
            value: WriteValue::Priority(None),
        });

        app.note_fetch_failure(&crate::api::ApiError::Network("down".to_string()));
        assert!(app.undo.is_some());

        app.apply_fetch(crate::api::FetchOutcome {
            tasks: vec![task("a", "alpha")],
            custom_items: crate::api::CustomItemsOutcome::Failed,
            warnings: Vec::new(),
        });
        assert!(app.undo.is_none());
    }
}

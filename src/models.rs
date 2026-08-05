//! Data models for tasks and local state

use chrono::{DateTime, Utc};
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Number of task groups. Kept in sync with `TaskGroup::all()`.
#[allow(dead_code)] // Phase 3 build_all_groups consumes this.
pub const GROUP_COUNT: usize = 5;

/// Task group based on responsibility
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TaskGroup {
    #[default]
    MyAction,
    Waiting,
    Backlog,
    Done,
    Snoozed,
}

impl TaskGroup {
    pub fn all() -> &'static [TaskGroup] {
        &[
            TaskGroup::MyAction,
            TaskGroup::Waiting,
            TaskGroup::Backlog,
            TaskGroup::Done,
            TaskGroup::Snoozed,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            TaskGroup::MyAction => "My Action",
            TaskGroup::Waiting => "Waiting",
            TaskGroup::Backlog => "Backlog",
            TaskGroup::Done => "Done",
            TaskGroup::Snoozed => "Snoozed",
        }
    }

    pub fn index(&self) -> usize {
        match self {
            TaskGroup::MyAction => 0,
            TaskGroup::Waiting => 1,
            TaskGroup::Backlog => 2,
            TaskGroup::Done => 3,
            TaskGroup::Snoozed => 4,
        }
    }

    pub fn from_index(idx: usize) -> Option<TaskGroup> {
        match idx {
            0 => Some(TaskGroup::MyAction),
            1 => Some(TaskGroup::Waiting),
            2 => Some(TaskGroup::Backlog),
            3 => Some(TaskGroup::Done),
            4 => Some(TaskGroup::Snoozed),
            _ => None,
        }
    }

    /// The groups a user may map a status onto. `Snoozed` is excluded because it
    /// is derived from the local overlay, never from a ClickUp status.
    pub fn mappable() -> &'static [TaskGroup] {
        &[
            TaskGroup::MyAction,
            TaskGroup::Waiting,
            TaskGroup::Backlog,
            TaskGroup::Done,
        ]
    }

    /// The canonical name written into `config.toml`.
    pub fn config_name(&self) -> &'static str {
        match self {
            TaskGroup::MyAction => "MyAction",
            TaskGroup::Waiting => "Waiting",
            TaskGroup::Backlog => "Backlog",
            TaskGroup::Done => "Done",
            TaskGroup::Snoozed => "Snoozed",
        }
    }

    /// Parse a group name from config, forgivingly: case-insensitive and
    /// ignoring spaces, underscores and hyphens, so `my action`, `my_action`
    /// and `MYACTION` all work.
    ///
    /// `Snoozed` is deliberately rejected — it is overlay-derived, so mapping a
    /// status onto it could never take effect.
    pub fn parse_config_name(raw: &str) -> Result<TaskGroup, GroupParseError> {
        let normalized: String = raw
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '-'))
            .flat_map(|c| c.to_lowercase())
            .collect();
        match normalized.as_str() {
            "myaction" => Ok(TaskGroup::MyAction),
            "waiting" => Ok(TaskGroup::Waiting),
            "backlog" => Ok(TaskGroup::Backlog),
            "done" => Ok(TaskGroup::Done),
            "snoozed" => Err(GroupParseError::SnoozedNotMappable),
            _ => Err(GroupParseError::Unknown),
        }
    }
}

/// Why `TaskGroup::parse_config_name` rejected a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupParseError {
    /// The name matched no group.
    Unknown,
    /// `Snoozed` is derived from the local overlay and cannot be mapped to.
    SnoozedNotMappable,
}

/// Where a task's group assignment came from. Rendered in the `M` overlay and
/// in the preview's "why is this here" line, so it must be cached alongside the
/// group itself — `ui` has no access to the status map and cannot re-derive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupSource {
    /// An explicit `[status_groups]` entry in config.toml.
    UserConfig,
    /// Derived from the ClickUp status `type` field.
    StatusType,
    /// Nothing matched; the task landed in the default group.
    #[default]
    Fallback,
}

impl GroupSource {
    pub fn label(&self) -> &'static str {
        match self {
            GroupSource::UserConfig => "config",
            GroupSource::StatusType => "api default",
            GroupSource::Fallback => "fallback",
        }
    }
}

/// Resolve a status to a group, and record which rule decided it.
///
/// Precedence:
/// 1. an explicit user mapping keyed by lowercased status name;
/// 2. the ClickUp status `type`;
/// 3. `Backlog`.
///
/// `Waiting` has no type-based default on purpose: it is the judgement this app
/// exists to capture, and only the user can make it.
pub fn resolve_group(
    status: &str,
    status_kind: &str,
    user_map: &HashMap<String, TaskGroup>,
) -> (TaskGroup, GroupSource) {
    if let Some(group) = user_map.get(&status.to_lowercase()) {
        return (*group, GroupSource::UserConfig);
    }
    match status_kind {
        "unstarted" | "open" => (TaskGroup::Backlog, GroupSource::StatusType),
        "custom" => (TaskGroup::MyAction, GroupSource::StatusType),
        "done" | "closed" => (TaskGroup::Done, GroupSource::StatusType),
        _ => (TaskGroup::Backlog, GroupSource::Fallback),
    }
}

/// A single field update sent to ClickUp. The enum *is* the discriminator: each
/// variant maps to exactly one JSON key, so no request ever carries two fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteValue {
    Status(String),
    Priority(Option<u8>),
}

impl WriteValue {
    /// Human-readable description of the change, for status messages and undo.
    pub fn describe(&self) -> String {
        match self {
            WriteValue::Status(s) => format!("status to \"{s}\""),
            WriteValue::Priority(Some(p)) => {
                format!("priority to {}", priority_label(Some(*p)).unwrap_or("?"))
            }
            WriteValue::Priority(None) => "priority cleared".to_string(),
        }
    }
}

/// Label for a ClickUp priority id.
pub fn priority_label(priority: Option<u8>) -> Option<&'static str> {
    match priority {
        Some(1) => Some("Urgent"),
        Some(2) => Some("High"),
        Some(3) => Some("Normal"),
        Some(4) => Some("Low"),
        _ => None,
    }
}

/// A task from ClickUp with local overlay data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    /// ClickUp task ID
    pub id: String,
    /// Task name/title
    pub name: String,
    /// ClickUp status
    pub status: String,
    /// List name the task belongs to
    pub list_name: String,
    /// List ID — needed to resolve which statuses are legal for write-back
    #[serde(default)]
    pub list_id: String,
    /// Status colour from the API, e.g. `#1090e0`
    #[serde(default)]
    pub status_color: String,
    /// Status type: open | unstarted | custom | done | closed
    #[serde(default)]
    pub status_kind: String,
    /// Due date (Unix timestamp in ms)
    pub due_date: Option<i64>,
    /// Last update (Unix timestamp in ms)
    #[serde(default)]
    pub date_updated: Option<i64>,
    /// Priority (1=Urgent, 2=High, 3=Normal, 4=Low)
    pub priority: Option<u8>,
    /// URL to open in browser
    pub url: String,
    /// Tags
    #[serde(default)]
    pub tags: Vec<String>,
    /// Task description/content
    #[serde(default)]
    pub description: Option<String>,
    /// Custom task type ID, resolved against `WorkspaceMeta::task_types`
    #[serde(default)]
    pub custom_item_id: Option<u32>,
    /// Custom task ID (e.g., "PROJ-123")
    #[serde(default)]
    pub custom_id: Option<String>,
    /// Parent task ID (if this is a subtask)
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Root of this task's subtask tree, per the API
    #[serde(default)]
    pub top_level_parent: Option<String>,
    /// Assignee user IDs
    #[serde(default)]
    pub assignee_ids: Vec<u64>,
    /// Assignee usernames, parallel to `assignee_ids`
    #[serde(default)]
    pub assignee_names: Vec<String>,
    /// Cached group resolution. Skipped on the wire, so anything that
    /// introduces or replaces a `Task` must call `App::recompute_groups`
    /// or the task silently falls into `Backlog`.
    #[serde(skip)]
    pub(crate) resolved: Option<(TaskGroup, GroupSource)>,
}

impl Task {
    /// The resolved group. A field read — resolution happens once per refresh.
    pub fn group(&self) -> TaskGroup {
        self.resolved.map(|(g, _)| g).unwrap_or(TaskGroup::Backlog)
    }

    /// Why this task is in its group.
    pub fn group_source(&self) -> GroupSource {
        self.resolved
            .map(|(_, s)| s)
            .unwrap_or(GroupSource::Fallback)
    }

    /// Resolve and cache this task's group.
    pub fn resolve(&mut self, user_map: &HashMap<String, TaskGroup>) {
        self.resolved = Some(resolve_group(&self.status, &self.status_kind, user_map));
    }

    /// Get priority label
    pub fn priority_label(&self) -> Option<&'static str> {
        priority_label(self.priority)
    }

    /// Check if a user is assigned to this task
    pub fn is_assigned_to(&self, user_id: u64) -> bool {
        self.assignee_ids.contains(&user_id)
    }
}

/// What the workspace itself says about a status, harvested from task payloads.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StatusMeta {
    /// Original casing, for display.
    pub name: String,
    /// Hex colour from the API, e.g. `#1090e0`.
    pub color: String,
    /// open | unstarted | custom | done | closed
    pub kind: String,
}

/// Workspace-derived metadata: task types and statuses as this workspace
/// actually defines them, rather than as the app guesses.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceMeta {
    /// Custom task type id -> name, from `GET /team/{id}/custom_item`.
    #[serde(default)]
    pub task_types: HashMap<u32, String>,
    /// Lowercased status name -> metadata, harvested from task payloads.
    #[serde(default)]
    pub statuses: HashMap<String, StatusMeta>,
    /// Parsed, legibility-corrected colours. Rebuilt after each refresh so the
    /// hex is never reparsed per row per frame.
    #[serde(skip)]
    pub status_colors: HashMap<String, Color>,
}

impl WorkspaceMeta {
    /// Label for a task type id. Returns `None` for an unknown id so the cell
    /// renders blank — never the misleading string "Custom".
    pub fn type_label(&self, id: Option<u32>) -> Option<&str> {
        self.task_types.get(&id?).map(String::as_str)
    }

    /// Metadata for a status, by any casing.
    pub fn status(&self, status: &str) -> Option<&StatusMeta> {
        self.statuses.get(&status.to_lowercase())
    }

    /// Record the status carried by a task payload.
    pub fn observe_status(&mut self, name: &str, color: &str, kind: &str) {
        self.statuses
            .entry(name.to_lowercase())
            .or_insert_with(|| StatusMeta {
                name: name.to_string(),
                color: color.to_string(),
                kind: kind.to_string(),
            });
    }

    /// Resolved colour for a status, legibility-corrected. Falls back to
    /// normal text colour — an unknown status must not look de-emphasised.
    pub fn status_color(&self, status: &str) -> Color {
        self.status_colors
            .get(status)
            .or_else(|| self.status_colors.get(&status.to_lowercase()))
            .copied()
            .unwrap_or(crate::theme::FG)
    }

    /// Parse every status hex once. `status_colors` is `#[serde(skip)]`, so
    /// this must run after a fetch AND after loading the cache from disk, or
    /// every status renders in the fallback colour.
    pub fn rebuild_status_colors(&mut self) {
        let mut colors = HashMap::with_capacity(self.statuses.len().saturating_mul(2));
        for (lowercase, meta) in &self.statuses {
            let Some(color) =
                crate::theme::color_from_hex(&meta.color).map(crate::theme::ensure_legible)
            else {
                continue;
            };
            colors.insert(lowercase.clone(), color);
            if meta.name != *lowercase {
                colors.insert(meta.name.clone(), color);
            }
        }
        self.status_colors = colors;
    }
}

/// Local task overlay data (persisted separately from ClickUp data)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskOverlay {
    /// Whether task is pinned
    #[serde(default)]
    pub pinned: bool,
    /// Snoozed until this date
    pub snoozed_until: Option<DateTime<Utc>>,
}

/// Local state for all tasks
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LocalState {
    /// Overlay data keyed by task ID
    #[serde(default)]
    pub overlays: HashMap<String, TaskOverlay>,
    /// Last refresh timestamp
    pub last_refresh: Option<DateTime<Utc>>,
}

impl LocalState {
    /// Get overlay for a task, or default
    pub fn get_overlay(&self, task_id: &str) -> TaskOverlay {
        self.overlays.get(task_id).cloned().unwrap_or_default()
    }

    /// Toggle pin for a task
    pub fn toggle_pin(&mut self, task_id: &str) {
        let overlay = self.overlays.entry(task_id.to_string()).or_default();
        overlay.pinned = !overlay.pinned;
    }

    /// Snooze a task until a date
    pub fn snooze(&mut self, task_id: &str, until: DateTime<Utc>) {
        let overlay = self.overlays.entry(task_id.to_string()).or_default();
        overlay.snoozed_until = Some(until);
    }

    /// Unsnooze a task
    pub fn unsnooze(&mut self, task_id: &str) {
        if let Some(overlay) = self.overlays.get_mut(task_id) {
            overlay.snoozed_until = None;
        }
    }

    /// Check if a task is pinned
    pub fn is_pinned(&self, task_id: &str) -> bool {
        self.overlays
            .get(task_id)
            .map(|o| o.pinned)
            .unwrap_or(false)
    }

    /// Whether a task is currently snoozed.
    #[allow(dead_code)] // Phase 3 build_all_groups consumes this.
    pub fn is_snoozed(&self, task_id: &str, now: DateTime<Utc>) -> bool {
        self.overlays
            .get(task_id)
            .and_then(|o| o.snoozed_until)
            .map(|u| u > now)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_color_cache_has_exact_and_case_insensitive_paths() {
        let mut meta = WorkspaceMeta::default();
        meta.observe_status("In Progress", "#ff0000", "custom");
        meta.rebuild_status_colors();

        assert!(meta.status_colors.contains_key("In Progress"));
        assert!(meta.status_colors.contains_key("in progress"));
        assert_eq!(
            meta.status_color("In Progress"),
            meta.status_color("IN PROGRESS")
        );
    }

    /// The three-step precedence is the whole grouping contract: a user
    /// override wins, then the API's status type, then Backlog.
    #[test]
    fn resolve_group_precedence_is_config_then_kind_then_fallback() {
        let mut user_map = HashMap::new();
        user_map.insert("in testing".to_string(), TaskGroup::Waiting);

        // Config beats the status type, even when the type has an opinion.
        assert_eq!(
            resolve_group("In Testing", "custom", &user_map),
            (TaskGroup::Waiting, GroupSource::UserConfig),
            "the override key is matched case-insensitively"
        );

        // The status type beats the fallback.
        for (kind, want) in [
            ("unstarted", TaskGroup::Backlog),
            ("open", TaskGroup::Backlog),
            ("custom", TaskGroup::MyAction),
            ("done", TaskGroup::Done),
            ("closed", TaskGroup::Done),
        ] {
            assert_eq!(
                resolve_group("anything", kind, &user_map),
                (want, GroupSource::StatusType),
                "status kind {kind:?}"
            );
        }

        // An unknown or absent kind is Backlog, and says so.
        for kind in ["", "no-such-kind"] {
            assert_eq!(
                resolve_group("anything", kind, &user_map),
                (TaskGroup::Backlog, GroupSource::Fallback),
                "status kind {kind:?}"
            );
        }
    }
}

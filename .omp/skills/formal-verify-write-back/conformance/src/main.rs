//! Replays the steps of ../../model/WriteBack.tla on the real `App`.
//!
//! The product files are compiled in unchanged through `#[path]`. Each `CONFORMS` line is
//! one thing a model action says, confirmed on the code; a `DIVERGES` line means the model
//! no longer describes the code. Each `REPRODUCED` line is a recorded finding's path
//! through the model, replayed on the code. SKILL.md says how to read them.
#![allow(dead_code)]

#[path = "../../../../../src/api.rs"]
mod api;
#[path = "../../../../../src/app.rs"]
mod app;
#[path = "../../../../../src/config.rs"]
mod config;
#[path = "../../../../../src/models.rs"]
mod models;
#[path = "../../../../../src/theme.rs"]
mod theme;
#[path = "../../../../../src/view.rs"]
mod view;

use std::collections::BTreeMap;

use api::{ApiError, CustomItemsOutcome, FetchOutcome, ListStatus};
use app::{App, AppCommand, PickerValue, WriteKind};
use config::Config;
use models::{Task, WriteValue};

const LIST: &str = "1";
const STATUSES: [&str; 3] = ["alpha", "beta", "gamma"];

/// ClickUp as the model sees it (`server`): the stored status of each task.
type ClickUp = BTreeMap<&'static str, &'static str>;

fn task(id: &str, status: &str) -> Task {
    Task {
        id: id.to_string(),
        name: id.to_string(),
        status: status.to_string(),
        list_name: "List".to_string(),
        list_id: LIST.to_string(),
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
        resolved: None,
    }
}

/// Model step FetchRead for every task: what a refresh task holds after reading ClickUp.
fn read_all(clickup: &ClickUp) -> FetchOutcome {
    FetchOutcome {
        tasks: clickup.iter().map(|(id, status)| task(id, status)).collect(),
        custom_items: CustomItemsOutcome::Failed,
        warnings: Vec::new(),
    }
}

/// The model's `local[t]`.
fn shown(app: &App, id: &str) -> String {
    app.tasks.iter().find(|t| t.id == id).map_or("<not loaded>".to_string(), |t| t.status.clone())
}

/// The model's Init: the list shows what ClickUp stores and nothing is in flight.
fn loaded(clickup: &ClickUp) -> App {
    let mut app = App::new(&Config::default(), false);
    let statuses = STATUSES.iter().map(|s| ListStatus { status: s.to_string(), color: String::new() });
    app.status_cache.insert(LIST.to_string(), statuses.collect());
    app.apply_fetch(read_all(clickup));
    app
}

fn select(app: &mut App, id: &str) -> Option<()> {
    app.ensure_view();
    app.selected_index = app.rows().iter().position(|row| app.row_task(row).id == id)?;
    Some(())
}

/// Model step UserChange(t, v) by status: select the task, press c, highlight the status,
/// press Enter. None = the app refused or sent nothing.
fn user_change(app: &mut App, id: &str, status: &str) -> Option<AppCommand> {
    select(app, id)?;
    let _ = app.open_status_picker();
    let wanted = PickerValue::Status(status.to_string());
    let picker = app.picker.as_mut()?;
    picker.selected = picker.rows.iter().position(|row| row.value == wanted)?;
    app.confirm_picker()
}

fn put(id: &str, status: &str) -> Option<AppCommand> {
    Some(AppCommand::Write { task_id: id.to_string(), value: WriteValue::Status(status.to_string()) })
}

fn undo_slot(app: &App) -> Option<(String, WriteValue)> {
    app.undo.as_ref().map(|entry| (entry.task_id.clone(), entry.value.clone()))
}

fn restores(id: &str, status: &str) -> Option<(String, WriteValue)> {
    Some((id.to_string(), WriteValue::Status(status.to_string())))
}

/// Every statement a model action makes about `local`, `pending`, `undo` and the PUT it
/// sends, checked on the code. Returns how many diverge.
fn conformance() -> usize {
    let mut diverged = 0;
    let mut says = |action: &str, statement: &str, holds: bool| {
        println!("{} {action}: {statement}", if holds { "CONFORMS" } else { "DIVERGES" });
        diverged += usize::from(!holds);
    };

    let mut clickup = ClickUp::from([("a", "alpha"), ("b", "beta")]);
    let mut app = loaded(&clickup);

    let sent = user_change(&mut app, "a", "beta");
    says("StartWrite", "one PUT is sent, for the chosen task and value", sent == put("a", "beta"));
    says("StartWrite", "the list shows the value at once", shown(&app, "a") == "beta");
    let pending = app.pending_write.as_ref();
    says(
        "StartWrite",
        "pending_write holds the value, the pre-keypress value and kind User",
        pending.is_some_and(|p| {
            p.value == WriteValue::Status("beta".to_string())
                && p.previous.status == "alpha"
                && p.kind == WriteKind::User
        }),
    );
    let refused = user_change(&mut app, "b", "gamma");
    says(
        "StartWrite",
        "a change is refused while a write is pending",
        refused.is_none() && shown(&app, "b") == "beta",
    );

    clickup.insert("a", "beta");
    app.write_succeeded("a", task("a", "beta"));
    says("UpdateDone", "pending_write is cleared", app.pending_write.is_none());
    says("UpdateDone", "the list shows the PUT response", shown(&app, "a") == "beta");
    says(
        "UpdateDone",
        "a User write arms undo with its task and pre-keypress value",
        undo_slot(&app) == restores("a", "alpha"),
    );

    let sent = user_change(&mut app, "b", "gamma");
    says("StartWrite", "a change leaves the undo slot alone", sent == put("b", "gamma") && undo_slot(&app) == restores("a", "alpha"));
    let refused = app.request_undo();
    says(
        "UserUndo",
        "undo is refused while a write is pending, and keeps its slot",
        refused.is_none() && undo_slot(&app) == restores("a", "alpha"),
    );

    app.write_failed("b", &ApiError::Forbidden);
    says("UpdateFailed", "pending_write is cleared", app.pending_write.is_none());
    says("UpdateFailed", "the list shows the pre-keypress value again", shown(&app, "b") == "beta");
    says("UpdateFailed", "the undo slot is unchanged", undo_slot(&app) == restores("a", "alpha"));

    let sent = app.request_undo();
    says("UserUndo", "one PUT is sent, for the slot's task and value", sent == put("a", "alpha"));
    says("UserUndo", "the slot is emptied", app.undo.is_none());
    says("UserUndo", "the list shows the value at once", shown(&app, "a") == "alpha");
    says(
        "UserUndo",
        "pending_write has kind Undo and the value shown before u",
        app.pending_write.as_ref().is_some_and(|p| p.kind == WriteKind::Undo && p.previous.status == "beta"),
    );

    clickup.insert("a", "alpha");
    app.write_succeeded("a", task("a", "alpha"));
    says(
        "UpdateDone",
        "an Undo write does not arm undo",
        app.undo.is_none() && app.pending_write.is_none(),
    );

    let _ = user_change(&mut app, "a", "beta");
    clickup.insert("a", "beta");
    app.write_succeeded("a", task("a", "beta"));
    let _ = user_change(&mut app, "b", "gamma");
    let armed_and_pending = app.undo.is_some() && app.pending_write.is_some();
    app.apply_fetch(read_all(&clickup));
    says(
        "FetchDone",
        "every shown value is replaced by the refresh's, a pending change included",
        armed_and_pending && shown(&app, "a") == "beta" && shown(&app, "b") == "beta",
    );
    says("FetchDone", "the undo slot is emptied", app.undo.is_none());
    says("FetchDone", "pending_write is left alone", app.pending_write.is_some());
    app.write_failed("b", &ApiError::Forbidden);

    // Priority goes through the same start_write, write_succeeded and write_failed.
    let sent = select(&mut app, "a").and_then(|()| {
        app.open_priority_picker();
        app.picker_digit('1')
    });
    let expected = AppCommand::Write { task_id: "a".to_string(), value: WriteValue::Priority(Some(1)) };
    let optimistic = app.tasks.iter().any(|t| t.id == "a" && t.priority == Some(1));
    app.write_failed("a", &ApiError::Forbidden);
    let rolled_back = app.tasks.iter().any(|t| t.id == "a" && t.priority.is_none());
    says(
        "StartWrite",
        "a priority digit takes the same path as a status",
        sent == Some(expected) && optimistic && rolled_back && app.pending_write.is_none(),
    );

    diverged
}

fn replayed(config: &str, app: &App, clickup: &ClickUp, id: &str) {
    let settled = app.pending_write.is_none();
    let (list, stored) = (shown(app, id), clickup[id]);
    let verdict = if settled && list != stored { "REPRODUCED" } else { "NOT-REPRODUCED" };
    println!("{verdict} {config}: nothing in flight, the list shows \"{list}\" for task {id}, ClickUp stores \"{stored}\"");
}

/// The path TLC reports for model/ViewMatchesClickUp.cfg, one call per step.
fn replay_view_matches_clickup() {
    let mut clickup = ClickUp::from([("a", "alpha")]);
    let mut app = loaded(&clickup);
    let _ = user_change(&mut app, "a", "beta"); // UserChange: the PUT is on its way
    let reading = read_all(&clickup); //            UserRefresh, RefreshReadsTask: ClickUp still stores alpha
    clickup.insert("a", "beta"); //                 ClickUpStoresValue
    app.write_succeeded("a", task("a", "beta")); // WriteAcknowledged
    app.apply_fetch(reading); //                    RefreshResultHandled: its generation is current
    replayed("ViewMatchesClickUp", &app, &clickup, "a");
}

/// The path TLC reports for model/ViewMatchesAfterLostAck.cfg.
fn replay_view_matches_after_lost_ack() {
    let mut clickup = ClickUp::from([("a", "alpha")]);
    let mut app = loaded(&clickup);
    let _ = user_change(&mut app, "a", "beta"); // UserChange
    clickup.insert("a", "beta"); //                 ClickUpStoresValue
    let lost = ApiError::Network("the response never arrived".to_string());
    app.write_failed("a", &lost); //                WriteReportedFailed
    replayed("ViewMatchesAfterLostAck", &app, &clickup, "a");
}

fn main() {
    // No step here saves a file, but `App` can: keep its config directory away from the user's.
    let home = std::env::temp_dir().join("clickup-tui-write-back-conformance-home");
    std::fs::create_dir_all(&home).expect("create sandbox HOME");
    std::env::set_var("HOME", &home);
    let config_dir = Config::config_dir().expect("config dir");
    assert!(config_dir.starts_with(&home), "refusing to run: {} is outside the sandbox", config_dir.display());

    let diverged = conformance();
    replay_view_matches_clickup();
    replay_view_matches_after_lost_ack();
    std::process::exit(i32::from(diverged > 0));
}

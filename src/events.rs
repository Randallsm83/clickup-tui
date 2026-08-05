//! Message types and task spawners for the non-blocking event loop.
//!
//! `api.rs` stays HTTP-only and never mentions `AppEvent`, so it remains
//! unit-testable without a channel. Everything that bridges the network to the
//! UI lives here.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use crate::api::{ApiError, ClickUpClient, FetchOutcome, ListStatus};
use crate::models::{Task, WriteValue};

/// Everything the event loop can be woken by.
pub enum AppEvent {
    Input(crossterm::event::Event),
    /// The input thread hit a terminal read error. Surfaced rather than
    /// swallowed, because it usually means the terminal is going away.
    InputError(String),
    Fetch(FetchEvent),
    /// A lazy status lookup for the open picker.
    Statuses(StatusesEvent),
    Update(UpdateEvent),
}

pub enum FetchEvent {
    Progress {
        generation: u64,
        message: String,
    },
    Done {
        generation: u64,
        outcome: Box<FetchOutcome>,
        /// Present only when this fetch re-authenticated. `RunCtx` must adopt
        /// it, or every later write keeps using the client with the stale token.
        client: Option<Arc<ClickUpClient>>,
    },
    Failed {
        generation: u64,
        /// The typed error, not a string: the loop needs to tell 401 apart from
        /// a transport failure to decide whether to set `auth_failed`.
        error: ApiError,
    },
}

pub enum StatusesEvent {
    Done {
        list_id: String,
        statuses: Vec<ListStatus>,
    },
    Failed {
        list_id: String,
        error: ApiError,
    },
}

pub enum UpdateEvent {
    Done { task_id: String, task: Box<Task> },
    Failed { task_id: String, error: ApiError },
}

/// Read keys on a detached OS thread and forward them.
///
/// A plain thread rather than `spawn_blocking`: a blocking task parked in
/// `event::read()` would stall runtime shutdown at process exit.
pub fn spawn_input_reader(tx: UnboundedSender<AppEvent>) {
    std::thread::spawn(move || loop {
        match crossterm::event::read() {
            Ok(event) => {
                // A send error means the receiver is gone, i.e. we are quitting.
                if tx.send(AppEvent::Input(event)).is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(AppEvent::InputError(e.to_string()));
                break;
            }
        }
    });
}

/// Fetch every task, optionally re-resolving the API token first.
///
/// `reauth` carries the *unresolved* token reference (e.g. `op://…`). When set,
/// the task re-runs the secret resolver and rebuilds the client before
/// fetching, then hands the new client back on `Done` for `RunCtx` to adopt.
/// The resolver shells out to `op read`, which can block for a minute waiting
/// on a biometric prompt, so it runs here — never on the event loop.
pub fn spawn_fetch(
    client: Arc<ClickUpClient>,
    reauth: Option<String>,
    user_id: Arc<str>,
    generation: u64,
    tx: UnboundedSender<AppEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut rebuilt: Option<Arc<ClickUpClient>> = None;
        let mut active = client;

        if let Some(token_ref) = reauth {
            let _ = tx.send(AppEvent::Fetch(FetchEvent::Progress {
                generation,
                message: "Re-resolving API token...".to_string(),
            }));

            let carried_team = active.cached_team_id().unwrap_or_default().to_string();
            // `resolve_secret` is a blocking subprocess call.
            let resolved =
                tokio::task::spawn_blocking(move || crate::config::resolve_secret(&token_ref))
                    .await;

            match resolved {
                Ok(Ok(token)) => match ClickUpClient::new(&token, &carried_team) {
                    Ok(fresh) => {
                        let fresh = Arc::new(fresh);
                        rebuilt = Some(Arc::clone(&fresh));
                        active = fresh;
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Fetch(FetchEvent::Failed {
                            generation,
                            error: e,
                        }));
                        return;
                    }
                },
                Ok(Err(e)) => {
                    let _ = tx.send(AppEvent::Fetch(FetchEvent::Failed {
                        generation,
                        error: ApiError::Network(format!("Could not re-read the API token: {e}")),
                    }));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Fetch(FetchEvent::Failed {
                        generation,
                        error: ApiError::Network(format!("Token resolver panicked: {e}")),
                    }));
                    return;
                }
            }
        }

        let progress_tx = tx.clone();
        let progress = move |message: String| {
            let _ = progress_tx.send(AppEvent::Fetch(FetchEvent::Progress {
                generation,
                message,
            }));
        };

        let result = active.fetch_all(&user_id, &progress).await;
        let _ = match result {
            Ok(outcome) => tx.send(AppEvent::Fetch(FetchEvent::Done {
                generation,
                outcome: Box::new(outcome),
                client: rebuilt,
            })),
            Err(error) => tx.send(AppEvent::Fetch(FetchEvent::Failed { generation, error })),
        };
    })
}

/// Load the legal statuses for one list, for the status picker.
///
/// Not generation-guarded: the picker itself rejects a result whose target no
/// longer matches, and the cache entry is useful either way.
pub async fn spawn_statuses(
    client: Arc<ClickUpClient>,
    list_id: String,
    tx: UnboundedSender<AppEvent>,
) {
    let _ = match client.fetch_list_statuses(&list_id).await {
        Ok(statuses) => tx.send(AppEvent::Statuses(StatusesEvent::Done {
            list_id,
            statuses,
        })),
        Err(error) => tx.send(AppEvent::Statuses(StatusesEvent::Failed { list_id, error })),
    };
}

/// Send one field update. Writes are deliberately not generation-guarded: a
/// refresh must never discard an acknowledgement for a change the user made.
pub async fn spawn_update(
    client: Arc<ClickUpClient>,
    task_id: String,
    value: WriteValue,
    tx: UnboundedSender<AppEvent>,
) {
    let _ = match client.update_task(&task_id, &value).await {
        Ok(task) => tx.send(AppEvent::Update(UpdateEvent::Done {
            task_id,
            task: Box::new(task),
        })),
        Err(error) => tx.send(AppEvent::Update(UpdateEvent::Failed { task_id, error })),
    };
}

//! ClickUp API client.
//!
//! This module is HTTP-only: it knows nothing about the event loop, channels or
//! `AppEvent`. Progress is reported through a caller-supplied callback so the
//! client stays unit-testable without a channel.

use crate::models::{Task, WriteValue};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{Client, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::JoinSet;

const CLICKUP_API_BASE: &str = "https://api.clickup.com/api/v2";

/// Attempts after the first one, for transport errors and 5xx/429.
const MAX_RETRIES: u32 = 2;
/// Separate budget for honouring documented 429 reset windows.
const MAX_RATE_LIMIT_WAITS: u32 = 3;
/// Fixed backoff, no jitter: a single user cannot stampede.
const BACKOFF_MS: [u64; 2] = [500, 1500];
/// Hard cap on task pages (100 tasks each). Hitting it is a warning, not an error.
const MAX_PAGES: u32 = 20;
/// In-flight parent-task backfill requests.
const PARENT_FETCH_CONCURRENCY: usize = 6;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Progress sink. `Send + Sync` so a caller can forward into a channel.
type Progress<'a> = Option<&'a (dyn Fn(String) + Send + Sync)>;

/// Every way a ClickUp request can fail. One type, so no callsite invents its
/// own error string.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ApiError {
    #[error("Network error: {0}")]
    Network(String),
    #[error("Not authorized (401) - check api_token in config.toml")]
    Unauthorized,
    #[error("Permission denied (403) - your token cannot edit this task")]
    Forbidden,
    #[error("Task not found (404) - it may have been deleted or moved. Press r to refresh.")]
    NotFound,
    #[error("Rate limited (429) - try again in a moment")]
    RateLimited,
    #[error("ClickUp error ({code}): {message}")]
    Api { code: u16, message: String },
    #[error("Malformed response from ClickUp: {0}")]
    Decode(String),
}

/// Char-boundary-safe truncation of an error body.
fn body_snippet(body: &str) -> String {
    body.chars().take(300).collect()
}

/// The authenticated user, from `GET /user`.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthUser {
    pub id: u64,
    #[serde(default)]
    pub username: String,
}

/// A workspace ("team"), from `GET /team`.
#[derive(Debug, Clone, Deserialize)]
pub struct Workspace {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// A workspace-defined task type, from `GET /team/{id}/custom_item`.
///
/// The endpoint omits the built-in default type id `0` ("Task"); the caller
/// inserts that itself when building `WorkspaceMeta`.
#[derive(Debug, Clone, Deserialize)]
pub struct CustomItem {
    pub id: u32,
    #[serde(default)]
    pub name: String,
}

/// Whether task-type metadata was authoritatively returned. An empty successful
/// response replaces the cache; a failed request preserves it.
#[derive(Debug, Clone, Default)]
pub enum CustomItemsOutcome {
    Success(Vec<CustomItem>),
    #[default]
    Failed,
}

/// A status legal for a given list, from `GET /list/{id}`.
#[derive(Debug, Clone, Deserialize)]
pub struct ListStatus {
    pub status: String,
    #[serde(default)]
    pub color: String,
}

/// Everything one refresh produces. Warnings are non-fatal degradations the UI
/// surfaces without failing the fetch.
#[derive(Debug, Clone, Default)]
pub struct FetchOutcome {
    pub tasks: Vec<Task>,
    pub custom_items: CustomItemsOutcome,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TasksResponse {
    #[serde(default)]
    tasks: Vec<ClickUpTask>,
    /// Only knowable after the page returns, which is why paging is sequential.
    #[serde(default)]
    last_page: bool,
}

#[derive(Debug, Deserialize)]
struct TeamsResponse {
    #[serde(default)]
    teams: Vec<Workspace>,
}

#[derive(Debug, Deserialize)]
struct UserResponse {
    user: AuthUser,
}

#[derive(Debug, Deserialize)]
struct CustomItemsResponse {
    #[serde(default)]
    custom_items: Vec<CustomItem>,
}

#[derive(Debug, Deserialize)]
struct ListResponse {
    #[serde(default)]
    statuses: Vec<ListStatus>,
}

#[derive(Debug, Deserialize)]
struct ClickUpTask {
    id: String,
    name: String,
    status: ClickUpStatus,
    list: ClickUpList,
    /// Epoch milliseconds, as a string.
    due_date: Option<String>,
    /// Epoch milliseconds, as a string.
    date_updated: Option<String>,
    priority: Option<ClickUpPriority>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    tags: Vec<ClickUpTag>,
    text_content: Option<String>,
    custom_item_id: Option<u32>,
    custom_id: Option<String>,
    parent: Option<String>,
    top_level_parent: Option<String>,
    #[serde(default)]
    assignees: Vec<ClickUpAssignee>,
}

#[derive(Debug, Deserialize)]
struct ClickUpStatus {
    #[serde(default)]
    status: String,
    #[serde(default)]
    color: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct ClickUpList {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct ClickUpPriority {
    id: String,
}

#[derive(Debug, Deserialize)]
struct ClickUpTag {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ClickUpAssignee {
    id: u64,
    #[serde(default)]
    username: String,
}

/// Convert a wire task into the app model. Free function so the parent-backfill
/// tasks, which own only a cloned `Client`, can call it too.
///
/// `resolved` is deliberately `None`: group resolution needs the user's status
/// map, so the app re-resolves after every fetch and after every write-back.
fn convert_task(t: ClickUpTask) -> Task {
    let mut assignee_ids = Vec::with_capacity(t.assignees.len());
    let mut assignee_names = Vec::with_capacity(t.assignees.len());
    for a in t.assignees {
        assignee_ids.push(a.id);
        assignee_names.push(a.username);
    }
    Task {
        id: t.id,
        name: t.name,
        status: t.status.status,
        list_name: t.list.name,
        list_id: t.list.id,
        status_color: t.status.color,
        status_kind: t.status.kind,
        due_date: t.due_date.and_then(|s| s.parse::<i64>().ok()),
        date_updated: t.date_updated.and_then(|s| s.parse::<i64>().ok()),
        priority: t.priority.and_then(|p| p.id.parse::<u8>().ok()),
        url: t.url,
        tags: t.tags.into_iter().map(|tag| tag.name).collect(),
        description: t.text_content,
        custom_item_id: t.custom_item_id,
        custom_id: t.custom_id,
        parent_id: t.parent,
        top_level_parent: t.top_level_parent,
        assignee_ids,
        assignee_names,
        resolved: None,
    }
}

// ---------------------------------------------------------------------------
// Rate-limit helpers
// ---------------------------------------------------------------------------

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok()
}

fn backoff(attempt: u32) -> Duration {
    let idx = (attempt as usize).min(BACKOFF_MS.len() - 1);
    Duration::from_millis(BACKOFF_MS[idx])
}

/// Backoff expressed in whole seconds, rounded up, for the 429 fallback.
fn backoff_secs(attempt: u32) -> u64 {
    let idx = (attempt as usize).min(BACKOFF_MS.len() - 1);
    BACKOFF_MS[idx].div_ceil(1000).clamp(1, 60)
}

/// How long to wait before retrying a 429, in precedence order:
/// `retry-after` (relative, immune to clock skew) -> `x-ratelimit-reset`
/// (absolute unix seconds) -> fixed backoff. Clamped to 1..=60s.
fn rate_limit_wait_secs(headers: &HeaderMap, attempt: u32) -> u64 {
    if let Some(secs) = header_u64(headers, "retry-after") {
        return secs.clamp(1, 60);
    }
    if let Some(reset) = header_u64(headers, "x-ratelimit-reset") {
        let now = now_unix();
        if reset > now {
            return (reset - now).clamp(1, 60);
        }
    }
    backoff_secs(attempt)
}

/// After a success, if the remaining budget is nearly gone, how long to pause
/// before letting the next request out.
fn proactive_throttle_secs(headers: &HeaderMap) -> Option<u64> {
    let remaining = header_u64(headers, "x-ratelimit-remaining")?;
    if remaining > 2 {
        return None;
    }
    let reset = header_u64(headers, "x-ratelimit-reset")?;
    let now = now_unix();
    (reset > now).then(|| (reset - now).clamp(1, 60))
}

// ---------------------------------------------------------------------------
// The single request funnel
// ---------------------------------------------------------------------------

/// Send a request, retrying transport errors and 429/500/502/503/504 only, and
/// return the response body text. Every request in this module goes through
/// here, so timeout, retry and rate-limit behaviour cannot diverge.
///
/// Takes `&Client` rather than `&self` so the spawned parent-backfill tasks —
/// which are `'static` and cannot borrow the client struct — use the identical
/// path.
async fn send_with_retry(
    build: impl Fn() -> RequestBuilder,
    progress: Progress<'_>,
) -> Result<String, ApiError> {
    let mut retries: u32 = 0;
    let mut rate_waits: u32 = 0;

    loop {
        let response = match build().send().await {
            Ok(r) => r,
            Err(e) => {
                if retries < MAX_RETRIES {
                    tokio::time::sleep(backoff(retries)).await;
                    retries += 1;
                    continue;
                }
                return Err(ApiError::Network(e.to_string()));
            }
        };

        let status = response.status();
        let code = status.as_u16();

        if status.is_success() {
            let throttle = proactive_throttle_secs(response.headers());
            let body = response
                .text()
                .await
                .map_err(|e| ApiError::Network(e.to_string()))?;
            if let Some(secs) = throttle {
                if let Some(p) = progress {
                    p(format!("Rate limit nearly reached - waiting {secs}s..."));
                }
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
            return Ok(body);
        }

        if code == 429 {
            if rate_waits < MAX_RATE_LIMIT_WAITS {
                let secs = rate_limit_wait_secs(response.headers(), rate_waits);
                if let Some(p) = progress {
                    p(format!("Rate limited by ClickUp - retrying in {secs}s..."));
                }
                rate_waits += 1;
                tokio::time::sleep(Duration::from_secs(secs)).await;
                continue;
            }
            return Err(ApiError::RateLimited);
        }

        if matches!(code, 500 | 502 | 503 | 504) && retries < MAX_RETRIES {
            tokio::time::sleep(backoff(retries)).await;
            retries += 1;
            continue;
        }

        let body = response.text().await.unwrap_or_default();
        return Err(match code {
            401 => ApiError::Unauthorized,
            403 => ApiError::Forbidden,
            404 => ApiError::NotFound,
            _ => ApiError::Api {
                code,
                message: body_snippet(&body),
            },
        });
    }
}

fn decode<T: DeserializeOwned>(body: &str) -> Result<T, ApiError> {
    serde_json::from_str(body).map_err(|e| ApiError::Decode(e.to_string()))
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// ClickUp API client. `Send + Sync`, so it lives in an `Arc` shared across
/// tokio tasks.
pub struct ClickUpClient {
    client: Client,
    team_id: OnceCell<String>,
}

impl ClickUpClient {
    /// Build the client once. The `Authorization` header lives in
    /// `default_headers` and is never set per-request again, so a rotated token
    /// requires a fresh client.
    ///
    /// A non-empty `configured_team_id` pre-seeds the team cell, so `GET /team`
    /// is never issued.
    pub fn new(api_token: &str, configured_team_id: &str) -> Result<Self, ApiError> {
        let mut auth = HeaderValue::from_str(api_token).map_err(|_| ApiError::Unauthorized)?;
        auth.set_sensitive(true);

        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);

        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("clickup-tui/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .build()
            .map_err(|e| ApiError::Network(e.to_string()))?;

        let team_id = OnceCell::new();
        if !configured_team_id.trim().is_empty() {
            let _ = team_id.set(configured_team_id.trim().to_string());
        }

        Ok(Self { client, team_id })
    }

    async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, ApiError> {
        self.get_json_with_progress(url, None).await
    }

    async fn get_json_with_progress<T: DeserializeOwned>(
        &self,
        url: &str,
        progress: Progress<'_>,
    ) -> Result<T, ApiError> {
        let body = send_with_retry(|| self.client.get(url), progress).await?;
        decode(&body)
    }

    /// One-field writes go through here, so retry and 429 handling cannot
    /// diverge from the read path.
    async fn put_json<T: DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<T, ApiError> {
        let text = send_with_retry(|| self.client.put(url).json(body), None).await?;
        decode(&text)
    }

    /// The already-resolved team id, if any. Lets a rebuilt client (mid-session
    /// re-auth) skip `GET /team` by carrying the old client's answer over.
    pub fn cached_team_id(&self) -> Option<&str> {
        self.team_id.get().map(String::as_str)
    }

    /// Resolve the workspace id once per client, from the configured value if
    /// there was one, otherwise the first team `GET /team` returns.
    pub async fn resolve_team_id(&self) -> Result<String, ApiError> {
        let id = self
            .team_id
            .get_or_try_init(|| async {
                let url = format!("{CLICKUP_API_BASE}/team");
                let response: TeamsResponse = self.get_json(&url).await?;
                response
                    .teams
                    .into_iter()
                    .next()
                    .map(|t| t.id)
                    .ok_or_else(|| {
                        ApiError::Decode("no workspaces returned by GET /team".to_string())
                    })
            })
            .await?;
        Ok(id.clone())
    }

    /// `GET /user` — also the auth check, since it is the cheapest authenticated
    /// call and returns the user id the app needs.
    pub async fn verify_token(&self) -> Result<AuthUser, ApiError> {
        let url = format!("{CLICKUP_API_BASE}/user");
        let response: UserResponse = self.get_json(&url).await?;
        Ok(response.user)
    }

    /// `GET /team` — every workspace the token can see.
    pub async fn list_workspaces(&self) -> Result<Vec<Workspace>, ApiError> {
        let url = format!("{CLICKUP_API_BASE}/team");
        let response: TeamsResponse = self.get_json(&url).await?;
        Ok(response.teams)
    }

    /// `GET /team/{id}/custom_item` — the workspace's own task types.
    pub async fn fetch_custom_items(&self, team_id: &str) -> Result<Vec<CustomItem>, ApiError> {
        let url = format!("{CLICKUP_API_BASE}/team/{team_id}/custom_item");
        let response: CustomItemsResponse = self.get_json(&url).await?;
        Ok(response.custom_items)
    }

    /// `GET /list/{id}` — the statuses legal for that list.
    pub async fn fetch_list_statuses(&self, list_id: &str) -> Result<Vec<ListStatus>, ApiError> {
        let url = format!("{CLICKUP_API_BASE}/list/{list_id}");
        let response: ListResponse = self.get_json(&url).await?;
        Ok(response.statuses)
    }

    /// `PUT /task/{id}` with exactly one JSON field. The response body is the
    /// full updated task, so no follow-up GET is needed.
    pub async fn update_task(&self, task_id: &str, value: &WriteValue) -> Result<Task, ApiError> {
        let body = match value {
            WriteValue::Status(s) => serde_json::json!({ "status": s }),
            WriteValue::Priority(Some(p)) => serde_json::json!({ "priority": p }),
            WriteValue::Priority(None) => {
                serde_json::json!({ "priority": serde_json::Value::Null })
            }
        };
        let url = format!("{CLICKUP_API_BASE}/task/{task_id}");
        let raw: ClickUpTask = self.put_json(&url, &body).await?;
        Ok(convert_task(raw))
    }

    /// One refresh: resolve the workspace, page every assigned task, backfill
    /// missing parents, then fetch task types.
    pub async fn fetch_all(
        &self,
        user_id: &str,
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> Result<FetchOutcome, ApiError> {
        let team_id = self.resolve_team_id().await?;

        let (mut tasks, mut warnings) = self.fetch_all_tasks(&team_id, user_id, progress).await?;

        let (parents, parent_warnings) = self.backfill_parents(&tasks, progress).await?;
        tasks.extend(parents);
        warnings.extend(parent_warnings);

        // A missing type table degrades to blank type cells; it is never fatal.
        let custom_items = match self.fetch_custom_items(&team_id).await {
            Ok(items) => CustomItemsOutcome::Success(items),
            Err(e) => {
                warnings.push(format!("Could not load task types: {e}"));
                CustomItemsOutcome::Failed
            }
        };

        Ok(FetchOutcome {
            tasks,
            custom_items,
            warnings,
        })
    }

    /// Page `GET /team/{id}/task` until `last_page`, or until `MAX_PAGES`.
    /// Sequential by necessity: `last_page` is only knowable after page N
    /// returns, so speculative parallelism would over-request.
    async fn fetch_all_tasks(
        &self,
        team_id: &str,
        user_id: &str,
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> Result<(Vec<Task>, Vec<String>), ApiError> {
        let url = format!("{CLICKUP_API_BASE}/team/{team_id}/task");
        let mut tasks: Vec<Task> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut page: u32 = 0;

        loop {
            if page == 0 {
                progress("Fetching tasks... page 1".to_string());
            } else {
                progress(format!(
                    "Fetching tasks... page {} ({} loaded)",
                    page + 1,
                    tasks.len()
                ));
            }

            let page_str = page.to_string();
            let query = [
                ("assignees[]", user_id),
                ("include_closed", "true"),
                ("subtasks", "true"),
                ("page", page_str.as_str()),
            ];
            let body =
                send_with_retry(|| self.client.get(&url).query(&query), Some(progress)).await?;
            let response: TasksResponse = decode(&body)?;

            let last_page = response.last_page;
            tasks.extend(response.tasks.into_iter().map(convert_task));

            if last_page {
                break;
            }
            page += 1;
            if page >= MAX_PAGES {
                warnings.push(format!(
                    "Stopped at the {}-page limit ({} tasks); some tasks may be missing.",
                    MAX_PAGES,
                    MAX_PAGES * 100
                ));
                break;
            }
        }

        Ok((tasks, warnings))
    }

    /// Fetch parents referenced by the paged tasks but absent from them, so the
    /// tree can be rendered with real ancestor rows.
    ///
    /// Bounded concurrency via a semaphore rather than chunked batches, so one
    /// slow parent does not head-of-line block the rest. Individual failures are
    /// warnings — except 401/403/429, which doom every later request too.
    async fn backfill_parents(
        &self,
        tasks: &[Task],
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> Result<(Vec<Task>, Vec<String>), ApiError> {
        let existing: HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        let mut missing: Vec<String> = tasks
            .iter()
            .filter_map(|t| t.parent_id.as_deref())
            .filter(|pid| !existing.contains(*pid))
            .map(|pid| pid.to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        if missing.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        // Deterministic order, so warnings and rows do not shuffle per refresh.
        missing.sort_unstable();

        progress(format!("Fetching {} parent task(s)...", missing.len()));

        let permits = Arc::new(Semaphore::new(PARENT_FETCH_CONCURRENCY));
        let mut set: JoinSet<(String, Result<Task, ApiError>)> = JoinSet::new();

        for parent_id in missing {
            let client = self.client.clone();
            let permits = Arc::clone(&permits);
            set.spawn(async move {
                let url = format!("{CLICKUP_API_BASE}/task/{parent_id}");
                // The semaphore is never closed, so acquire only fails if the
                // runtime is tearing down; treat that as a fetch failure.
                let result = match permits.acquire().await {
                    Ok(_permit) => match send_with_retry(|| client.get(&url), None).await {
                        Ok(body) => decode::<ClickUpTask>(&body).map(convert_task),
                        Err(e) => Err(e),
                    },
                    Err(_) => Err(ApiError::Network("request cancelled".to_string())),
                };
                (parent_id, result)
            });
        }

        let mut fetched: Vec<Task> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut fatal: Option<ApiError> = None;

        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((_, Ok(task))) => fetched.push(task),
                Ok((parent_id, Err(e))) => match e {
                    ApiError::Unauthorized | ApiError::Forbidden | ApiError::RateLimited => {
                        set.abort_all();
                        fatal = Some(e);
                    }
                    other => {
                        warnings.push(format!("Could not load parent task {parent_id}: {other}"));
                    }
                },
                Err(join_err) => {
                    if !join_err.is_cancelled() {
                        warnings.push(format!("Parent task fetch failed: {join_err}"));
                    }
                }
            }
        }

        if let Some(e) = fatal {
            return Err(e);
        }

        // Stable output regardless of completion order.
        fetched.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok((fetched, warnings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The client lives in an `Arc` shared across tokio tasks, so this must hold.
    #[test]
    fn client_and_error_are_send_sync() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<ClickUpClient>();
        assert_send_sync::<ApiError>();
        assert_send_sync::<FetchOutcome>();
    }

    #[test]
    fn body_snippet_is_char_boundary_safe() {
        let body = "é".repeat(400);
        let snippet = body_snippet(&body);
        assert_eq!(snippet.chars().count(), 300);
    }

    #[test]
    fn backoff_secs_never_returns_zero() {
        assert_eq!(backoff_secs(0), 1);
        assert_eq!(backoff_secs(1), 2);
        assert_eq!(backoff_secs(99), 2);
    }

    #[test]
    fn retry_after_wins_over_reset() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("7"));
        headers.insert("x-ratelimit-reset", HeaderValue::from_static("0"));
        assert_eq!(rate_limit_wait_secs(&headers, 0), 7);
    }

    #[test]
    fn rate_limit_wait_is_clamped() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("9999"));
        assert_eq!(rate_limit_wait_secs(&headers, 0), 60);
    }

    #[test]
    fn stale_reset_falls_back_to_backoff() {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-reset", HeaderValue::from_static("1"));
        assert_eq!(rate_limit_wait_secs(&headers, 1), 2);
    }

    #[test]
    fn throttle_only_when_budget_nearly_gone() {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("100"));
        assert_eq!(proactive_throttle_secs(&headers), None);

        let reset = (now_unix() + 5).to_string();
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("1"));
        headers.insert(
            "x-ratelimit-reset",
            HeaderValue::from_str(&reset).expect("numeric header"),
        );
        assert!(matches!(proactive_throttle_secs(&headers), Some(1..=6)));
    }

    #[test]
    fn convert_task_keeps_previously_discarded_fields() {
        let raw = r##"{
            "id": "abc",
            "name": "Do the thing",
            "status": { "status": "in progress", "color": "#1090e0", "type": "custom" },
            "list": { "id": "901", "name": "Sprint" },
            "due_date": "1758369194377",
            "date_updated": "1758369194999",
            "priority": { "id": "3" },
            "url": "https://app.clickup.com/t/abc",
            "tags": [{ "name": "infra" }],
            "text_content": "body",
            "custom_item_id": 1009,
            "custom_id": "PROJ-1",
            "parent": "parent1",
            "top_level_parent": "root1",
            "assignees": [{ "id": 82241422, "username": "Randall Miller" }]
        }"##;
        let task = convert_task(decode::<ClickUpTask>(raw).expect("valid task json"));
        assert_eq!(task.list_id, "901");
        assert_eq!(task.status_color, "#1090e0");
        assert_eq!(task.status_kind, "custom");
        assert_eq!(task.due_date, Some(1758369194377));
        assert_eq!(task.date_updated, Some(1758369194999));
        assert_eq!(task.priority, Some(3));
        assert_eq!(task.top_level_parent.as_deref(), Some("root1"));
        assert_eq!(task.assignee_names, vec!["Randall Miller".to_string()]);
        assert!(task.resolved.is_none());
    }

    #[test]
    fn tasks_response_defaults_last_page_false() {
        let response: TasksResponse = decode(r#"{"tasks":[]}"#).expect("valid page json");
        assert!(!response.last_page);
        let response: TasksResponse =
            decode(r#"{"tasks":[],"last_page":true}"#).expect("valid page json");
        assert!(response.last_page);
    }

    #[test]
    fn seeded_team_id_skips_discovery() {
        let client = ClickUpClient::new("pk_test", " 9014072269 ").expect("client builds");
        assert_eq!(client.team_id.get().map(String::as_str), Some("9014072269"));
        let client = ClickUpClient::new("pk_test", "").expect("client builds");
        assert!(client.team_id.get().is_none());
    }
}

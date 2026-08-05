//! Configuration handling for clickup-tui
//!
//! Stores the API token and user settings in XDG-compliant locations.
//!
//! Two rules shape this module:
//!
//! * `Config` is **not** `Serialize`. The resolved secret lives in a private
//!   field, and there is no code path that can write a `Config` back to disk,
//!   so a resolved secret cannot leak into `config.toml`.
//! * Every write goes through `toml_edit`, so user comments, formatting and
//!   unknown keys survive an in-app edit. New files come from a static
//!   template, never from serialization.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::models::{GroupParseError, TaskGroup};

/// Environment variable consulted before `api_token` in config.toml. It may
/// itself hold an `op://` reference.
pub const TOKEN_ENV_VAR: &str = "CLICKUP_API_TOKEN";

/// The TOML table holding status -> group overrides.
const STATUS_GROUPS_TABLE: &str = "status_groups";

/// Raw on-disk shape. Everything is optional and forgiving; the conversion to
/// [`Config`] is where validation and warnings happen, because serde derive
/// cannot express "skip this entry and record why".
#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    api_token: String,
    #[serde(default)]
    user_id: String,
    #[serde(default = "default_auto_refresh")]
    auto_refresh: bool,
    #[serde(default)]
    team_id: String,
    #[serde(default)]
    status_groups: HashMap<String, String>,
}

/// Application configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// The token exactly as written on disk (or in the environment) — possibly
    /// an unresolved `op://vault/item/field` reference. Kept unresolved so a
    /// mid-session re-auth can re-run [`resolve_secret`] on a rotated secret.
    pub api_token: String,
    /// ClickUp user id (numeric). May be empty; the startup preflight resolves
    /// and persists it.
    pub user_id: String,
    /// Auto-refresh on startup.
    pub auto_refresh: bool,
    /// Workspace (team) id. Empty means "discover the first team".
    pub team_id: String,
    /// Status -> group overrides, keyed by bare lowercased status name.
    pub status_groups: HashMap<String, TaskGroup>,
    /// Non-fatal problems found while loading, for the status line to surface.
    pub load_warnings: Vec<String>,
    /// `api_token` after `op://` resolution. Private, and never serialized.
    resolved_token: String,
}

fn default_auto_refresh() -> bool {
    true
}

/// Resolve a config value that may be a 1Password secret reference.
///
/// Values starting with `op://` are read through the 1Password CLI so the
/// secret never has to sit in plaintext on disk. Anything else is used verbatim.
///
/// This shells out and can block for tens of seconds on a Windows Hello prompt,
/// so callers on the event loop must run it off-thread.
pub fn resolve_secret(value: &str) -> Result<String> {
    if !value.starts_with("op://") {
        return Ok(value.to_string());
    }

    let output = Command::new("op")
        .args(["read", "--no-newline", value])
        .output()
        .with_context(|| {
            format!("Failed to run `op read {value}` - is the 1Password CLI installed and on PATH?")
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("`op read {value}` failed: {}", stderr.trim());
    }

    let secret = String::from_utf8(output.stdout)
        .context("1Password returned a non-UTF-8 secret")?
        .trim()
        .to_string();

    if secret.is_empty() {
        anyhow::bail!("1Password returned an empty secret for {value}");
    }

    Ok(secret)
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_token: String::new(),
            user_id: String::new(),
            auto_refresh: true,
            team_id: String::new(),
            status_groups: HashMap::new(),
            load_warnings: Vec::new(),
            resolved_token: String::new(),
        }
    }
}

impl Config {
    /// The config directory (`~/.config/clickup-tui` on all platforms).
    pub fn config_dir() -> Result<PathBuf> {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .context("Could not determine home directory")?;
        Ok(PathBuf::from(home).join(".config").join("clickup-tui"))
    }

    /// The config file path.
    pub fn config_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("config.toml"))
    }

    /// The local state file path (pins, snoozes, etc.).
    pub fn state_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("local_state.json"))
    }

    /// The cached-tasks file path.
    pub fn cache_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("tasks_cache.json"))
    }

    /// The persisted workspace metadata path (task types, statuses, colours).
    /// Persisted so an offline start still renders real labels and colours.
    pub fn workspace_meta_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("workspace_meta.json"))
    }

    /// Parse a config document. Pure: touches neither the environment nor the
    /// 1Password CLI, so it is unit-testable.
    pub(crate) fn from_toml_str(s: &str) -> Result<Self> {
        let raw: RawConfig = toml::from_str(s)?;

        let mut status_groups = HashMap::with_capacity(raw.status_groups.len());
        let mut load_warnings = Vec::new();

        for (status, raw_group) in &raw.status_groups {
            match TaskGroup::parse_config_name(raw_group) {
                Ok(group) => {
                    status_groups.insert(status.to_lowercase(), group);
                }
                Err(GroupParseError::Unknown) => load_warnings.push(format!(
                    "config.toml [{STATUS_GROUPS_TABLE}]: status \"{status}\" has unknown group \"{raw_group}\" - ignored. Allowed: MyAction, Waiting, Backlog, Done."
                )),
                Err(GroupParseError::SnoozedNotMappable) => load_warnings.push(format!(
                    "config.toml [{STATUS_GROUPS_TABLE}]: status \"{status}\" cannot map to \"Snoozed\" - snoozing is local-only. Ignored."
                )),
            }
        }

        Ok(Self {
            api_token: raw.api_token,
            user_id: raw.user_id,
            auto_refresh: raw.auto_refresh,
            team_id: raw.team_id,
            status_groups,
            load_warnings,
            resolved_token: String::new(),
        })
    }

    /// Load a usable config, resolving the token from the environment or disk.
    ///
    /// Precedence: `CLICKUP_API_TOKEN` (trimmed; whitespace-only counts as
    /// unset) beats `api_token` in config.toml. Both pass through the `op://`
    /// resolver, so the environment variable may itself be a reference.
    ///
    /// An empty `user_id` is **not** an error: the startup preflight resolves it
    /// from `GET /user` and persists it.
    pub fn load() -> Result<Self> {
        match Self::classify_startup() {
            Startup::Ready(config) => Ok(*config),
            Startup::NeedsSetup => anyhow::bail!(
                "No API token: set {TOKEN_ENV_VAR} or api_token in {}",
                Self::config_path()?.display()
            ),
            Startup::Broken(e) => Err(e),
        }
    }

    /// Decide what the process should do about the config before it starts.
    pub fn classify_startup() -> Startup {
        match Self::config_path() {
            Ok(path) => classify_startup_at(&path, env_token()),
            Err(e) => Startup::Broken(e),
        }
    }

    /// The resolved API token to send to ClickUp.
    pub fn token(&self) -> &str {
        &self.resolved_token
    }
}

/// The three states the config file can present at startup.
///
/// `NeedsSetup` and `Broken` are deliberately distinct: setup overwrites
/// `config.toml`, so a file that merely failed to parse must never trigger it -
/// it may still hold a token the user can recover by hand.
pub enum Startup {
    /// A usable config, token already resolved.
    Ready(Box<Config>),
    /// No config and no token yet. Run the wizard.
    NeedsSetup,
    /// The file exists but could not be read, parsed, or resolved.
    Broken(anyhow::Error),
}

impl std::fmt::Debug for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(config) => f.debug_tuple("Ready").field(&config.user_id).finish(),
            Self::NeedsSetup => f.write_str("NeedsSetup"),
            Self::Broken(e) => f.debug_tuple("Broken").field(&format!("{e:#}")).finish(),
        }
    }
}

/// [`Config::classify_startup`] against an explicit path and environment token,
/// so the decision is testable without touching `$HOME`.
fn classify_startup_at(path: &Path, env_token: Option<String>) -> Startup {
    let mut config = if path.exists() {
        let content = match fs::read_to_string(path)
            .with_context(|| format!("Failed to read config from {}", path.display()))
        {
            Ok(content) => content,
            Err(e) => return Startup::Broken(e),
        };
        match Config::from_toml_str(&content)
            .with_context(|| format!("Failed to parse config from {}", path.display()))
        {
            Ok(config) => config,
            Err(e) => return Startup::Broken(e),
        }
    } else if env_token.is_some() {
        // A token in the environment is enough to run; the file is optional.
        Config::default()
    } else {
        return Startup::NeedsSetup;
    };

    if let Some(token) = env_token {
        config.api_token = token;
    }
    if config.api_token.is_empty() {
        return Startup::NeedsSetup;
    }

    match resolve_secret(&config.api_token) {
        Ok(token) => {
            config.resolved_token = token;
            Startup::Ready(Box::new(config))
        }
        Err(e) => Startup::Broken(e),
    }
}

/// `CLICKUP_API_TOKEN`, trimmed. Whitespace-only counts as unset.
fn env_token() -> Option<String> {
    let raw = std::env::var(TOKEN_ENV_VAR).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Persist a status -> group override, or remove it when `group` is `None`.
///
/// A free function, not a method: the in-app remap must work without handing a
/// loaded `Config` around, and the document is re-read from disk immediately
/// before the edit so an external editor is not clobbered.
pub fn set_status_group(status: &str, group: Option<TaskGroup>) -> Result<()> {
    set_status_group_at(&Config::config_path()?, status, group)
}

/// Persist the auto-resolved `user_id`.
pub fn set_user_id(user_id: &str) -> Result<()> {
    set_user_id_at(&Config::config_path()?, user_id)
}

fn set_status_group_at(path: &Path, status: &str, group: Option<TaskGroup>) -> Result<()> {
    let mut doc = read_document(path)?;
    let key = status.to_lowercase();

    match group {
        Some(group) => {
            let table = doc
                .entry(STATUS_GROUPS_TABLE)
                .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
                .as_table_mut()
                .with_context(|| {
                    format!(
                        "[{STATUS_GROUPS_TABLE}] in {} is not a table",
                        path.display()
                    )
                })?;
            table[key.as_str()] = toml_edit::value(group.config_name());
        }
        None => {
            // Removing an absent key is a no-op, not an error.
            if let Some(table) = doc
                .get_mut(STATUS_GROUPS_TABLE)
                .and_then(|item| item.as_table_mut())
            {
                table.remove(&key);
            } else {
                return Ok(());
            }
        }
    }

    write_atomic(path, &doc.to_string())
}

fn set_user_id_at(path: &Path, user_id: &str) -> Result<()> {
    let mut doc = read_document(path)?;
    doc["user_id"] = toml_edit::value(user_id);
    write_atomic(path, &doc.to_string())
}

fn read_document(path: &Path) -> Result<toml_edit::DocumentMut> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read config from {}", path.display()))?;
    content
        .parse::<toml_edit::DocumentMut>()
        .with_context(|| format!("Failed to parse config from {}", path.display()))
}

/// Write `content` to `path` atomically: a sibling `.new` file, then a rename,
/// which replaces the target on both Windows and POSIX.
fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create config directory: {}", dir.display()))?;
    }

    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);

    fs::write(&tmp, content)
        .with_context(|| format!("Failed to write config to {}", tmp.display()))?;
    restrict_permissions(&tmp)?;
    fs::rename(&tmp, path).with_context(|| {
        format!(
            "Failed to move {} into place at {}",
            tmp.display(),
            path.display()
        )
    })?;

    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("Failed to restrict permissions on {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<()> {
    // Windows has no std API for ACLs; rely on the inherited directory ACL.
    Ok(())
}

/// Create a fresh config.toml from a static template. Values are quoted as TOML
/// strings; everything else is commented guidance, which is why this is a
/// template rather than a serialization of `Config`.
pub fn write_template(path: &Path, api_token: &str, user_id: &str, team_id: &str) -> Result<()> {
    let content = format!(
        r##"# ClickUp TUI configuration
#
# Get your API token from: ClickUp Settings > Apps > API Token
#
# The token may also come from the environment, which takes precedence over the
# value below:
#
#   export {TOKEN_ENV_VAR}="pk_..."
#
# Either source may hold a 1Password secret reference instead of the literal
# token, resolved at startup with `op read`:
#
#   api_token = "op://Private/DH Clickup/credential"
#
api_token = {api_token}

# Your numeric ClickUp user id. Leave empty and it is detected on first run and
# saved back here.
user_id = {user_id}

# Workspace (team) id. Leave empty to use the first workspace the token can see.
team_id = {team_id}

# Refresh from ClickUp on startup.
auto_refresh = true

# Map ClickUp statuses onto responsibility groups. Anything not listed here is
# grouped from the status's ClickUp type, falling back to Backlog.
#
# Keys are bare lowercase status names and apply across every list; if two lists
# use one word with opposite meanings, pick one.
#
# Allowed groups: MyAction, Waiting, Backlog, Done.
# "Snoozed" is not allowed - snoozing is local-only.
#
# Press `M` in the app to see every status it has seen and how it is grouped,
# and `m` on a task to map its status without editing this file.
[{STATUS_GROUPS_TABLE}]
# "qa testing"  = "Waiting"
# "to validate" = "Waiting"
# "in progress" = "MyAction"
"##,
        api_token = toml_edit::value(api_token).to_string().trim(),
        user_id = toml_edit::value(user_id).to_string().trim(),
        team_id = toml_edit::value(team_id).to_string().trim(),
    );

    write_atomic(path, &content)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch path under the OS temp dir. No `tempfile` dependency.
    fn scratch_path(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "clickup-tui-test-{}-{tag}-{n}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert!(config.api_token.is_empty());
        assert!(config.user_id.is_empty());
        assert!(config.auto_refresh);
        assert!(config.team_id.is_empty());
        assert!(config.status_groups.is_empty());
        assert!(config.load_warnings.is_empty());
        assert!(config.token().is_empty());
    }

    /// The four states `main` must tell apart before it decides whether to run
    /// the wizard, print a diagnosis, or start.
    #[test]
    fn startup_classification_separates_first_run_from_a_broken_file() {
        let missing = scratch_path("startup-missing");
        assert!(matches!(
            classify_startup_at(&missing, None),
            Startup::NeedsSetup
        ));

        // The env token alone is enough: the file is optional.
        match classify_startup_at(&missing, Some("pk_env".to_string())) {
            Startup::Ready(config) => assert_eq!(config.token(), "pk_env"),
            other => panic!("expected Ready, got {other:?}"),
        }

        let template = scratch_path("startup-template");
        write_template(&template, "", "", "").unwrap();
        assert!(
            matches!(classify_startup_at(&template, None), Startup::NeedsSetup),
            "a token-less template is first run, not a broken file"
        );

        let filled = scratch_path("startup-filled");
        write_template(&filled, "pk_disk", "42", "").unwrap();
        match classify_startup_at(&filled, None) {
            Startup::Ready(config) => {
                assert_eq!(config.token(), "pk_disk");
                assert_eq!(config.user_id, "42");
            }
            other => panic!("expected Ready, got {other:?}"),
        }
        match classify_startup_at(&filled, Some("pk_env".to_string())) {
            Startup::Ready(config) => assert_eq!(config.token(), "pk_env", "env wins"),
            other => panic!("expected Ready, got {other:?}"),
        }

        // Never NeedsSetup: setup overwrites, and the file may still hold a
        // recoverable token.
        let broken = scratch_path("startup-broken");
        fs::write(&broken, "api_token = \"pk_disk\"\nthis is not toml").unwrap();
        match classify_startup_at(&broken, None) {
            Startup::Broken(e) => assert!(format!("{e:#}").contains("parse")),
            other => panic!("expected Broken, got {other:?}"),
        }

        for path in [missing, template, filled, broken] {
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn test_literal_token_passes_through() {
        assert_eq!(resolve_secret("pk_12345").unwrap(), "pk_12345");
    }

    #[test]
    fn test_legacy_config_parses_with_defaults() {
        let config = Config::from_toml_str(
            r#"
api_token = "pk_12345"
user_id = "82241422"
auto_refresh = false
"#,
        )
        .unwrap();

        assert_eq!(config.api_token, "pk_12345");
        assert_eq!(config.user_id, "82241422");
        assert!(!config.auto_refresh);
        assert!(config.team_id.is_empty());
        assert!(config.status_groups.is_empty());
        assert!(config.load_warnings.is_empty());
    }

    #[test]
    fn test_empty_user_id_is_not_fatal() {
        let config = Config::from_toml_str("api_token = \"pk_1\"").unwrap();
        assert!(config.user_id.is_empty());
    }

    #[test]
    fn test_invalid_status_group_warns_without_failing() {
        let config = Config::from_toml_str(
            r#"
api_token = "pk_12345"

[status_groups]
"QA Testing" = "Waiting"
"build & test" = "Blocked"
"whenever" = "Snoozed"
"#,
        )
        .unwrap();

        assert_eq!(
            config.status_groups.get("qa testing"),
            Some(&TaskGroup::Waiting)
        );
        assert_eq!(config.status_groups.len(), 1);
        assert_eq!(config.load_warnings.len(), 2);

        let joined = config.load_warnings.join("\n");
        assert!(joined.contains("unknown group \"Blocked\""));
        assert!(joined.contains("Allowed: MyAction, Waiting, Backlog, Done."));
        assert!(joined.contains("cannot map to \"Snoozed\""));
    }

    #[test]
    fn test_forgiving_group_names() {
        let config = Config::from_toml_str(
            r#"
[status_groups]
"a" = "my action"
"b" = "MY_ACTION"
"c" = "back-log"
"#,
        )
        .unwrap();
        assert!(config.load_warnings.is_empty());
        assert_eq!(config.status_groups["a"], TaskGroup::MyAction);
        assert_eq!(config.status_groups["b"], TaskGroup::MyAction);
        assert_eq!(config.status_groups["c"], TaskGroup::Backlog);
    }

    #[test]
    fn test_set_status_group_preserves_comments_and_unknown_keys() {
        let path = scratch_path("roundtrip");
        fs::write(
            &path,
            r#"# my hand-written header comment
api_token = "pk_12345"
some_future_key = "keep me"

[status_groups]
# a comment inside the table
"in progress" = "MyAction"
"#,
        )
        .unwrap();

        set_status_group_at(&path, "Build & Test", Some(TaskGroup::Waiting)).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# my hand-written header comment"));
        assert!(after.contains("# a comment inside the table"));
        assert!(after.contains("some_future_key = \"keep me\""));
        assert!(after.contains("\"build & test\" = \"Waiting\""));
        assert!(after.contains("\"in progress\" = \"MyAction\""));

        // The edit is reloadable and produces the mapping.
        let config = Config::from_toml_str(&after).unwrap();
        assert_eq!(config.status_groups["build & test"], TaskGroup::Waiting);
        assert_eq!(config.status_groups["in progress"], TaskGroup::MyAction);

        // Clearing removes only that key, and is idempotent.
        set_status_group_at(&path, "build & test", None).unwrap();
        set_status_group_at(&path, "build & test", None).unwrap();
        set_status_group_at(&path, "never present", None).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(!after.contains("build & test"));
        assert!(after.contains("# my hand-written header comment"));
        let config = Config::from_toml_str(&after).unwrap();
        assert_eq!(config.status_groups.len(), 1);
        assert_eq!(config.status_groups["in progress"], TaskGroup::MyAction);

        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_set_status_group_creates_table_when_absent() {
        let path = scratch_path("newtable");
        fs::write(&path, "# header\napi_token = \"pk_1\"\n").unwrap();

        set_status_group_at(&path, "Open Question", Some(TaskGroup::Waiting)).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# header"));
        assert!(after.contains("[status_groups]"));
        let config = Config::from_toml_str(&after).unwrap();
        assert_eq!(config.status_groups["open question"], TaskGroup::Waiting);

        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_set_user_id_preserves_the_rest() {
        let path = scratch_path("userid");
        fs::write(
            &path,
            "# keep me\napi_token = \"pk_1\"\nuser_id = \"\"\nteam_id = \"9014072269\"\n",
        )
        .unwrap();

        set_user_id_at(&path, "82241422").unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# keep me"));
        let config = Config::from_toml_str(&after).unwrap();
        assert_eq!(config.user_id, "82241422");
        assert_eq!(config.team_id, "9014072269");

        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_template_is_valid_and_documents_the_knobs() {
        let path = scratch_path("template");
        write_template(
            &path,
            "op://Private/DH Clickup/credential",
            "",
            "9014072269",
        )
        .unwrap();

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains(TOKEN_ENV_VAR));
        assert!(content.contains("op://"));
        assert!(content.contains("[status_groups]"));
        assert!(content.contains("pick one"));

        let config = Config::from_toml_str(&content).unwrap();
        assert_eq!(config.api_token, "op://Private/DH Clickup/credential");
        assert!(config.user_id.is_empty());
        assert_eq!(config.team_id, "9014072269");
        assert!(config.auto_refresh);
        assert!(config.status_groups.is_empty());
        assert!(config.load_warnings.is_empty());

        // The template is itself editable through the toml_edit path.
        set_status_group_at(&path, "QA Testing", Some(TaskGroup::Waiting)).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("pick one"));
        assert_eq!(
            Config::from_toml_str(&after).unwrap().status_groups["qa testing"],
            TaskGroup::Waiting
        );

        fs::remove_file(&path).unwrap();
    }
}

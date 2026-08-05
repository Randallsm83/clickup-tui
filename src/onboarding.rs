//! First-run setup wizard and startup preflight.
//!
//! Two entry points, both running **before** terminal setup so no auth error is
//! ever reported from inside the alternate screen:
//!
//! * [`run_setup`] — the three-step wizard (token, workspace, `config.toml`).
//!   Plain line-oriented stdin/stdout, not a ratatui screen: it must work when
//!   stdin is a pipe, and one code path is testable.
//! * [`preflight`] — the single `GET /user` every online launch issues. It is
//!   the one place a 401 and a network failure are told apart, and it self-heals
//!   a wrong `user_id`.
//!
//! Neither ever exits the process; both hand a decision back to `main`.

use std::fmt;
use std::future::Future;
use std::io::{self, IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use crate::api::{ApiError, AuthUser, ClickUpClient};
use crate::config::{self, Config, TOKEN_ENV_VAR};

/// Attempts allowed per prompt. Bounded so a piped invocation cannot spin.
const ATTEMPTS: usize = 3;

/// Prompt for the API token. `ask_secret`, so it is never echoed.
const TOKEN_PROMPT: &str = "ClickUp API token: ";

/// The sticky banner shown when a cached session opens read-only after a 401.
const REJECTED_BANNER: &str =
    "OFFLINE — token rejected (401). Showing cached tasks. Quit (q) and run: clickup-tui --setup";

/// What the startup `GET /user` decided, consumed by `main` before it builds
/// `App` and `RunCtx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preflight {
    /// Skip all network access for this session.
    pub offline: bool,
    /// The token was rejected, so a refresh must re-resolve it.
    pub auth_failed: bool,
    /// Sticky banner text. `clear_status()` must not clear this.
    pub banner: Option<String>,
}

/// Why setup did not produce a config. `main` maps [`Self::Aborted`] to exit
/// 130 and [`Self::Failed`] to exit 1 after printing the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    /// The user cancelled (Ctrl+C, or Esc/EOF with a cache to fall back on).
    Aborted,
    /// Setup cannot continue; the string is an actionable block for stderr.
    Failed(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aborted => f.write_str("Setup aborted."),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

/// One answer to one prompt. `Escape` is only reachable from the raw-mode
/// secret prompt; a cooked line read can only end in a value or EOF.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    Value(String),
    Escape,
    Eof,
    Abort,
    Io(String),
}

/// The wizard's view of the terminal. Injected so every step is testable with
/// no TTY: the real implementation is [`StdioPrompt`].
trait Prompt {
    /// Whether stdin is a terminal, i.e. whether asking anything can work.
    fn is_tty(&self) -> bool;
    fn print(&mut self, line: &str);
    /// Read one echoed line.
    fn ask_line(&mut self, prompt: &str) -> Answer;
    /// Read one line without echoing it.
    fn ask_secret(&mut self, prompt: &str) -> Answer;
}

/// The three values the wizard resolves, in `config.toml` order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    /// The token exactly as entered, so an `op://` reference stays unresolved.
    api_token: String,
    user_id: String,
    team_id: String,
}

/// Run the interactive wizard, then continue into the normal startup path in
/// the same process by returning the freshly loaded [`Config`].
///
/// `seed_token` is `--token`: a non-interactive seed that still gets validated.
///
/// The written file is owner-only on unix — `config::write_template` chmods
/// 0600 through `write_atomic`, and `rename` preserves the mode. Windows has no
/// std ACL API, so it inherits the config directory's ACL.
pub async fn run_setup(seed_token: Option<String>) -> Result<Config, SetupError> {
    let path = Config::config_path().map_err(|e| SetupError::Failed(format!("{e:#}")))?;
    let cache_exists = Config::cache_path().is_ok_and(|p| p.exists());
    let mut io = StdioPrompt::new();

    let settings = run_wizard(
        &mut io,
        cache_exists,
        seed_token,
        |token: String| async move { ClickUpClient::new(&token, "")?.verify_token().await },
        |token: String| async move { ClickUpClient::new(&token, "")?.list_workspaces().await },
    )
    .await?;

    config::write_template(
        &path,
        &settings.api_token,
        &settings.user_id,
        &settings.team_id,
    )
    .map_err(|e| SetupError::Failed(format!("{e:#}")))?;
    io.print(&format!("Wrote {}", path.display()));

    Config::load().map_err(|e| SetupError::Failed(format!("{e:#}")))
}

/// The wizard proper: pure apart from `io`, `verify` and `workspaces`.
async fn run_wizard<P, VF, VFut, WF, WFut>(
    io: &mut P,
    cache_exists: bool,
    seed_token: Option<String>,
    verify: VF,
    workspaces: WF,
) -> Result<Settings, SetupError>
where
    P: Prompt,
    VF: Fn(String) -> VFut,
    VFut: Future<Output = Result<AuthUser, ApiError>>,
    WF: FnOnce(String) -> WFut,
    WFut: Future<Output = Result<Vec<crate::api::Workspace>, ApiError>>,
{
    io.print("clickup-tui setup");
    io.print("Get an API token from ClickUp: Settings > Apps > API Token.");

    let (api_token, user) = ask_token(io, cache_exists, seed_token, verify).await?;
    let team_id = choose_workspace(io, &api_token, workspaces).await?;

    Ok(Settings {
        api_token,
        user_id: user.id.to_string(),
        team_id,
    })
}

/// Step 1: a token ClickUp accepts, plus the `GET /user` reply it came with.
async fn ask_token<P, VF, VFut>(
    io: &mut P,
    cache_exists: bool,
    seed_token: Option<String>,
    verify: VF,
) -> Result<(String, AuthUser), SetupError>
where
    P: Prompt,
    VF: Fn(String) -> VFut,
    VFut: Future<Output = Result<AuthUser, ApiError>>,
{
    let mut seed = seed_token;

    for _ in 0..ATTEMPTS {
        let candidate = match seed.take() {
            Some(seeded) => seeded,
            None => answer_value(io.ask_secret(TOKEN_PROMPT), io, cache_exists)?,
        };
        let candidate = candidate.trim().to_string();

        if candidate.is_empty() {
            io.print("A token is required.");
            continue;
        }

        match verify(candidate.clone()).await {
            Ok(user) => {
                io.print(&format!(
                    "Token accepted - ClickUp user {} ({})",
                    user.id, user.username
                ));
                return Ok((candidate, user));
            }
            Err(ApiError::Unauthorized) => io.print("ClickUp rejected that token (401)."),
            Err(err) => io.print(&format!("Could not reach ClickUp: {err}")),
        }
    }

    Err(SetupError::Failed(format!(
        "No API token ClickUp accepts after {ATTEMPTS} attempts. Get a token from ClickUp: Settings > Apps > API Token, then run: clickup-tui --setup"
    )))
}

/// Step 2: the workspace whose id goes into `team_id`.
///
/// Zero is a dead end, one needs no question, and many are never auto-picked —
/// guessing would silently show the wrong workspace's tasks forever.
async fn choose_workspace<P, WF, WFut>(
    io: &mut P,
    api_token: &str,
    workspaces: WF,
) -> Result<String, SetupError>
where
    P: Prompt,
    WF: FnOnce(String) -> WFut,
    WFut: Future<Output = Result<Vec<crate::api::Workspace>, ApiError>>,
{
    let found = workspaces(api_token.to_string()).await.map_err(|err| {
        SetupError::Failed(format!(
            "Could not list workspaces: {err}. Run: clickup-tui --setup once ClickUp is reachable."
        ))
    })?;

    match found.as_slice() {
        [] => Err(SetupError::Failed(
            "That token can see no workspaces. Create or join a ClickUp workspace, then run: clickup-tui --setup".to_string(),
        )),
        [only] => {
            io.print(&format!("Workspace: {} ({})", only.name, only.id));
            Ok(only.id.clone())
        }
        many => {
            io.print("Workspaces:");
            for (index, workspace) in many.iter().enumerate() {
                io.print(&format!(
                    "  {}) {} ({})",
                    index + 1,
                    workspace.name,
                    workspace.id
                ));
            }

            if !io.is_tty() {
                return Err(SetupError::Failed(
                    "Cannot choose a workspace: stdin is not a terminal. Re-run setup in a terminal, or set team_id in config.toml to one of the ids above and start clickup-tui normally.".to_string(),
                ));
            }

            let prompt = format!("Workspace [1-{}]: ", many.len());
            for _ in 0..ATTEMPTS {
                // `cache_exists` is false here: a cancel this late still has to
                // leave the user with an actionable message, not a bare abort.
                let answer = answer_value(io.ask_line(&prompt), io, false)?;
                match answer.trim().parse::<usize>() {
                    Ok(choice) if choice >= 1 && choice <= many.len() => {
                        return Ok(many[choice - 1].id.clone())
                    }
                    _ => io.print(&format!("Enter a number between 1 and {}.", many.len())),
                }
            }

            Err(SetupError::Failed(format!(
                "No workspace chosen after {ATTEMPTS} attempts. Set team_id in config.toml to one of the ids above."
            )))
        }
    }
}

/// Unwrap an [`Answer`], turning every non-value into the right exit.
///
/// Esc/EOF with a cache is a plain abort plus a pointer at `--offline`; without
/// one there is nothing to show, so it becomes the manual-configuration block.
fn answer_value<P: Prompt>(
    answer: Answer,
    io: &mut P,
    cache_exists: bool,
) -> Result<String, SetupError> {
    match answer {
        Answer::Value(value) => Ok(value),
        Answer::Abort => Err(SetupError::Aborted),
        Answer::Escape | Answer::Eof => {
            if cache_exists {
                io.print("Setup cancelled. Cached tasks are still readable: clickup-tui --offline");
                Err(SetupError::Aborted)
            } else {
                Err(SetupError::Failed(manual_configuration_message()))
            }
        }
        Answer::Io(err) => Err(SetupError::Failed(format!("Could not read stdin: {err}"))),
    }
}

/// What to do when setup cannot ask anything and there is no cache to show.
fn manual_configuration_message() -> String {
    let path = Config::config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "~/.config/clickup-tui/config.toml".to_string());

    format!(
        "Setup needs a terminal, and stdin ended without a token.

Configure clickup-tui without the wizard, either way:

  1. Put your token in the environment:
       export {TOKEN_ENV_VAR}=\"pk_...\"

  2. Or set api_token (and optionally team_id) in
       {path}

Or seed the wizard non-interactively:

  clickup-tui --token pk_...

Get a token from ClickUp: Settings > Apps > API Token."
    )
}

/// The block `main` prints before exiting 1 when the session is offline and
/// there is no cache to fall back on.
pub fn offline_without_cache_message(auth_failed: bool) -> String {
    if auth_failed {
        format!(
            "ClickUp rejected the API token (401), and there are no cached tasks to show.

Fix the token, then start again:

  clickup-tui --setup     reconfigure interactively
  export {TOKEN_ENV_VAR}=\"pk_...\"   supply the token from the environment

Get a token from ClickUp: Settings > Apps > API Token."
        )
    } else {
        "ClickUp is unreachable, and there are no cached tasks to show.

Check your network connection and start again. Once a session has loaded tasks
at least once, clickup-tui --offline shows them without any network access."
            .to_string()
    }
}

/// The one `GET /user` per online launch: classify 401 vs network failure, and
/// self-heal a wrong `user_id`.
pub async fn preflight(config: &mut Config, cache_exists: bool) -> Preflight {
    let token = config.token().to_string();
    let team_id = config.team_id.clone();
    let mut out = |line: String| println!("{line}");

    preflight_with(
        config,
        cache_exists,
        || async move { ClickUpClient::new(&token, &team_id)?.verify_token().await },
        config::set_user_id,
        &mut out,
    )
    .await
}

/// [`preflight`] with the network call and the disk write injected.
async fn preflight_with<VF, VFut, PF>(
    config: &mut Config,
    cache_exists: bool,
    verify: VF,
    persist: PF,
    out: &mut dyn FnMut(String),
) -> Preflight
where
    VF: FnOnce() -> VFut,
    VFut: Future<Output = Result<AuthUser, ApiError>>,
    PF: FnOnce(&str) -> anyhow::Result<()>,
{
    match verify().await {
        Ok(user) => {
            let detected = user.id.to_string();
            if config.user_id != detected {
                // Memory first: `App` and `RunCtx` are built from this value
                // even if the disk write fails.
                config.user_id = detected.clone();
                match persist(&detected) {
                    Ok(()) => out(format!(
                        "Detected ClickUp user {} ({}) - saved to config.toml",
                        detected, user.username
                    )),
                    Err(err) => out(format!(
                        "Warning: detected ClickUp user {} ({}) but could not save it to config.toml: {err:#}",
                        detected, user.username
                    )),
                }
            }
            Preflight {
                offline: false,
                auth_failed: false,
                banner: None,
            }
        }
        // A rejected token is a standing condition, so it earns a sticky banner
        // — but only when there are cached tasks it can sit above.
        Err(ApiError::Unauthorized) => Preflight {
            offline: true,
            auth_failed: true,
            banner: cache_exists.then(|| REJECTED_BANNER.to_string()),
        },
        // Anything else is transient: offline for this session, no sticky text.
        Err(_) => Preflight {
            offline: true,
            auth_failed: false,
            banner: None,
        },
    }
}

/// Real stdin/stdout. Raw mode is entered only for the secret prompt, and only
/// when stdin is a terminal — a pipe cannot be put in raw mode.
struct StdioPrompt {
    tty: bool,
}

impl StdioPrompt {
    fn new() -> Self {
        Self {
            tty: io::stdin().is_terminal(),
        }
    }
}

impl Prompt for StdioPrompt {
    fn is_tty(&self) -> bool {
        self.tty
    }

    fn print(&mut self, line: &str) {
        println!("{line}");
    }

    fn ask_line(&mut self, prompt: &str) -> Answer {
        if let Err(err) = write_prompt(prompt) {
            return Answer::Io(err.to_string());
        }
        let mut buf = String::new();
        match io::stdin().read_line(&mut buf) {
            Ok(0) => Answer::Eof,
            Ok(_) => Answer::Value(buf.trim_end_matches(['\n', '\r']).to_string()),
            Err(err) => Answer::Io(err.to_string()),
        }
    }

    fn ask_secret(&mut self, prompt: &str) -> Answer {
        if !self.tty {
            return self.ask_line(prompt);
        }
        if let Err(err) = write_prompt(prompt) {
            return Answer::Io(err.to_string());
        }
        match read_secret() {
            Ok(answer) => answer,
            Err(err) => Answer::Io(err.to_string()),
        }
    }
}

fn write_prompt(prompt: &str) -> io::Result<()> {
    let mut out = io::stdout();
    write!(out, "{prompt}")?;
    out.flush()
}

/// Raw mode released by [`RawGuard`] so no `?` can leave the terminal raw.
struct RawGuard;

impl RawGuard {
    fn new() -> io::Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

/// Read a line without echoing it, printing one ASCII `*` per accepted char.
///
/// `*` rather than a bullet: no font or codepage risk on a Windows console.
/// crossterm ships no password helper, and a crate for these forty lines would
/// be a dependency for nothing.
fn read_secret() -> io::Result<Answer> {
    let _guard = RawGuard::new()?;
    let mut out = io::stdout();
    let mut buf = String::new();

    loop {
        let Event::Key(key) = event::read()? else {
            continue;
        };
        // Windows reports Release events too; only presses type a character.
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match key.code {
            KeyCode::Char('c') if ctrl => {
                end_raw_line(&mut out)?;
                return Ok(Answer::Abort);
            }
            KeyCode::Char('d') if ctrl => {
                end_raw_line(&mut out)?;
                return Ok(if buf.is_empty() {
                    Answer::Eof
                } else {
                    Answer::Value(buf)
                });
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() => {
                buf.push(c);
                write!(out, "*")?;
                out.flush()?;
            }
            // Only erase a `*` that is actually on screen.
            KeyCode::Backspace if buf.pop().is_some() => {
                write!(out, "\u{8} \u{8}")?;
                out.flush()?;
            }
            KeyCode::Enter => {
                end_raw_line(&mut out)?;
                return Ok(Answer::Value(buf));
            }
            KeyCode::Esc => {
                end_raw_line(&mut out)?;
                return Ok(Answer::Escape);
            }
            _ => {}
        }
    }
}

/// In raw mode a bare `\n` does not return the cursor to column zero.
fn end_raw_line(out: &mut io::Stdout) -> io::Result<()> {
    write!(out, "\r\n")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiError, AuthUser, Workspace};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::future::{ready, Ready};

    fn auth(id: u64, username: &str) -> AuthUser {
        AuthUser {
            id,
            username: username.to_string(),
        }
    }

    fn workspace(id: &str, name: &str) -> Workspace {
        Workspace {
            id: id.to_string(),
            name: name.to_string(),
        }
    }

    fn value(v: &str) -> Answer {
        Answer::Value(v.to_string())
    }

    fn failed(err: SetupError) -> String {
        match err {
            SetupError::Failed(message) => message,
            other => panic!("expected SetupError::Failed, got {other:?}"),
        }
    }

    /// A [`Prompt`] driven by a fixed script, recording what was asked and printed.
    struct ScriptedPrompt {
        tty: bool,
        answers: VecDeque<Answer>,
        prompts: Vec<String>,
        printed: Vec<String>,
    }

    impl ScriptedPrompt {
        fn new(tty: bool, answers: &[Answer]) -> Self {
            Self {
                tty,
                answers: answers.iter().cloned().collect(),
                prompts: Vec::new(),
                printed: Vec::new(),
            }
        }

        fn next(&mut self, prompt: &str) -> Answer {
            self.prompts.push(prompt.to_string());
            self.answers.pop_front().unwrap_or(Answer::Eof)
        }

        fn output(&self) -> String {
            self.printed.join("\n")
        }
    }

    impl Prompt for ScriptedPrompt {
        fn is_tty(&self) -> bool {
            self.tty
        }

        fn print(&mut self, line: &str) {
            self.printed.push(line.to_string());
        }

        fn ask_line(&mut self, prompt: &str) -> Answer {
            self.next(prompt)
        }

        fn ask_secret(&mut self, prompt: &str) -> Answer {
            self.next(prompt)
        }
    }

    /// A verifier returning each scripted result in turn.
    fn verifier(
        results: &RefCell<VecDeque<Result<AuthUser, ApiError>>>,
    ) -> impl Fn(String) -> Ready<Result<AuthUser, ApiError>> + '_ {
        move |_token| {
            ready(
                results
                    .borrow_mut()
                    .pop_front()
                    .expect("verifier called more times than scripted"),
            )
        }
    }

    fn ok_verifier(user: AuthUser) -> RefCell<VecDeque<Result<AuthUser, ApiError>>> {
        RefCell::new(VecDeque::from([Ok(user)]))
    }

    fn teams(
        result: Result<Vec<Workspace>, ApiError>,
    ) -> impl FnOnce(String) -> Ready<Result<Vec<Workspace>, ApiError>> {
        move |_token| ready(result)
    }

    #[tokio::test]
    async fn a_valid_token_is_accepted_on_the_first_attempt() {
        let mut io = ScriptedPrompt::new(true, &[value("pk_good")]);
        let results = ok_verifier(auth(82241422, "Randall Miller"));

        let settings = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(vec![workspace("900100", "DreamHost")])),
        )
        .await
        .expect("setup should succeed");

        assert_eq!(settings.api_token, "pk_good");
        assert_eq!(settings.user_id, "82241422");
        assert_eq!(settings.team_id, "900100");
        assert_eq!(io.prompts, vec!["ClickUp API token: "]);
    }

    #[tokio::test]
    async fn a_seed_token_skips_the_token_prompt() {
        let mut io = ScriptedPrompt::new(false, &[]);
        let results = ok_verifier(auth(7, "seeded"));

        let settings = run_wizard(
            &mut io,
            false,
            Some("pk_seed".to_string()),
            verifier(&results),
            teams(Ok(vec![workspace("1", "Only")])),
        )
        .await
        .expect("a seeded token should not need a prompt");

        assert_eq!(settings.api_token, "pk_seed");
        assert!(io.prompts.is_empty(), "prompts: {:?}", io.prompts);
    }

    #[tokio::test]
    async fn the_token_retry_budget_is_three_attempts() {
        let mut io = ScriptedPrompt::new(
            true,
            &[value("bad1"), value("bad2"), value("bad3"), value("bad4")],
        );
        let results = RefCell::new(VecDeque::from([
            Err(ApiError::Unauthorized),
            Err(ApiError::Unauthorized),
            Err(ApiError::Unauthorized),
        ]));

        let err = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(Vec::new())),
        )
        .await
        .expect_err("three rejected tokens must end setup");

        assert_eq!(io.prompts.len(), 3, "budget is three prompts, not more");
        assert!(
            failed(err).contains("3 attempts"),
            "the failure should name the exhausted budget"
        );
    }

    #[tokio::test]
    async fn ctrl_c_at_the_token_prompt_aborts() {
        let mut io = ScriptedPrompt::new(true, &[Answer::Abort]);
        let results = RefCell::new(VecDeque::new());

        let err = run_wizard(
            &mut io,
            true,
            None,
            verifier(&results),
            teams(Ok(Vec::new())),
        )
        .await
        .expect_err("Ctrl+C must not complete setup");

        assert_eq!(err, SetupError::Aborted);
    }

    #[tokio::test]
    async fn escape_with_a_cache_aborts_and_points_at_offline() {
        let mut io = ScriptedPrompt::new(true, &[Answer::Escape]);
        let results = RefCell::new(VecDeque::new());

        let err = run_wizard(
            &mut io,
            true,
            None,
            verifier(&results),
            teams(Ok(Vec::new())),
        )
        .await
        .expect_err("Escape must not complete setup");

        assert_eq!(err, SetupError::Aborted);
        assert!(
            io.output().contains("--offline"),
            "an available cache should be offered: {}",
            io.output()
        );
    }

    #[tokio::test]
    async fn eof_without_a_cache_fails_with_manual_instructions() {
        let mut io = ScriptedPrompt::new(false, &[Answer::Eof]);
        let results = RefCell::new(VecDeque::new());

        let err = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(Vec::new())),
        )
        .await
        .expect_err("EOF cannot produce a config");

        let message = failed(err);
        assert!(message.contains(crate::config::TOKEN_ENV_VAR), "{message}");
        assert!(message.contains("api_token"), "{message}");
    }

    #[tokio::test]
    async fn a_single_workspace_is_selected_without_asking() {
        let mut io = ScriptedPrompt::new(true, &[value("pk_good")]);
        let results = ok_verifier(auth(5, "solo"));

        let settings = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(vec![workspace("42", "Solo Workspace")])),
        )
        .await
        .expect("one workspace needs no choice");

        assert_eq!(settings.team_id, "42");
        assert_eq!(
            io.prompts,
            vec!["ClickUp API token: "],
            "a single workspace must not be prompted for"
        );
        assert!(
            io.output().contains("Solo Workspace"),
            "the chosen workspace should be reported: {}",
            io.output()
        );
    }

    #[tokio::test]
    async fn zero_workspaces_is_an_actionable_failure() {
        let mut io = ScriptedPrompt::new(true, &[value("pk_good")]);
        let results = ok_verifier(auth(5, "nobody"));

        let err = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(Vec::new())),
        )
        .await
        .expect_err("no workspace means no usable config");

        let message = failed(err);
        assert!(message.contains("no workspaces"), "{message}");
        assert!(message.contains("--setup"), "{message}");
    }

    #[tokio::test]
    async fn many_workspaces_are_chosen_by_number() {
        let mut io = ScriptedPrompt::new(true, &[value("pk_good"), value("2")]);
        let results = ok_verifier(auth(5, "picker"));

        let settings = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(vec![
                workspace("100", "First"),
                workspace("200", "Second"),
            ])),
        )
        .await
        .expect("a valid choice should be accepted");

        assert_eq!(settings.team_id, "200");
        assert_eq!(io.prompts[1], "Workspace [1-2]: ");
    }

    #[tokio::test]
    async fn a_bad_workspace_choice_is_retried_three_times_then_fails() {
        let mut io = ScriptedPrompt::new(
            true,
            &[value("pk_good"), value("0"), value("nope"), value("9")],
        );
        let results = ok_verifier(auth(5, "picker"));

        let err = run_wizard(
            &mut io,
            false,
            None,
            verifier(&results),
            teams(Ok(vec![
                workspace("100", "First"),
                workspace("200", "Second"),
            ])),
        )
        .await
        .expect_err("three invalid choices must end setup");

        assert_eq!(io.prompts.len(), 4, "one token prompt plus three choices");
        assert!(failed(err).contains("3 attempts"));
    }

    #[tokio::test]
    async fn many_workspaces_without_a_tty_refuse_to_pick() {
        let mut io = ScriptedPrompt::new(false, &[]);
        let results = ok_verifier(auth(5, "ci"));

        let err = run_wizard(
            &mut io,
            false,
            Some("pk_seed".to_string()),
            verifier(&results),
            teams(Ok(vec![
                workspace("100", "First"),
                workspace("200", "Second"),
            ])),
        )
        .await
        .expect_err("a non-TTY must never auto-pick a workspace");

        let output = io.output();
        assert!(output.contains("100") && output.contains("200"), "{output}");
        assert!(
            io.prompts.is_empty(),
            "nothing may be prompted: {:?}",
            io.prompts
        );

        let message = failed(err);
        assert!(message.contains("team_id"), "{message}");
        assert!(message.contains("not a terminal"), "{message}");
    }

    // -- preflight -------------------------------------------------------

    fn config_with_user(user_id: &str) -> crate::config::Config {
        let doc = format!("user_id = {}", toml_edit::value(user_id));
        crate::config::Config::from_toml_str(&doc).expect("test config should parse")
    }

    #[tokio::test]
    async fn preflight_persists_a_corrected_user_id() {
        let mut config = config_with_user("999");
        let saved: Cell<Option<String>> = Cell::new(None);
        let mut lines = Vec::new();

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                true,
                || ready(Ok(auth(82241422, "Randall Miller"))),
                |id: &str| {
                    saved.set(Some(id.to_string()));
                    Ok(())
                },
                &mut out,
            )
            .await
        };

        assert_eq!(
            pf,
            Preflight {
                offline: false,
                auth_failed: false,
                banner: None
            }
        );
        assert_eq!(config.user_id, "82241422", "memory is corrected first");
        assert_eq!(saved.into_inner().as_deref(), Some("82241422"));
        assert_eq!(
            lines,
            vec!["Detected ClickUp user 82241422 (Randall Miller) - saved to config.toml"]
        );
    }

    #[tokio::test]
    async fn preflight_is_silent_when_the_user_id_is_already_right() {
        let mut config = config_with_user("82241422");
        let mut lines: Vec<String> = Vec::new();
        let persisted = Cell::new(false);

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                true,
                || ready(Ok(auth(82241422, "Randall Miller"))),
                |_id: &str| {
                    persisted.set(true);
                    Ok(())
                },
                &mut out,
            )
            .await
        };

        assert!(!pf.offline);
        assert!(lines.is_empty(), "nothing changed, so nothing is printed");
        assert!(!persisted.get(), "an unchanged id must not be rewritten");
    }

    #[tokio::test]
    async fn preflight_keeps_the_corrected_id_when_the_write_fails() {
        let mut config = config_with_user("");
        let mut lines: Vec<String> = Vec::new();

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                false,
                || ready(Ok(auth(7, "Someone"))),
                |_id: &str| Err(anyhow::anyhow!("read-only file system")),
                &mut out,
            )
            .await
        };

        assert!(!pf.offline, "a failed write is not a fatal error");
        assert_eq!(config.user_id, "7", "the corrected id still applies");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("Warning:"), "{}", lines[0]);
        assert!(lines[0].contains("read-only file system"), "{}", lines[0]);
    }

    #[tokio::test]
    async fn a_401_sets_auth_failed_and_a_sticky_banner() {
        let mut config = config_with_user("1");
        let mut lines: Vec<String> = Vec::new();

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                true,
                || ready(Err(ApiError::Unauthorized)),
                |_id: &str| panic!("a rejected token must not write config.toml"),
                &mut out,
            )
            .await
        };

        assert!(pf.offline);
        assert!(pf.auth_failed);
        assert_eq!(
            pf.banner.as_deref(),
            Some("OFFLINE — token rejected (401). Showing cached tasks. Quit (q) and run: clickup-tui --setup")
        );
        assert_eq!(config.user_id, "1", "a rejected token corrects nothing");
    }

    #[tokio::test]
    async fn a_401_without_a_cache_has_no_banner_to_show() {
        let mut config = config_with_user("1");
        let mut lines: Vec<String> = Vec::new();

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                false,
                || ready(Err(ApiError::Unauthorized)),
                |_id: &str| unreachable!(),
                &mut out,
            )
            .await
        };

        assert!(pf.auth_failed);
        assert_eq!(pf.banner, None, "there are no cached tasks to announce");
    }

    #[tokio::test]
    async fn a_network_failure_is_offline_without_a_sticky_banner() {
        let mut config = config_with_user("1");
        let mut lines: Vec<String> = Vec::new();

        let pf = {
            let mut out = |line: String| lines.push(line);
            preflight_with(
                &mut config,
                true,
                || ready(Err(ApiError::Network("dns failure".to_string()))),
                |_id: &str| unreachable!(),
                &mut out,
            )
            .await
        };

        assert_eq!(
            pf,
            Preflight {
                offline: true,
                auth_failed: false,
                banner: None
            },
            "transient failures never become a sticky banner"
        );
    }

    #[test]
    fn the_no_cache_message_is_actionable_for_a_rejected_token() {
        let message = offline_without_cache_message(true);
        assert!(message.contains("401"), "{message}");
        assert!(message.contains("clickup-tui --setup"), "{message}");
        assert!(message.contains(crate::config::TOKEN_ENV_VAR), "{message}");
        assert!(
            !message.contains("unreachable"),
            "a 401 is not a network problem: {message}"
        );
    }

    #[test]
    fn the_no_cache_message_is_actionable_for_an_unreachable_api() {
        let message = offline_without_cache_message(false);
        assert!(message.contains("unreachable"), "{message}");
        assert!(message.contains("--offline"), "{message}");
        assert!(
            !message.contains("401"),
            "a network failure is not an auth problem: {message}"
        );
    }
}

//! ClickUp TUI - Personal task organizer
//!
//! A terminal UI for organizing ClickUp tasks with a personal workflow overlay.

mod api;
mod app;
mod cli;
mod config;
mod events;
mod models;
mod onboarding;
mod text;
mod theme;
mod ui;
mod view;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use crossterm::{
    event::{Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::{JoinHandle, JoinSet};

use api::ClickUpClient;
use app::{App, AppCommand, FocusedPane, InputMode};
use config::Config;
use events::{AppEvent, FetchEvent, StatusesEvent, UpdateEvent};
use models::TaskGroup;

/// How long to wait for in-flight writes when quitting. They are already-sent
/// user intent, unlike a refresh, which is discarded freely.
const WRITE_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// Spinner tick. Only marks the frame dirty while loading, so an idle app
/// performs zero redraws.
const TICK: Duration = Duration::from_millis(120);

/// Messages drained per wake-up before redrawing, so a paste burst or a held
/// key does not cost one frame each.
const MAX_DRAIN: usize = 64;

/// Everything the event loop owns that is *not* presentation state.
///
/// `App` deliberately holds none of this: it is rendered, and a renderer has no
/// business owning an HTTP client.
struct RunCtx {
    tx: UnboundedSender<AppEvent>,
    client: Arc<ClickUpClient>,
    user_id: Arc<str>,
    /// The unresolved `api_token` value, kept so a mid-session re-auth can
    /// re-run the secret resolver without a `Config`.
    api_token_ref: String,
    auto_refresh: bool,
    /// Monotonic. Every fetch carries the generation it was started with, and
    /// results from an older generation are dropped.
    generation: u64,
    fetch: Option<JoinHandle<()>>,
    /// In-flight writes. Awaited briefly on quit: they are already-sent intent.
    updates: JoinSet<()>,
    /// In-flight status lookups. Read-only, so they are simply dropped on quit.
    lookups: JoinSet<()>,
}

impl RunCtx {
    fn new(config: &Config, client: Arc<ClickUpClient>, tx: UnboundedSender<AppEvent>) -> Self {
        Self {
            tx,
            client,
            user_id: Arc::from(config.user_id.as_str()),
            api_token_ref: config.api_token.clone(),
            auto_refresh: config.auto_refresh,
            generation: 0,
            fetch: None,
            updates: JoinSet::new(),
            lookups: JoinSet::new(),
        }
    }

    /// Start (or restart) a refresh. The only place a fetch begins.
    ///
    /// Re-resolving the token is requested only after an auth failure, so the
    /// normal refresh path never shells out to `op`.
    fn start_fetch(&mut self, app: &mut App) {
        if let Some(handle) = self.fetch.take() {
            // Best-effort: a response already in the kernel buffer cannot be
            // cancelled. The generation guard is what actually keeps stale
            // results from landing.
            handle.abort();
            app.status_message = Some("Restarting refresh...".to_string());
        } else {
            app.status_message = Some("Refreshing...".to_string());
        }

        self.generation = self.generation.wrapping_add(1);
        app.is_loading = true;

        let reauth = app.auth_failed.then(|| self.api_token_ref.clone());
        self.fetch = Some(events::spawn_fetch(
            Arc::clone(&self.client),
            reauth,
            Arc::clone(&self.user_id),
            self.generation,
            self.tx.clone(),
        ));
    }

    /// Whether an event belongs to the current generation.
    fn is_current(&self, generation: u64) -> bool {
        generation == self.generation
    }

    /// Perform the transport an `App` action asked for. The app owns no client,
    /// so this is the only place a write or a status lookup begins.
    fn dispatch(&mut self, command: Option<AppCommand>) {
        // A JoinSet keeps finished entries until they are joined; reap them
        // here so a long session does not accumulate them.
        while self.lookups.try_join_next().is_some() {}
        while self.updates.try_join_next().is_some() {}
        match command {
            Some(AppCommand::FetchStatuses { list_id }) => {
                self.lookups.spawn(events::spawn_statuses(
                    Arc::clone(&self.client),
                    list_id,
                    self.tx.clone(),
                ));
            }
            Some(AppCommand::Write { task_id, value }) => {
                self.updates.spawn(events::spawn_update(
                    Arc::clone(&self.client),
                    task_id,
                    value,
                    self.tx.clone(),
                ));
            }
            None => {}
        }
    }
}

/// Load a usable config or leave with a diagnosis. Used by the terminal
/// actions, which must not run the wizard as a side effect of a query.
fn startup_config() -> Result<Config> {
    match Config::classify_startup() {
        config::Startup::Ready(config) => Ok(*config),
        config::Startup::NeedsSetup => {
            eprintln!("clickup-tui: not configured yet. Run: clickup-tui --setup");
            std::process::exit(1);
        }
        config::Startup::Broken(e) => {
            eprintln!("clickup-tui: {e:#}");
            std::process::exit(1);
        }
    }
}

/// Run the wizard, mapping its two failure modes onto exit codes.
async fn run_setup_or_exit(seed_token: Option<String>) -> Config {
    match onboarding::run_setup(seed_token).await {
        Ok(config) => config,
        Err(onboarding::SetupError::Aborted) => std::process::exit(130),
        Err(onboarding::SetupError::Failed(message)) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let action = match cli::parse(std::env::args().skip(1)) {
        Ok(action) => action,
        Err(e) => {
            eprintln!("{}", e.message);
            eprintln!("{}", cli::TRY_HINT);
            std::process::exit(2);
        }
    };

    // Terminal actions print one thing and leave; only `Run` starts the TUI.
    let (setup, seed_token, forced_offline) = match action {
        cli::Action::Help => {
            println!("{}", cli::HELP);
            return Ok(());
        }
        cli::Action::Version => {
            println!("{}", cli::version());
            return Ok(());
        }
        cli::Action::ConfigPath => {
            println!("{}", Config::config_path()?.display());
            return Ok(());
        }
        cli::Action::ShowUserId => {
            // Bare id and a newline, so `ID=$(clickup-tui --show-user-id)` works.
            println!("{}", startup_config()?.user_id);
            return Ok(());
        }
        cli::Action::Run {
            setup,
            seed_token,
            offline,
        } => (setup, seed_token, offline),
    };

    let mut config = if setup {
        run_setup_or_exit(seed_token).await
    } else {
        match Config::classify_startup() {
            config::Startup::Ready(config) => *config,
            // First run: the wizard continues into the normal startup path in
            // this same process, so there is no "now run it again" step.
            config::Startup::NeedsSetup => run_setup_or_exit(None).await,
            config::Startup::Broken(e) => {
                // Never auto-start setup here: it overwrites config.toml, which
                // may still hold a token the user can recover by hand.
                eprintln!("clickup-tui: {e:#}");
                eprintln!();
                eprintln!("Fix the file, or overwrite it with: clickup-tui --setup");
                if let Ok(path) = Config::config_path() {
                    eprintln!("Config file: {}", path.display());
                }
                std::process::exit(1);
            }
        }
    };

    for warning in &config.load_warnings {
        eprintln!("Warning: {warning}");
    }

    // Every auth and network verdict is reached here, before the alternate
    // screen exists, so no such error is ever reported from inside the TUI.
    let cache_exists = Config::cache_path().is_ok_and(|path| path.exists());
    let preflight = if forced_offline {
        onboarding::Preflight {
            offline: true,
            auth_failed: false,
            banner: Some("OFFLINE - started with --offline. Showing cached tasks.".to_string()),
        }
    } else {
        onboarding::preflight(&mut config, cache_exists).await
    };

    if preflight.offline && !cache_exists {
        if forced_offline {
            eprintln!("clickup-tui: --offline was given, but there are no cached tasks to show.");
        } else {
            eprintln!(
                "{}",
                onboarding::offline_without_cache_message(preflight.auth_failed)
            );
        }
        std::process::exit(1);
    }

    let client = match ClickUpClient::new(config.token(), &config.team_id) {
        Ok(client) => Arc::new(client),
        Err(e) => {
            eprintln!("Could not build the ClickUp client: {e}");
            std::process::exit(1);
        }
    };

    let mut app = App::new(&config, preflight.offline);
    app.auth_failed = preflight.auth_failed;
    app.error_banner = preflight.banner;
    if let Err(e) = app.load_local_state() {
        eprintln!("Warning: Could not load local state: {e}");
    }
    if let Err(e) = app.load_workspace_meta() {
        eprintln!("Warning: Could not load workspace metadata: {e}");
    }
    // A missing cache is not an error.
    let _ = app.load_cached_tasks();

    // Restore the terminal before a panic prints, or the shell is left unusable.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_app(&mut terminal, &mut app, &config, client).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    if let Err(e) = res {
        eprintln!("Error: {e}");
    }

    Ok(())
}

/// Main event loop. Blocks on `select!`; never polls.
async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    config: &Config,
    client: Arc<ClickUpClient>,
) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut ctx = RunCtx::new(config, client, tx.clone());

    events::spawn_input_reader(tx);

    if ctx.auto_refresh || app.tasks.is_empty() {
        ctx.start_fetch(app);
    }

    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut dirty = true;

    loop {
        if dirty {
            terminal.draw(|f| ui::render(f, app))?;
            dirty = false;
        }

        tokio::select! {
            // Input is always serviced before the timer: zero added latency,
            // zero busy-spin.
            biased;

            maybe_event = rx.recv() => {
                let Some(event) = maybe_event else { break };
                if handle_event(event, app, &mut ctx) {
                    dirty = true;
                }
                // Drain whatever else is already queued before drawing.
                for _ in 0..MAX_DRAIN {
                    match rx.try_recv() {
                        Ok(next) => {
                            if handle_event(next, app, &mut ctx) {
                                dirty = true;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }

            _ = ticker.tick() => {
                if app.is_loading {
                    app.tick_spinner();
                    dirty = true;
                }
                if app.view.time_invalidated(Utc::now()) {
                    dirty = true;
                }
            }
        }

        if app.should_quit {
            break;
        }
    }

    shutdown(app, &mut ctx, terminal).await;
    Ok(())
}

/// Abort the refresh, but let already-sent writes land.
async fn shutdown(
    app: &mut App,
    ctx: &mut RunCtx,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) {
    if let Some(handle) = ctx.fetch.take() {
        // Nothing is lost: the cache is written on `Done`.
        handle.abort();
    }

    if !ctx.updates.is_empty() {
        app.status_message = Some("Saving changes...".to_string());
        let _ = terminal.draw(|f| ui::render(f, app));
        let _ = tokio::time::timeout(WRITE_DRAIN_TIMEOUT, async {
            while ctx.updates.join_next().await.is_some() {}
        })
        .await;
    }
}

fn is_repeatable_key(mode: InputMode, key: crossterm::event::KeyEvent) -> bool {
    match mode {
        InputMode::Normal => {
            is_control_char(key, 'd')
                || is_control_char(key, 'u')
                || is_unmodified_char(key, 'j')
                || is_unmodified_char(key, 'k')
                || matches!(key.code, KeyCode::Down | KeyCode::Up)
        }
        InputMode::Search => {
            matches!(key.code, KeyCode::Down | KeyCode::Up)
                || (key.code == KeyCode::Backspace && text_modifiers_allowed(key))
                || is_text_input(key)
        }
        InputMode::Snooze => {
            (key.code == KeyCode::Backspace && text_modifiers_allowed(key)) || is_text_input(key)
        }
        InputMode::Help | InputMode::StatusMap => {
            is_control_char(key, 'd')
                || is_control_char(key, 'u')
                || is_unmodified_char(key, 'j')
                || is_unmodified_char(key, 'k')
                || matches!(key.code, KeyCode::Down | KeyCode::Up)
        }
        InputMode::Picker => {
            is_unmodified_char(key, 'j')
                || is_unmodified_char(key, 'k')
                || matches!(key.code, KeyCode::Down | KeyCode::Up)
        }
    }
}

fn should_dispatch_key(mode: InputMode, key: crossterm::event::KeyEvent) -> bool {
    match key.kind {
        KeyEventKind::Press => true,
        KeyEventKind::Repeat => is_repeatable_key(mode, key),
        KeyEventKind::Release => false,
    }
}

/// Apply one event. Returns whether the frame needs redrawing.
fn handle_event(event: AppEvent, app: &mut App, ctx: &mut RunCtx) -> bool {
    match event {
        AppEvent::Input(Event::Key(key)) => {
            if !should_dispatch_key(app.input_mode, key) {
                return false;
            }
            handle_key(key, app, ctx);
            true
        }
        // Fixes the previously unhandled resize for free.
        AppEvent::Input(Event::Resize(_, _)) => true,
        AppEvent::Input(_) => false,
        AppEvent::InputError(e) => {
            app.status_message = Some(format!("Input error: {e}"));
            true
        }
        AppEvent::Fetch(fetch) => handle_fetch(fetch, app, ctx),
        AppEvent::Statuses(statuses) => handle_statuses(statuses, app),
        AppEvent::Update(update) => handle_update(update, app),
    }
}

fn handle_fetch(event: FetchEvent, app: &mut App, ctx: &mut RunCtx) -> bool {
    match event {
        FetchEvent::Progress {
            generation,
            message,
        } => {
            if !ctx.is_current(generation) {
                return false;
            }
            app.status_message = Some(message);
            true
        }
        FetchEvent::Done {
            generation,
            outcome,
            client,
        } => {
            if !ctx.is_current(generation) {
                return false;
            }
            // Adopt the rebuilt client, or every later write keeps using the
            // one carrying the rejected token.
            if let Some(fresh) = client {
                ctx.client = fresh;
            }
            ctx.fetch = None;
            app.is_loading = false;
            app.offline = false;
            app.auth_failed = false;
            app.error_banner = None;
            app.apply_fetch(*outcome);

            if let Err(e) = app.save_tasks_cache() {
                app.status_message = Some(format!("Failed to save cache: {e}"));
            }
            if let Err(e) = app.save_workspace_meta() {
                app.status_message = Some(format!("Failed to save metadata: {e}"));
            }
            if let Err(e) = app.save_local_state() {
                app.status_message = Some(format!("Failed to save state: {e}"));
            }
            true
        }
        FetchEvent::Failed { generation, error } => {
            if !ctx.is_current(generation) {
                return false;
            }
            ctx.fetch = None;
            app.is_loading = false;
            app.note_fetch_failure(&error);
            true
        }
    }
}

fn handle_statuses(event: StatusesEvent, app: &mut App) -> bool {
    match event {
        StatusesEvent::Done { list_id, statuses } => {
            app.statuses_loaded(&list_id, statuses);
            true
        }
        StatusesEvent::Failed { list_id, error } => {
            app.statuses_failed(&list_id, &error);
            true
        }
    }
}

fn handle_update(event: UpdateEvent, app: &mut App) -> bool {
    match event {
        UpdateEvent::Done { task_id, task } => {
            app.write_succeeded(&task_id, *task);
            true
        }
        UpdateEvent::Failed { task_id, error } => {
            app.write_failed(&task_id, &error);
            true
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobalRawAction {
    Quit,
}

fn is_control_char(key: crossterm::event::KeyEvent, expected: char) -> bool {
    key.code == KeyCode::Char(expected) && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn is_unmodified_char(key: crossterm::event::KeyEvent, expected: char) -> bool {
    key.code == KeyCode::Char(expected) && key.modifiers.is_empty()
}

fn text_modifiers_allowed(key: crossterm::event::KeyEvent) -> bool {
    key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT
}

fn is_shifted_binding(key: crossterm::event::KeyEvent, expected: char) -> bool {
    key.code == KeyCode::Char(expected) && text_modifiers_allowed(key)
}

fn is_text_input(key: crossterm::event::KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(_)) && text_modifiers_allowed(key)
}

fn global_raw_action(key: crossterm::event::KeyEvent) -> Option<GlobalRawAction> {
    is_control_char(key, 'c').then_some(GlobalRawAction::Quit)
}

fn apply_global_raw_action(key: crossterm::event::KeyEvent, app: &mut App) -> bool {
    match global_raw_action(key) {
        Some(GlobalRawAction::Quit) => {
            app.should_quit = true;
            true
        }
        None => false,
    }
}

fn handle_key(key: crossterm::event::KeyEvent, app: &mut App, ctx: &mut RunCtx) {
    if apply_global_raw_action(key, app) {
        return;
    }

    // A message about an in-flight write must survive the next keypress.
    if app.pending_write.is_none() {
        app.clear_status();
    }

    match app.input_mode {
        InputMode::Normal => handle_normal_key(key, app, ctx),
        InputMode::Search => handle_search_key(key, app),
        InputMode::Snooze => match key.code {
            KeyCode::Esc => app.cancel_input(),
            KeyCode::Enter => app.confirm_snooze(),
            KeyCode::Backspace if text_modifiers_allowed(key) => app.handle_backspace(),
            KeyCode::Char(c) if is_text_input(key) => app.handle_char(c),
            _ => {}
        },
        InputMode::Help => handle_help_key(key, app),
        InputMode::Picker => match key.code {
            KeyCode::Esc => app.close_picker(),
            KeyCode::Enter => {
                let command = app.confirm_picker();
                ctx.dispatch(command);
            }
            // Only the priority picker acts on digits; a list's statuses vary,
            // so numbering them would be a shortcut to the wrong row.
            KeyCode::Char(digit @ ('0'..='4')) if is_unmodified_char(key, digit) => {
                let command = app.picker_digit(digit);
                ctx.dispatch(command);
            }
            KeyCode::Char('j') if is_unmodified_char(key, 'j') => app.picker_select_next(),
            KeyCode::Down => app.picker_select_next(),
            KeyCode::Char('k') if is_unmodified_char(key, 'k') => app.picker_select_prev(),
            KeyCode::Up => app.picker_select_prev(),
            _ => {}
        },
        InputMode::StatusMap => handle_status_map_key(key, app),
    }
}

fn handle_normal_key(key: crossterm::event::KeyEvent, app: &mut App, ctx: &mut RunCtx) {
    // Modifier-bearing arms first. crossterm reports Ctrl+U as Char('u') with
    // CONTROL, so a plain Char('u') action must never swallow half-page-up.
    if is_control_char(key, 'd') {
        app.page_down();
        return;
    }
    if is_control_char(key, 'u') {
        app.page_up();
        return;
    }

    match key.code {
        KeyCode::Char('q') if is_unmodified_char(key, 'q') => app.should_quit = true,
        KeyCode::Char('j') if is_unmodified_char(key, 'j') => match app.focused_pane {
            FocusedPane::TaskList => {
                app.select_next();
                app.reset_preview_scroll();
            }
            FocusedPane::Preview => app.scroll_preview_down(),
        },
        KeyCode::Down => match app.focused_pane {
            FocusedPane::TaskList => {
                app.select_next();
                app.reset_preview_scroll();
            }
            FocusedPane::Preview => app.scroll_preview_down(),
        },
        KeyCode::Char('k') if is_unmodified_char(key, 'k') => match app.focused_pane {
            FocusedPane::TaskList => {
                app.select_prev();
                app.reset_preview_scroll();
            }
            FocusedPane::Preview => app.scroll_preview_up(),
        },
        KeyCode::Up => match app.focused_pane {
            FocusedPane::TaskList => {
                app.select_prev();
                app.reset_preview_scroll();
            }
            FocusedPane::Preview => app.scroll_preview_up(),
        },
        KeyCode::Char('g') if is_unmodified_char(key, 'g') => app.select_first(),
        KeyCode::Char('G') if is_shifted_binding(key, 'G') => app.select_last(),
        KeyCode::Char('1') if is_unmodified_char(key, '1') => app.switch_group(TaskGroup::MyAction),
        KeyCode::Char('2') if is_unmodified_char(key, '2') => app.switch_group(TaskGroup::Waiting),
        KeyCode::Char('3') if is_unmodified_char(key, '3') => app.switch_group(TaskGroup::Backlog),
        KeyCode::Char('4') if is_unmodified_char(key, '4') => app.switch_group(TaskGroup::Done),
        KeyCode::Char('5') if is_unmodified_char(key, '5') => app.switch_group(TaskGroup::Snoozed),
        KeyCode::Tab if key.modifiers.is_empty() => app.focus_next_pane(),
        KeyCode::Char('l') if is_unmodified_char(key, 'l') => app.next_tab(),
        KeyCode::Char('h') if is_unmodified_char(key, 'h') => app.prev_tab(),
        KeyCode::Char('p') if is_unmodified_char(key, 'p') => app.toggle_pin(),
        KeyCode::Char('s') if is_unmodified_char(key, 's') => app.start_snooze(),
        KeyCode::Char('S') if is_shifted_binding(key, 'S') => app.unsnooze(),
        KeyCode::Char('o') if is_unmodified_char(key, 'o') => app.open_in_browser(),
        KeyCode::Enter => app.open_in_browser(),
        KeyCode::Char('y') if is_unmodified_char(key, 'y') => app.copy_to_clipboard(),
        KeyCode::Char('/') if is_unmodified_char(key, '/') => app.start_search(),
        KeyCode::Char('r') if is_unmodified_char(key, 'r') => ctx.start_fetch(app),
        KeyCode::Char('m') if is_unmodified_char(key, 'm') => app.open_group_picker(),
        KeyCode::Char('M') if is_shifted_binding(key, 'M') => app.open_status_map(),
        KeyCode::Char('c') if is_unmodified_char(key, 'c') => {
            let command = app.open_status_picker();
            ctx.dispatch(command);
        }
        KeyCode::Char('P') if is_shifted_binding(key, 'P') => app.open_priority_picker(),
        KeyCode::Char('u') if is_unmodified_char(key, 'u') => {
            let command = app.request_undo();
            ctx.dispatch(command);
        }
        KeyCode::Char('?') if is_shifted_binding(key, '?') => {
            app.show_help = true;
            app.input_mode = InputMode::Help;
        }
        _ => {}
    }
}

fn handle_search_key(key: crossterm::event::KeyEvent, app: &mut App) {
    match key.code {
        KeyCode::Esc => app.cancel_input(),
        KeyCode::Enter => {
            app.ensure_view();
            if let Some(url) = app.selected_search_task().map(|t| t.url.clone()) {
                app.status_message = Some(match open::that(&url) {
                    Ok(()) => "Opened in browser".to_string(),
                    Err(e) => format!("Failed to open: {e}"),
                });
            }
            app.input_mode = InputMode::Normal;
        }
        KeyCode::Down => app.search_select_next(),
        KeyCode::Up => app.search_select_prev(),
        // j/k are always search text: with an empty query there are no results
        // to move through, so navigation would be a no-op that eats a keystroke.
        KeyCode::Backspace if text_modifiers_allowed(key) => app.handle_backspace(),
        KeyCode::Char(c) if is_text_input(key) => app.handle_char(c),
        _ => {}
    }
}

fn handle_help_key(key: crossterm::event::KeyEvent, app: &mut App) {
    if is_control_char(key, 'd') {
        app.scroll_help_page_down();
        return;
    }
    if is_control_char(key, 'u') {
        app.scroll_help_page_up();
        return;
    }
    match key.code {
        KeyCode::Esc => {
            app.show_help = false;
            app.help_scroll = 0;
            app.input_mode = InputMode::Normal;
        }
        KeyCode::Char('q') if is_unmodified_char(key, 'q') => {
            app.show_help = false;
            app.help_scroll = 0;
            app.input_mode = InputMode::Normal;
        }
        KeyCode::Char('?') if is_shifted_binding(key, '?') => {
            app.show_help = false;
            app.help_scroll = 0;
            app.input_mode = InputMode::Normal;
        }
        KeyCode::Char('j') if is_unmodified_char(key, 'j') => app.scroll_help(1),
        KeyCode::Down => app.scroll_help(1),
        KeyCode::Char('k') if is_unmodified_char(key, 'k') => app.scroll_help(-1),
        KeyCode::Up => app.scroll_help(-1),
        KeyCode::Char('g') if is_unmodified_char(key, 'g') => app.help_scroll = 0,
        KeyCode::Char('G') if is_shifted_binding(key, 'G') => app.scroll_help(i32::from(u16::MAX)),
        _ => {}
    }
}

fn handle_status_map_key(key: crossterm::event::KeyEvent, app: &mut App) {
    if is_control_char(key, 'd') {
        app.scroll_status_map_page_down();
        return;
    }
    if is_control_char(key, 'u') {
        app.scroll_status_map_page_up();
        return;
    }
    match key.code {
        KeyCode::Esc => app.close_status_map(),
        KeyCode::Char('q') if is_unmodified_char(key, 'q') => app.close_status_map(),
        KeyCode::Char('M') if is_shifted_binding(key, 'M') => app.close_status_map(),
        KeyCode::Char('j') if is_unmodified_char(key, 'j') => app.scroll_status_map(1),
        KeyCode::Down => app.scroll_status_map(1),
        KeyCode::Char('k') if is_unmodified_char(key, 'k') => app.scroll_status_map(-1),
        KeyCode::Up => app.scroll_status_map(-1),
        KeyCode::Char('g') if is_unmodified_char(key, 'g') => app.status_map_to_start(),
        KeyCode::Char('G') if is_shifted_binding(key, 'G') => app.status_map_to_end(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(
        code: KeyCode,
        modifiers: KeyModifiers,
        kind: KeyEventKind,
    ) -> crossterm::event::KeyEvent {
        let mut key = crossterm::event::KeyEvent::new(code, modifiers);
        key.kind = kind;
        key
    }

    #[test]
    fn release_and_one_shot_repeats_are_not_dispatched() {
        assert!(!should_dispatch_key(
            InputMode::Normal,
            key(
                KeyCode::Char('j'),
                KeyModifiers::NONE,
                KeyEventKind::Release
            )
        ));
        assert!(should_dispatch_key(
            InputMode::Normal,
            key(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Normal,
            key(KeyCode::Char('p'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(should_dispatch_key(
            InputMode::Normal,
            key(KeyCode::Char('p'), KeyModifiers::NONE, KeyEventKind::Press)
        ));
        assert!(should_dispatch_key(
            InputMode::Search,
            key(
                KeyCode::Char('A'),
                KeyModifiers::SHIFT,
                KeyEventKind::Repeat
            )
        ));
        assert!(should_dispatch_key(
            InputMode::Snooze,
            key(KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Search,
            key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Picker,
            key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Search,
            key(KeyCode::Backspace, KeyModifiers::ALT, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Normal,
            key(KeyCode::Char('c'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Normal,
            key(KeyCode::Char('u'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(!should_dispatch_key(
            InputMode::Normal,
            key(
                KeyCode::Char('P'),
                KeyModifiers::SHIFT,
                KeyEventKind::Repeat
            )
        ));
        assert!(!should_dispatch_key(
            InputMode::Picker,
            key(KeyCode::Char('1'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
        assert!(should_dispatch_key(
            InputMode::Picker,
            key(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat)
        ));
    }

    #[test]
    fn modifier_guards_separate_actions_shifted_bindings_and_text() {
        let shifted_g = key(KeyCode::Char('G'), KeyModifiers::SHIFT, KeyEventKind::Press);
        let shifted_text = key(KeyCode::Char('A'), KeyModifiers::SHIFT, KeyEventKind::Press);
        let ctrl_text = key(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        let alt_text = key(KeyCode::Char('a'), KeyModifiers::ALT, KeyEventKind::Press);
        let plain_d = key(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Press);

        assert!(is_shifted_binding(shifted_g, 'G'));
        assert!(!is_unmodified_char(shifted_g, 'G'));
        assert!(is_text_input(shifted_text));
        assert!(!is_text_input(ctrl_text));
        assert!(!is_text_input(alt_text));
        assert!(is_unmodified_char(plain_d, 'd'));
    }

    #[test]
    fn ctrl_c_quits_before_every_modal_dispatch() {
        let ctrl_c = crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        for mode in [
            InputMode::Normal,
            InputMode::Search,
            InputMode::Snooze,
            InputMode::Help,
            InputMode::Picker,
            InputMode::StatusMap,
        ] {
            let mut app = App::new(&Config::default(), false);
            app.input_mode = mode;
            assert!(apply_global_raw_action(ctrl_c, &mut app));
            assert!(app.should_quit, "Ctrl+C did not quit in {mode:?}");
        }
    }

    fn test_ctx() -> RunCtx {
        let (tx, rx) = mpsc::unbounded_channel();
        // Keep the receiver alive for the whole test; sends must not fail.
        std::mem::forget(rx);
        let client = Arc::new(ClickUpClient::new("token", "").unwrap());
        RunCtx::new(&Config::default(), client, tx)
    }

    #[tokio::test]
    async fn write_bindings_respect_modifier_ordering() {
        let mut ctx = test_ctx();
        let mut app = App::new(&Config::default(), false);

        // Ctrl+u is half-page-up, never undo.
        handle_key(
            key(
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            ),
            &mut app,
            &mut ctx,
        );
        assert_eq!(app.status_message, None);

        handle_key(
            key(KeyCode::Char('u'), KeyModifiers::NONE, KeyEventKind::Press),
            &mut app,
            &mut ctx,
        );
        assert_eq!(app.status_message.as_deref(), Some("Nothing to undo"));

        for binding in [
            key(KeyCode::Char('c'), KeyModifiers::NONE, KeyEventKind::Press),
            key(KeyCode::Char('P'), KeyModifiers::SHIFT, KeyEventKind::Press),
        ] {
            handle_key(binding, &mut app, &mut ctx);
            assert_eq!(
                app.status_message.as_deref(),
                Some("No task selected - nothing to change"),
                "{binding:?} did not reach the picker"
            );
            assert_eq!(app.input_mode, InputMode::Normal);
        }

        // Ctrl+c stays a quit, not a status picker.
        let mut quitting = App::new(&Config::default(), false);
        handle_key(
            key(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            ),
            &mut quitting,
            &mut ctx,
        );
        assert!(quitting.should_quit);
        assert_eq!(quitting.status_message, None);
    }

    #[test]
    fn search_treats_j_and_k_as_text_and_navigates_with_arrows_only() {
        let mut app = App::new(&Config::default(), false);
        app.start_search();

        handle_search_key(
            key(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Press),
            &mut app,
        );
        handle_search_key(
            key(KeyCode::Char('k'), KeyModifiers::NONE, KeyEventKind::Press),
            &mut app,
        );

        assert_eq!(app.search_query, "jk");
        assert_eq!(app.search_selected_index, 0);

        handle_search_key(
            key(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Press),
            &mut app,
        );
        assert_eq!(app.search_selected_index, 0, "no rows to move onto");
    }
}

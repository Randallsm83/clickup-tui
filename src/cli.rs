//! Command-line argument parsing.
//!
//! Hand-rolled: seven flags, no subcommands, exactly one flag with a value.
//! `clap` derive would pull ~10 crates to express what fits in this file.

/// Printed after any [`CliError`] message, matching the GNU convention.
pub const TRY_HINT: &str = "Try 'clickup-tui --help' for more information.";

/// Full `--help` output. Every flag below must stay in sync with [`parse`].
pub const HELP: &str = "\
clickup-tui - a TUI for organizing ClickUp tasks

Usage: clickup-tui [OPTIONS]

Options:
  -h, --help           Print this help text and exit
  -V, --version        Print version information and exit
      --setup          Run the interactive first-run setup wizard, then start
                       normally in the same process
      --token <TOKEN>  Non-interactive setup seed: supply the API token the
                       wizard would otherwise prompt for. Implies --setup.
                       This is NOT a per-run override of an existing config;
                       the wizard still validates the token, resolves the
                       workspace, and rewrites config.toml.
                       WARNING: the value is visible to other processes via the
                       process list and may land in your shell history, so
                       prefer interactive --setup unless you are scripting a
                       non-TTY environment such as CI.
      --offline        Skip all network access and show cached tasks read-only
      --show-user-id   Print the configured ClickUp user id and exit. Output is
                       the bare number plus a newline, so USER_ID=$(clickup-tui
                       --show-user-id) works
      --config-path    Print the path of config.toml and exit
";

/// `clickup-tui <version>`, for `--version`.
pub fn version() -> String {
    format!("clickup-tui {}", env!("CARGO_PKG_VERSION"))
}

/// A usage error. `main` prints `message`, then [`TRY_HINT`], and exits 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
}

/// What the invocation asked for, after precedence has been applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run {
        setup: bool,
        seed_token: Option<String>,
        offline: bool,
    },
    ShowUserId,
    ConfigPath,
    Help,
    Version,
}

/// Parse argv *without* the program name.
///
/// Repeated flags are accepted rather than rejected: the boolean flags are
/// idempotent, and a repeated `--token` keeps the last value, so a wrapper
/// script can append an override after a fixed prefix of arguments.
///
/// When several terminal actions are combined the highest-priority one wins:
/// `Help` > `Version` > `ConfigPath` > `ShowUserId`. An unrecognized argument
/// is an error regardless of what else is present.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Action, CliError> {
    let mut help = false;
    let mut show_version = false;
    let mut config_path = false;
    let mut show_user_id = false;
    let mut setup = false;
    let mut offline = false;
    let mut seed_token: Option<String> = None;

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => help = true,
            "-V" | "--version" => show_version = true,
            "--config-path" => config_path = true,
            "--show-user-id" => show_user_id = true,
            "--setup" => setup = true,
            "--offline" => offline = true,
            "--token" => seed_token = Some(require_token_value(args.next())?),
            other => match other.strip_prefix("--token=") {
                Some(value) => seed_token = Some(require_token_value(Some(value.to_string()))?),
                None => return Err(unrecognized(other)),
            },
        }
    }

    if help {
        return Ok(Action::Help);
    }
    if show_version {
        return Ok(Action::Version);
    }
    if config_path {
        return Ok(Action::ConfigPath);
    }
    if show_user_id {
        return Ok(Action::ShowUserId);
    }

    Ok(Action::Run {
        // A seed token is useless without the wizard that consumes it.
        setup: setup || seed_token.is_some(),
        seed_token,
        offline,
    })
}

/// A `--token` with no following argument, or an empty one, is a usage error:
/// silently running the wizard interactively instead would defeat the point of
/// the flag in a non-TTY environment.
fn require_token_value(value: Option<String>) -> Result<String, CliError> {
    match value {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(CliError {
            message: "clickup-tui: --token requires a value".to_string(),
        }),
    }
}

fn unrecognized(arg: &str) -> CliError {
    CliError {
        message: format!("clickup-tui: unrecognized option '{arg}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> Action {
        parse(args.iter().map(|s| s.to_string())).expect("expected a successful parse")
    }

    fn parse_err(args: &[&str]) -> String {
        parse(args.iter().map(|s| s.to_string()))
            .expect_err("expected a parse error")
            .message
    }

    fn run(setup: bool, seed_token: Option<&str>, offline: bool) -> Action {
        Action::Run {
            setup,
            seed_token: seed_token.map(|s| s.to_string()),
            offline,
        }
    }

    #[test]
    fn empty_argv_is_a_plain_run() {
        assert_eq!(parse_ok(&[]), run(false, None, false));
    }

    #[test]
    fn help_has_short_and_long_forms() {
        assert_eq!(parse_ok(&["-h"]), Action::Help);
        assert_eq!(parse_ok(&["--help"]), Action::Help);
    }

    #[test]
    fn version_has_short_and_long_forms() {
        assert_eq!(parse_ok(&["-V"]), Action::Version);
        assert_eq!(parse_ok(&["--version"]), Action::Version);
    }

    #[test]
    fn version_string_reports_the_crate_version() {
        assert_eq!(
            version(),
            format!("clickup-tui {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn show_user_id_and_config_path_map_to_their_actions() {
        assert_eq!(parse_ok(&["--show-user-id"]), Action::ShowUserId);
        assert_eq!(parse_ok(&["--config-path"]), Action::ConfigPath);
    }

    #[test]
    fn setup_flag_sets_setup_on_run() {
        assert_eq!(parse_ok(&["--setup"]), run(true, None, false));
    }

    #[test]
    fn offline_flag_sets_offline_on_run() {
        assert_eq!(parse_ok(&["--offline"]), run(false, None, true));
    }

    #[test]
    fn setup_and_offline_combine() {
        assert_eq!(parse_ok(&["--setup", "--offline"]), run(true, None, true));
    }

    #[test]
    fn token_accepts_a_separate_value() {
        assert_eq!(
            parse_ok(&["--token", "pk_1"]),
            run(true, Some("pk_1"), false)
        );
    }

    #[test]
    fn token_accepts_an_inline_value() {
        assert_eq!(parse_ok(&["--token=pk_1"]), run(true, Some("pk_1"), false));
    }

    #[test]
    fn token_implies_setup_without_the_setup_flag() {
        match parse_ok(&["--token", "pk_1"]) {
            Action::Run { setup, .. } => assert!(setup, "--token must imply --setup"),
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn last_token_wins() {
        assert_eq!(
            parse_ok(&["--token", "first", "--token=second"]),
            run(true, Some("second"), false)
        );
    }

    #[test]
    fn repeated_flags_are_accepted() {
        assert_eq!(
            parse_ok(&["--setup", "--setup", "--offline", "--offline"]),
            run(true, None, true)
        );
        assert_eq!(parse_ok(&["--help", "--help"]), Action::Help);
    }

    #[test]
    fn token_with_a_missing_value_is_an_error() {
        assert_eq!(
            parse_err(&["--token"]),
            "clickup-tui: --token requires a value"
        );
    }

    #[test]
    fn token_with_an_empty_value_is_an_error() {
        assert_eq!(
            parse_err(&["--token", ""]),
            "clickup-tui: --token requires a value"
        );
        assert_eq!(
            parse_err(&["--token="]),
            "clickup-tui: --token requires a value"
        );
    }

    #[test]
    fn an_unknown_flag_is_an_error_quoting_the_argument() {
        assert_eq!(
            parse_err(&["--nope"]),
            "clickup-tui: unrecognized option '--nope'"
        );
        assert_eq!(parse_err(&["-x"]), "clickup-tui: unrecognized option '-x'");
    }

    #[test]
    fn a_positional_argument_is_an_error() {
        assert_eq!(
            parse_err(&["tasks"]),
            "clickup-tui: unrecognized option 'tasks'"
        );
        assert_eq!(
            parse_err(&["--setup", "extra"]),
            "clickup-tui: unrecognized option 'extra'"
        );
    }

    #[test]
    fn an_unknown_flag_after_a_valid_one_still_errors() {
        assert_eq!(
            parse_err(&["--offline", "--nope"]),
            "clickup-tui: unrecognized option '--nope'"
        );
    }

    #[test]
    fn help_outranks_every_other_terminal_action() {
        assert_eq!(parse_ok(&["--version", "--help"]), Action::Help);
        assert_eq!(parse_ok(&["--config-path", "--help"]), Action::Help);
        assert_eq!(parse_ok(&["--show-user-id", "--help"]), Action::Help);
    }

    #[test]
    fn version_outranks_config_path_and_show_user_id() {
        assert_eq!(parse_ok(&["--config-path", "--version"]), Action::Version);
        assert_eq!(parse_ok(&["--show-user-id", "--version"]), Action::Version);
    }

    #[test]
    fn config_path_outranks_show_user_id() {
        assert_eq!(
            parse_ok(&["--show-user-id", "--config-path"]),
            Action::ConfigPath
        );
    }

    #[test]
    fn terminal_actions_outrank_run_flags() {
        assert_eq!(parse_ok(&["--setup", "--config-path"]), Action::ConfigPath);
        assert_eq!(
            parse_ok(&["--token", "pk_1", "--show-user-id"]),
            Action::ShowUserId
        );
    }

    #[test]
    fn help_text_documents_every_flag() {
        for flag in [
            "-h",
            "--help",
            "-V",
            "--version",
            "--setup",
            "--token",
            "--offline",
            "--show-user-id",
            "--config-path",
        ] {
            assert!(HELP.contains(flag), "HELP is missing {flag}");
        }
    }

    #[test]
    fn help_text_warns_about_the_token_flag() {
        assert!(
            HELP.contains("visible to other processes"),
            "HELP must warn that --token is visible to other processes"
        );
        assert!(
            HELP.contains("--setup"),
            "HELP must point at interactive --setup"
        );
        assert!(
            HELP.to_lowercase().contains("not a per-run override"),
            "HELP must say --token is not a per-run override"
        );
    }

    #[test]
    fn try_hint_points_at_help() {
        assert_eq!(TRY_HINT, "Try 'clickup-tui --help' for more information.");
    }
}

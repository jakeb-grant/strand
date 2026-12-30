//! The `strand` command line: the COMMANDS table, `dispatch` and `main`'s
//! body, in the library so a plugin binary answers every command as
//! `strand` does (docs/architecture.md, "Plugin builder"; decisions.md
//! m5-plugins). `main.rs` keeps `process_setup!` and `main`, which calls
//! [`main`] through `strand::Shell::builder().run()` (`plugin.rs`).

use std::io::IsTerminal;
use std::process::ExitCode;

use crate::cli;
use crate::logging::{to_stderr, to_stdout};
use strand_compiler::diagnostic::Style;

/// Subcommands the design commits to; each is served (`tool`, `one_shot`
/// or `run`).
const COMMANDS: &[(&str, &str)] = &[
    (
        "run",
        "run the config [dir] (default $XDG_CONFIG_HOME/strand; --demo: a built-in hello bar)",
    ),
    ("check", "check the config without running it [dir | file]"),
    ("fmt", "format .strand files in place [--check] [paths]"),
    ("watch", "stream reload events, faults and notices (--json)"),
    (
        "reload",
        "reload the config now (--hard also drops state that is not persisted)",
    ),
    (
        "get",
        "read an exported value, a settings field or a token ('$accent') (--json)",
    ),
    (
        "set",
        "write an exported value, a settings field or an rw service field (strand set theme.look mocha; audio.sink.volume +5%; '$accent' overlays a token)",
    ),
    (
        "toggle",
        "flip an exported boolean, a settings field or an rw service field (strand toggle audio.sink.muted)",
    ),
    (
        "call",
        "invoke a service action (strand call notifications.clear) (--json)",
    ),
    (
        "clear",
        "drop what strand set put over a token or a read-only settings file (strand clear '$accent')",
    ),
    (
        "new",
        "write a starter shell into [dir] (default $XDG_CONFIG_HOME/strand; refuses a non-empty dir)",
    ),
    (
        "export",
        "write the palette: json | base24 | --template <file> [--palette <expr>] [-o <file>]",
    ),
    (
        "compositor-rules",
        "print Hyprland layer rules for Strand's surfaces: its layer animations off, and blur behind those that ask for it",
    ),
    (
        "report",
        "dump compositor, protocols, scales, memory, GPU and frame stats (--json); with words (strand report the clock jumped), save a glitch report",
    ),
    (
        "replay",
        "replay a glitch report [report-dir] (default: the newest) and open its viewer, unless --no-open is given; needs strand-eval next to strand or on PATH",
    ),
];

/// Flags that stand in for a command (not COMMANDS rows: `dispatch` and
/// `main` take them before any command).
const OPTIONS: &[(&str, &str)] = &[
    (
        "--write-schemas",
        "for a binary built with plugin services: write their schemas, which strand check and the language server read",
    ),
    ("-V, --version", "print the version"),
];

/// The variables that address one shell (spec section 13): never passed
/// to a program the shell starts.
const ENVIRONMENT: &[(&str, &str)] = &[
    (
        "STRAND_SOCKET",
        "the shell's socket (default $XDG_RUNTIME_DIR/strand-<display>.sock)",
    ),
    (
        "STRAND_STATE_DIR",
        "the shell's state directory (default $XDG_STATE_HOME/strand)",
    ),
];

fn usage() -> String {
    let mut s = String::from("usage: strand <command> [args]\n\ncommands:\n");
    for (name, about) in COMMANDS {
        s.push_str(&format!("  {name:<18}{about}\n"));
    }
    s.push_str("\noptions:\n");
    for (name, about) in OPTIONS {
        s.push_str(&format!("  {name:<18}{about}\n"));
    }
    s.push_str("\nenvironment (not passed to programs the shell starts):\n");
    for (name, about) in ENVIRONMENT {
        s.push_str(&format!("  {name:<18}{about}\n"));
    }
    s
}

/// `strand run`'s usage.
const RUN_USAGE: &str = "usage: strand run [dir | --demo]";

/// The usage of each command in COMMANDS, which `strand <command> --help`
/// (or `-h`) prints on stdout.
fn command_usage(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "run" => RUN_USAGE,
        "check" => crate::check::USAGE,
        "fmt" => crate::fmt::USAGE,
        "watch" => crate::ipc::WATCH_USAGE,
        "reload" => crate::ipc::RELOAD_USAGE,
        "get" => crate::ipc::GET_USAGE,
        "set" => crate::ipc::SET_USAGE,
        "toggle" => crate::ipc::TOGGLE_USAGE,
        "call" => crate::ipc::CALL_USAGE,
        "clear" => crate::ipc::CLEAR_USAGE,
        "new" => crate::new::USAGE,
        "export" => crate::export::USAGE,
        "compositor-rules" => crate::rules::USAGE,
        "report" => crate::report::USAGE,
        "replay" => crate::report::replay::USAGE,
        _ => return None,
    })
}

/// `strand <command> --help`: the command's usage, when the first
/// argument after a command asks for it (`-h` or `--help`). Later in the
/// line it is the command's own to read (a value, a report's words).
fn help_asked(args: &[std::ffi::OsString]) -> Option<String> {
    let [cmd, flag, ..] = args else {
        return None;
    };
    if flag != "-h" && flag != "--help" {
        return None;
    }
    let usage = command_usage(cmd.to_str()?)?;
    let mut out = usage.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

/// `strand --version`: the package's version and the commit it was
/// built from (build.rs's `STRAND_COMMIT`, cut to 12 hex digits and
/// keeping `-dirty`; left out when `unknown`), after the channel CI
/// publishes it on when that is not a tagged release
/// (`STRAND_CHANNEL`, scripts/release/package.sh): `strand 0.2.1 (edge,
/// fe5a9463ace5)`, `strand 0.2.1 (fe5a9463ace5)`.
fn version(channel: Option<&str>, commit: &str) -> String {
    let v = env!("CARGO_PKG_VERSION");
    let short = match commit {
        "" | "unknown" => None,
        c => {
            let (hash, dirty) = c.split_once('-').unwrap_or((c, ""));
            let hash = hash.get(..12).unwrap_or(hash);
            Some(if dirty.is_empty() {
                hash.to_string()
            } else {
                format!("{hash}-{dirty}")
            })
        }
    };
    let channel = channel.filter(|c| !c.is_empty() && *c != "release");
    match (channel, short) {
        (Some(ch), Some(c)) => format!("strand {v} ({ch}, {c})\n"),
        (None, Some(c)) => format!("strand {v} ({c})\n"),
        (Some(ch), None) => format!("strand {v} ({ch})\n"),
        (None, None) => format!("strand {v}\n"),
    }
}

/// What a command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Print(String),
    /// `strand run --demo`.
    Demo,
    /// `strand run [dir]`.
    Run(Option<std::path::PathBuf>),
}

fn dispatch(args: &[String]) -> Result<Action, String> {
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => Ok(Action::Print(usage())),
        Some("-V" | "--version") => Ok(Action::Print(version(
            option_env!("STRAND_CHANNEL"),
            env!("STRAND_COMMIT"),
        ))),
        Some("run") if args[1..] == ["--demo"] => Ok(Action::Demo),
        Some("run") if args[1..].iter().any(|a| a == "--demo") => {
            Err("strand run --demo: takes no other arguments".into())
        }
        Some("run") => match &args[1..] {
            [] => Ok(Action::Run(None)),
            [dir] if !dir.starts_with('-') => Ok(Action::Run(Some(dir.into()))),
            _ => Err(RUN_USAGE.into()),
        },
        Some(cmd) => Err(format!("strand: unknown command `{cmd}`\n\n{}", usage())),
    }
}

/// A subcommand that reports through stderr text and a pass/fail flag.
type Tool = fn(&[String], Style) -> (String, bool);

fn tool(cmd: &str) -> Option<Tool> {
    match cmd {
        "check" => Some(cli::check),
        "fmt" => Some(cli::fmt),
        _ => None,
    }
}

/// A subcommand that prints its text on stdout, or why it failed on
/// stderr: the socket's commands, `new` and `compositor-rules` (printed
/// for the user to paste; never applied to the session).
type OneShot = fn(&[String]) -> Result<String, String>;

fn one_shot(cmd: &str) -> Option<OneShot> {
    Some(match cmd {
        "get" => cli::get_cli,
        "toggle" => cli::toggle_cli,
        "call" => cli::call_cli,
        "clear" => cli::clear_cli,
        "export" => cli::export_cli,
        "reload" => cli::reload_cli,
        "set" => cli::set_cli,
        "new" => cli::new_cli,
        "report" => cli::report_cli,
        "compositor-rules" => cli::compositor_rules,
        "watch" => |a| cli::watch_cli(a, &mut std::io::stdout()).map(|()| String::new()),
        _ => return None,
    })
}

/// (review) A program started by one that ignores its children's ends (a
/// session script, some launchers) ignores them too, and the kernel then
/// keeps no exit status: every action's command failed with "No child
/// processes".
fn wait_for_children() {
    // SAFETY: `SIG_DFL` runs no code of ours, and no other thread runs yet.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
}

/// `main`'s body: the idle hooks, then the command line.
pub fn main() -> ExitCode {
    wait_for_children();
    // (proc-keeper) The keeper strand starts for its actions' output, before
    // anything else.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == crate::run::KEEP_ARG)
    {
        return crate::run::keep();
    }
    // (review) So is the process that draws the SVGs; every other command
    // starts it when it has one to draw.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == crate::apart::ARG)
    {
        return crate::apart::main();
    }
    strand_render::image::draw_svgs_apart(crate::apart::APART);
    // A text worker that goes quiet after shaping keeps the allocator's
    // freed pages, which only its own thread can return: it trims as its
    // queue drains (decisions.md, wave4-exitMemory); so does the image
    // decoder.
    strand_text::set_idle_hook(cli::trim);
    strand_render::image::set_idle_hook(cli::trim);
    // `strand <command> --help`: its usage on stdout, as asked for.
    let raw: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(usage) = help_asked(&raw) {
        return print_out(&usage);
    }
    // (replay-owner) Handed off to `strand-eval`, which is not part of
    // the shell (`report::replay`), its arguments as they are: a path
    // need not be UTF-8.
    if std::env::args_os().nth(1).is_some_and(|a| a == "replay") {
        let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        return crate::report::replay::main(&rest);
    }
    // Every other command reads words: an argument that is not UTF-8 is
    // read with its bad bytes replaced, never a panic.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if args.first().is_some_and(|a| a == "--write-schemas") {
        return crate::plugin::write_schemas_main(&args[1..]);
    }
    if let Some(tool) = args.first().and_then(|a| tool(a)) {
        let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let style = if color { Style::Color } else { Style::Plain };
        // (review) These read a config that may be a stranger's.
        strand_core::limits::hold(match args[0].as_str() {
            "fmt" => "strand fmt",
            _ => "strand check",
        });
        let _work = strand_core::limits::working();
        let (text, ok) = tool(&args[1..], style);
        to_stderr(&text);
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if let Some(command) = args.first().and_then(|a| one_shot(a)) {
        // (review) It reads a config that may be a stranger's too.
        let _work = (args[0] == "compositor-rules").then(|| {
            strand_core::limits::hold("strand compositor-rules");
            strand_core::limits::working()
        });
        return match command(&args[1..]) {
            Ok(text) => print_out(&text),
            Err(e) => {
                to_stderr(&format!("strand {}: {e}\n", args[0]));
                ExitCode::FAILURE
            }
        };
    }
    let action = dispatch(&args);
    if matches!(action, Ok(Action::Demo | Action::Run(_))) {
        strand_services::child::more_files();
    }
    match action {
        Ok(Action::Print(out)) => print_out(&out),
        Ok(Action::Demo) => {
            let log = cli::LogConfig::from_env();
            log.install();
            match cli::demo(&log) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    to_stderr(&format!("strand run: {err}\n"));
                    ExitCode::FAILURE
                }
            }
        }
        Ok(Action::Run(dir)) => {
            let log = cli::LogConfig::from_env();
            log.install();
            let dir = dir.or_else(|| {
                cli::default_dir(
                    std::env::var_os("XDG_CONFIG_HOME"),
                    std::env::var_os("HOME"),
                )
            });
            let Some(dir) = dir else {
                to_stderr("strand run: no config directory (set XDG_CONFIG_HOME or HOME)\n");
                return ExitCode::FAILURE;
            };
            match cli::run(&dir, &log) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    to_stderr(&format!("strand run: {err}\n"));
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            to_stderr(&format!("{err}\n"));
            ExitCode::FAILURE
        }
    }
}

/// A command's output on stdout: success, also when the reader closed
/// early (`strand ... | head`); a failure only for another write error.
fn print_out(text: &str) -> ExitCode {
    match to_stdout(text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            to_stderr(&format!("strand: cannot write the output: {e}\n"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Action, String> {
        dispatch(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    /// (install) The version names the commit, and a published edge
    /// build its channel.
    #[test]
    fn the_version_names_the_commit_and_the_channel() {
        let v = env!("CARGO_PKG_VERSION");
        let full = "a764f45c0d1e2f3a4b5c6d7e8f9012345678abcd";
        assert_eq!(
            version(Some("edge"), full),
            format!("strand {v} (edge, a764f45c0d1e)\n")
        );
        assert_eq!(
            version(Some("release"), full),
            format!("strand {v} (a764f45c0d1e)\n")
        );
        assert_eq!(
            version(None, &format!("{full}-dirty")),
            format!("strand {v} (a764f45c0d1e-dirty)\n")
        );
        assert_eq!(version(None, "unknown"), format!("strand {v}\n"));
        assert_eq!(version(Some(""), ""), format!("strand {v}\n"));
    }

    #[test]
    fn help_lists_every_command() {
        let Action::Print(out) = run(&[]).unwrap() else {
            panic!("help prints");
        };
        for (name, ..) in COMMANDS {
            assert!(out.contains(name), "help is missing `{name}`");
        }
        // The flags a plugin author and a script need, though no row.
        assert!(
            out.contains(
                "\noptions:\n  --write-schemas   for a binary built with plugin services: write"
            ),
            "{out}"
        );
        assert!(out.contains("-V, --version"), "{out}");
        // The variables that pick a second shell's socket and state.
        assert!(out.contains("\n  STRAND_SOCKET "), "{out}");
        assert!(out.contains("\n  STRAND_STATE_DIR "), "{out}");
    }

    /// Every command the help lists is served: `run`, a tool or a
    /// one-shot (none answers "not implemented yet" any more).
    #[test]
    fn known_commands_are_all_served() {
        for (name, ..) in COMMANDS {
            assert!(
                *name == "run"
                    || *name == "replay"
                    || tool(name).is_some()
                    || one_shot(name).is_some(),
                "`strand {name}` is listed but not served"
            );
        }
    }

    #[test]
    fn run_demo_is_the_m0_bar() {
        assert_eq!(run(&["run", "--demo"]).unwrap(), Action::Demo);
        assert_eq!(run(&["run"]).unwrap(), Action::Run(None));
        assert_eq!(
            run(&["run", "conf"]).unwrap(),
            Action::Run(Some("conf".into()))
        );
        assert!(run(&["run", "--demo", "x"]).is_err());
        assert!(run(&["run", "a", "b"]).is_err());
    }

    /// (strand-fixes) Every command answers `--help` and `-h` as its
    /// first argument with its own usage; later in the line, or for no
    /// command, it is not help.
    #[test]
    fn every_command_has_its_help() {
        let os = |a: &[&str]| a.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        for (name, ..) in COMMANDS {
            for flag in ["--help", "-h"] {
                let usage = help_asked(&os(&[name, flag]))
                    .unwrap_or_else(|| panic!("`strand {name} {flag}` is no help"));
                assert!(
                    usage.starts_with(&format!("usage: strand {name}")),
                    "{name}: {usage}"
                );
                assert!(usage.ends_with('\n'), "{name}: {usage:?}");
            }
        }
        assert_eq!(help_asked(&os(&["set", "a.b", "--help"])), None);
        assert_eq!(help_asked(&os(&["frobnicate", "--help"])), None);
        assert_eq!(help_asked(&os(&["--help"])), None);
    }

    /// (review) Started with its children's ends ignored, it hears of them
    /// all the same. In a process of its own: this test runs itself again.
    #[test]
    fn a_childs_end_is_heard_whoever_started_strand() {
        if std::env::var_os("STRAND_SIGCHLD_CASE").is_some() {
            // SAFETY: only this process's own handling of the signal.
            unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
            assert!(std::process::Command::new("true").status().is_err());
            wait_for_children();
            assert!(
                std::process::Command::new("true")
                    .status()
                    .is_ok_and(|s| s.success())
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "entry::tests::a_childs_end_is_heard_whoever_started_strand",
            ])
            .env("STRAND_SIGCHLD_CASE", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }

    #[test]
    fn unknown_commands_fail() {
        assert!(
            run(&["frobnicate"])
                .unwrap_err()
                .contains("unknown command `frobnicate`")
        );
    }
}

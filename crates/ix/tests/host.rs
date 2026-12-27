// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise the standalone IX host through its native entry point.

#![forbid(unsafe_code)]
#![allow(
    clippy::expect_used,
    reason = "a failed command or decode is a test failure"
)]

use std::path::Path;
use std::process::{Command, Output};

use ix_cli_kit::Outcome;
use ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND;
use ix_cli_kit::version::Agreement;
use ix_trace_rs::trace;
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_ix");
const BASELINE: &str = include_str!("../../../tests/compatibility/argv.tsv");

fn ix(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run built ix")
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("IX output is UTF-8")
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn diagnostic(output: &Output, code: u8, kind: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(i32::from(code)),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(output.stdout, b"");
    assert!(!output.stderr.contains(&0x1b));
    let json: Value = serde_json::from_slice(&output.stderr).expect("one JSON diagnostic");
    assert_eq!(field(&json, "kind"), Some(kind));
    assert_eq!(field(&json, "severity"), Some("error"));
    json
}

#[trace("FR-053-AC-5", "FR-066-AC-7", "FR-069-AC-1")]
#[test]
fn init_without_provider_programs_and_unconfirmed_down_refuse_before_cluster_effects()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("sentinel-kubeconfig");
    std::fs::write(&config, b"do not touch this fixture")?;
    for (args, kind) in [
        (&["local", "init"][..], "cluster_provider_failed"),
        (&["local", "cluster", "down"], "cluster_unavailable"),
    ] {
        let output = Command::new(BIN)
            .env_clear()
            .arg("--diagnostics-format=json")
            .arg("--config-root")
            .arg(root.path())
            .args(args)
            .env("HOME", root.path())
            .env("KUBECONFIG", &config)
            .env("PATH", root.path().join("no-provider-in-this-path"))
            .env("IX_GHCR_TOKEN", "fixture-registry-credential")
            .output()?;
        diagnostic(&output, 1, kind);
        assert_eq!(std::fs::read(&config)?, b"do not touch this fixture");
        assert!(!root.path().join(".cache/ix/cluster-locks").exists());
    }
    Ok(())
}

#[trace("FR-065-AC-1", "FR-071-AC-1")]
#[test]
fn cluster_status_aliases_apply_the_same_target_validation()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    for route in [&["local", "cluster", "status"][..], &["local", "status"]] {
        let output = Command::new(BIN)
            .arg("--diagnostics-format=json")
            .args(route)
            .env("HOME", root.path())
            .env("PATH", root.path().join("no-provider-in-this-path"))
            .env("IX_KIND_CLUSTER_NAME", "--unsafe")
            .output()?;
        diagnostic(&output, 1, "cluster_invalid");
        assert!(!root.path().join(".cache/ix/cluster-locks").exists());
    }
    Ok(())
}

#[trace("FR-047-AC-1", "FR-047-AC-14")]
#[test]
fn registers_all_baseline_builtin_routes_and_flags() {
    let mut missing_flags = Vec::new();
    for row in BASELINE.lines() {
        let mut cells = row.split('\t');
        let route = cells.next().expect("baseline route");
        if matches!(route, "login" | "logout" | "whoami") {
            continue;
        }
        let _usage = cells.next().expect("baseline usage");
        let flags = cells.next().expect("baseline flag spellings");
        let args = route
            .split_whitespace()
            .chain(["--help"])
            .collect::<Vec<_>>();
        let output = ix(&args);
        assert!(output.status.success(), "{route}: {}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{route}");
        let help = text(&output.stdout);
        assert!(help.contains(&format!("ix {route}")), "{route}: {help}");
        for flag in flags.split([';', ',']).map(str::trim) {
            let spelling = flag.split('=').next().expect("baseline flag spelling");
            if !help
                .split_whitespace()
                .any(|word| word.trim_end_matches(',') == spelling)
            {
                missing_flags.push(format!("{route} lacks {spelling}"));
            }
        }
    }
    assert!(missing_flags.is_empty(), "{}", missing_flags.join("\n"));
}

#[trace(
    "FR-047-AC-1",
    "FR-047-AC-2",
    "FR-049-AC-7",
    "FR-162-AC-6",
    "FR-161-AC-6",
    "FR-054-AC-4"
)]
#[test]
fn aliases_use_the_same_native_route_and_validation() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    // No provider program, terminal or valid registry organization is reachable from here.
    let refused = |args: &[&str], kind: &str| -> Result<Value, std::io::Error> {
        let output = Command::new(BIN)
            .env_clear()
            .arg("--diagnostics-format=json")
            .args(args)
            .env("HOME", root.path())
            .env("PATH", root.path().join("no-provider-in-this-path"))
            .env("IX_ORG", "not a registry organization")
            .output()?;
        let code = if kind == "deploy_invalid" {
            Outcome::Invalid.code()
        } else {
            1
        };
        Ok(diagnostic(&output, code, kind))
    };
    for (alias, canonical, kind) in [
        (
            &["up", "demo", "--src"][..],
            &["local", "up", "demo", "--src"][..],
            "cluster_provider_failed",
        ),
        (&["down"], &["local", "halt"], "deploy_unavailable"),
        (&["list"], &["local", "list"], "deploy_invalid"),
    ] {
        assert_eq!(refused(alias, kind)?, refused(canonical, kind)?);
    }
    for args in [
        vec!["list", "--role", "not-a-role"],
        vec!["local", "list", "--role", "not-a-role"],
    ] {
        let output = ix(&[&["--diagnostics-format=json"][..], &args].concat());
        diagnostic(&output, Outcome::Invalid.code(), "invalid_invocation");
    }
    Ok(())
}

#[trace("FR-047-AC-2", "FR-054-AC-4", "FR-114-AC-2")]
#[test]
fn named_image_selection_is_required_before_either_alias_resolves_a_provider() {
    for route in [vec!["up"], vec!["local", "up"]] {
        for preview in [&[][..], &["--plan"][..]] {
            let options = [route.as_slice(), &["--diagnostics-format=json"], preview].concat();
            for selection in [
                &[][..],
                &["all"][..],
                &["demo", "--namespace", "bad/name"][..],
            ] {
                let result = ix(&[options.as_slice(), selection].concat());
                diagnostic(&result, Outcome::Invalid.code(), "deploy_invalid");
            }
        }
    }
}

#[trace("FR-047-AC-2", "FR-047-AC-5", "FR-047-AC-14", "FR-214-AC-1")]
#[test]
fn separates_unknown_invalid_and_inactive_commands_without_echoing_input() {
    let output = ix(&["--diagnostics-format=json", "unsupported-route"]);
    diagnostic(&output, RESERVED_COMMAND_NOT_FOUND, "command_not_found");

    let output = ix(&["local", "cluster", "up", "--diagnostics-format=json"]);
    assert_eq!(
        output.status.code(),
        Some(i32::from(RESERVED_COMMAND_NOT_FOUND))
    );
    assert!(text(&output.stderr).contains("ix local init"));

    let output = ix(&[
        "config",
        "set",
        "--fixture-value=omit-this-secret",
        "--diagnostics-format",
        "json",
    ]);
    diagnostic(&output, Outcome::Invalid.code(), "invalid_invocation");
    assert!(!text(&output.stderr).contains("omit-this-secret"));

    let output = ix(&[
        "--diagnostics-format=json",
        "local",
        "auth",
        "config",
        "password-reset",
        "set",
        "email",
        "--rollout-timeout",
        "not-an-integer",
    ]);
    diagnostic(&output, Outcome::Invalid.code(), "invalid_invocation");

    for route in ["flow", "login", "logout", "whoami"] {
        let output = ix(&["--diagnostics-format=json", route, "--help"]);
        let json = diagnostic(&output, Outcome::Refused.code(), "provider_unavailable");
        assert_eq!(field(&json, "subject"), Some(route));
        assert!(
            field(&json, "remedy").is_some_and(|remedy| remedy.contains("ix install agent-ix/"))
        );
    }
}

#[trace("FR-047-AC-2", "FR-047-AC-5", "FR-047-AC-14", "FR-214-AC-1")]
#[test]
fn renders_offline_help_completion_and_version() {
    let missing_root = std::env::temp_dir().join(format!("ix-host-help-{}", std::process::id()));
    assert!(!missing_root.exists(), "test needs an unused config root");
    for args in [vec!["--help"], vec!["completion", "bash"]] {
        let output = Command::new(BIN)
            .args(["--config-root"])
            .arg(&missing_root)
            .args(&args)
            .output()
            .expect("run offline surface");
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(output.stderr, b"");
        assert!(!output.stdout.contains(&0x1b));
        let stdout = text(&output.stdout);
        for name in ["local", "tunnel", "config", "secrets", "elements"] {
            assert!(stdout.contains(name), "{name} is missing from {args:?}");
        }
        for name in ["login", "logout", "whoami", "flow"] {
            assert!(
                !stdout
                    .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                    .any(|word| word == name),
                "{name} is advertised by {args:?}"
            );
        }
    }
    assert!(!missing_root.exists());

    let cluster = ix(&["local", "cluster", "--help"]);
    assert!(cluster.status.success());
    let help = text(&cluster.stdout);
    for command in ["down", "refresh-cert", "start", "status", "stop"] {
        assert!(
            help.lines().any(|line| {
                line.trim_start()
                    .starts_with(&format!("local cluster {command} "))
            }),
            "{command} is missing from {help}"
        );
    }
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("local cluster up "))
    );
    let explicit = ix(&["help", "local", "cluster"]);
    assert!(explicit.status.success());
    assert_eq!(explicit.stdout, cluster.stdout);

    let report = Agreement::new()
        .surface("manifest", env!("CARGO_PKG_VERSION"))
        .command("--version", Path::new(BIN), &["--version"])
        .command("version", Path::new(BIN), &["version"])
        .assert_agreed();
    assert_eq!(report.version, env!("CARGO_PKG_VERSION"));

    let output = ix(&["version", "--json"]);
    assert!(output.status.success());
    assert_eq!(output.stderr, b"");
    let json: Value = serde_json::from_slice(&output.stdout).expect("version result JSON");
    assert_eq!(field(&json, "version"), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(field(&json, "revision"), Some(env!("IX_SOURCE_REVISION")));
    assert_eq!(field(&json, "source_state"), Some(env!("IX_SOURCE_STATE")));
    let module_format = if cfg!(feature = "catalog-writer") {
        2
    } else {
        1
    };
    assert_eq!(
        json.get("state_formats"),
        Some(&serde_json::json!({
            "catalog-sources": 1,
            "module-authority": module_format,
            "module-generations": module_format,
            "tunnel-exposures": 1,
        }))
    );
}

#[trace("FR-047-AC-13")]
#[test]
fn standalone_update_reports_its_channel_and_rejects_an_npm_registry() {
    for args in [vec!["update"], vec!["update", "--check"]] {
        let output = ix(&args);
        assert!(output.status.success());
        assert_eq!(output.stderr, b"");
        assert!(text(&output.stdout).contains("https://github.com/agent-ix/ix-cli/releases"));
    }
    let output = ix(&[
        "--diagnostics-format=json",
        "update",
        "--check",
        "--registry",
        "https://invalid.example",
    ]);
    diagnostic(&output, Outcome::Invalid.code(), "invalid_invocation");
}

#[cfg(unix)]
#[trace("FR-048-AC-5", "FR-048-AC-12", "FR-051-AC-4")]
#[test]
fn help_uses_the_actual_stdout_terminal_width() -> std::io::Result<()> {
    let (help, terminal) = run_in_terminal(&["--help"], false, 40)?;
    assert!(help.status.success());
    assert_eq!(terminal, b"");
    assert!(text(&help.stdout).contains("\nUSAGE\n  $ ix"));
    assert!(!help.stdout.contains(&0x1b));

    for (args, usage, headings) in [
        (
            &["--help"][..],
            "ix",
            &[
                "VERSION",
                "USAGE",
                "FLAGS",
                "GLOBAL FLAGS",
                "TOPICS",
                "COMMANDS",
            ][..],
        ),
        (
            &["local", "cluster", "--help"][..],
            "ix local cluster",
            &["USAGE", "FLAGS", "GLOBAL FLAGS", "COMMANDS"][..],
        ),
        (
            &["local", "init", "--help"][..],
            "ix local init",
            &["USAGE", "FLAGS", "GLOBAL FLAGS"][..],
        ),
    ] {
        for width in [40, 80] {
            let (output, terminal) = run_in_terminal(args, true, width)?;
            assert!(output.status.success(), "{args:?}");
            assert!(output.stderr.is_empty(), "{args:?}");
            let help = text(&terminal);
            assert!(
                help.lines()
                    .all(|line| line.chars().count() <= usize::from(width)),
                "{help}"
            );
            assert!(help.contains(&format!("  $ {usage}")), "{help}");
            assert_eq!(
                help.lines()
                    .filter(|line| headings.contains(line))
                    .collect::<Vec<_>>(),
                headings
            );
            let globals = help
                .lines()
                .skip_while(|line| *line != "GLOBAL FLAGS")
                .skip(1)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert!(
                globals
                    .iter()
                    .any(|line| line.starts_with("  --config-root")),
                "{help}"
            );
            let expected_indent = if width == 40 {
                4
            } else {
                globals
                    .iter()
                    .find_map(|line| line.find("Override the IX"))
                    .unwrap_or(0)
            };
            assert!(expected_indent >= 4);
            assert!(
                globals
                    .iter()
                    .filter(|line| !line.starts_with("  --"))
                    .all(|line| line.len() - line.trim_start().len() == expected_indent),
                "{help}"
            );
        }
    }

    let (wide, _) = run_in_terminal(&["local", "init", "--help"], false, 40)?;
    assert!(wide.status.success());
    let (narrow, terminal) = run_in_terminal(&["local", "init", "--help"], true, 40)?;
    assert!(narrow.status.success());
    assert_eq!(narrow.stderr, b"");
    let help = text(&terminal);
    assert!(
        help.lines().all(|line| line.chars().count() <= 40),
        "{help}"
    );
    for flag in [
        "--skip-auth",
        "--reconfigure-credentials",
        "--include-tag",
        "--exclude-tag",
        "--config-root",
    ] {
        assert!(help.contains(flag), "{flag} missing from {help}");
    }
    Ok(())
}

#[cfg(unix)]
#[trace("FR-048-AC-7", "FR-048-AC-12", "FR-051-AC-4")]
#[test]
fn mixed_terminals_preserve_result_and_diagnostic_modes() -> Result<(), Box<dyn std::error::Error>>
{
    let (unknown, terminal) = run_in_terminal(&["local", "cluster", "up"], false, 80)?;
    assert_eq!(
        unknown.status.code(),
        Some(i32::from(RESERVED_COMMAND_NOT_FOUND))
    );
    assert_eq!(unknown.stdout, b"");
    let failure = text(&terminal);
    assert!(failure.contains("\x1b[38;5;167m⊗"));
    assert_eq!(failure.matches("ix local init").count(), 1);
    assert!(failure.contains("Try: ix local init"));

    let (machine, terminal) = run_in_terminal(
        &["local", "cluster", "up", "--diagnostics-format=json"],
        false,
        80,
    )?;
    assert_eq!(
        machine.status.code(),
        Some(i32::from(RESERVED_COMMAND_NOT_FOUND))
    );
    assert!(!terminal.contains(&0x1b));
    let record: Value = serde_json::from_slice(&terminal)?;
    assert_eq!(field(&record, "kind"), Some("command_not_found"));
    assert_eq!(field(&record, "remedy"), Some("ix local init"));

    let (version, terminal) = run_in_terminal(&["version", "--json"], false, 80)?;
    assert!(version.status.success());
    assert_eq!(terminal, b"");
    assert_eq!(version.stdout, ix(&["version", "--json"]).stdout);

    for args in [
        &["version", "--invalid-fixture", "--json"][..],
        &[
            "--config-root",
            "fixture",
            "version",
            "--json",
            "--invalid-fixture",
        ],
    ] {
        let (invalid, terminal) = run_in_terminal(args, false, 80)?;
        assert_eq!(
            invalid.status.code(),
            Some(i32::from(Outcome::Invalid.code()))
        );
        assert_eq!(invalid.stdout, b"");
        assert!(!terminal.contains(&0x1b));
        assert!(
            text(&terminal).starts_with("error: Unrecognized option"),
            "{args:?}: {:?}",
            text(&terminal)
        );
    }
    let (invalid, terminal) = run_in_terminal(
        &[
            "version",
            "--invalid-fixture",
            "--json",
            "--diagnostics-format=json",
        ],
        false,
        80,
    )?;
    assert_eq!(
        invalid.status.code(),
        Some(i32::from(Outcome::Invalid.code()))
    );
    assert_eq!(invalid.stdout, b"");
    assert!(!terminal.contains(&0x1b));
    assert_eq!(
        field(&serde_json::from_slice(&terminal)?, "kind"),
        Some("invalid_invocation")
    );
    Ok(())
}

#[cfg(unix)]
fn run_in_terminal(
    args: &[&str],
    tty_stdout: bool,
    columns: u16,
) -> std::io::Result<(Output, Vec<u8>)> {
    use nix::pty::{Winsize, openpty};
    use std::fs::File;
    use std::io::Read as _;
    use std::process::Stdio;

    let pty = openpty(
        Some(&Winsize {
            ws_row: 24,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }),
        None,
    )?;
    let slave = File::from(pty.slave);
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if tty_stdout {
        command.stdout(Stdio::from(slave));
    } else {
        command.stderr(Stdio::from(slave));
    }
    let child = command.spawn()?;
    drop(command);
    let reader = std::thread::spawn(move || {
        let mut terminal = Vec::new();
        match File::from(pty.master).read_to_end(&mut terminal) {
            Ok(_) => Ok(terminal),
            Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {
                Ok(terminal)
            }
            Err(error) => Err(error),
        }
    });
    let output = child.wait_with_output()?;
    let terminal = reader
        .join()
        .map_err(|_| std::io::Error::other("PTY reader failed"))??;
    Ok((output, terminal))
}

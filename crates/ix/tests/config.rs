// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise configuration through the assembled host and the pinned npm oracle.

#![allow(clippy::expect_used, reason = "failed fixture IO fails the test")]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_cli_kit::Outcome;
use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_ix");

struct Fixture(TempDir);

impl Fixture {
    fn new() -> std::io::Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }

    fn path(&self, location: &str) -> PathBuf {
        self.0.path().join(location)
    }

    fn root(&self) -> PathBuf {
        self.path("settings with spaces")
    }

    fn user_file(&self, location: &str, value: &str) -> std::io::Result<PathBuf> {
        file(&self.root().join(location), value)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        self.environment(&mut command);
        command.arg("--diagnostics-format=json");
        command
    }

    fn environment(&self, command: &mut Command) {
        command
            .env_clear()
            .current_dir(self.0.path())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("xdg"))
            .env("IX_CONFIG_ROOT", self.root())
            .env("NO_COLOR", "1");
    }

    fn ix(&self, args: &[&str]) -> std::io::Result<Output> {
        self.command().args(args).output()
    }
}

fn file(path: &Path, value: &str) -> std::io::Result<PathBuf> {
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    let mut options = fs::File::options();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        directories.mode(0o700);
        options.mode(0o600);
    }
    directories.create(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
    std::io::Write::write_all(&mut options.open(path)?, value.as_bytes())?;
    Ok(path.into())
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("UTF-8 output")
}

fn success(output: &Output) -> &str {
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(output.stderr.as_slice(), b"", "{}", text(&output.stderr));
    assert!(!output.stdout.contains(&0x1b));
    text(&output.stdout)
}

fn assert_error(output: &Output, outcome: Outcome, kind: &str, reason: &str) {
    assert_eq!(
        output.status.code(),
        Some(i32::from(outcome.code())),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"");
    let diagnostic: Value = serde_json::from_slice(&output.stderr).expect("one machine diagnostic");
    assert_eq!(diagnostic.get("kind").and_then(Value::as_str), Some(kind));
    assert_eq!(
        diagnostic.get("reason").and_then(Value::as_str),
        Some(reason)
    );
}

#[trace("FR-077-AC-1", "FR-047-AC-1", "FR-049-AC-2", "FR-049-AC-7")]
#[test]
fn config_get_and_set_keep_native_value_and_failure_semantics() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let help = fixture.ix(&["config", "set", "--help"])?;
    assert!(
        success(&help).lines().any(|line| line.starts_with("  $ ")
            && line.ends_with("<PLUGINORKEY> <KEYORVALUE> [VALUE]..."))
    );
    let missing = fixture.ix(&["config", "set", "logLevel"])?;
    assert_eq!(
        missing.status.code(),
        Some(i32::from(Outcome::Invalid.code()))
    );
    assert_eq!(missing.stdout.as_slice(), b"");
    assert!(text(&missing.stderr).contains("invalid_invocation"));
    let absent = fixture.ix(&["config", "get", "auth.expiresAt"])?;
    assert!(success(&absent).contains("core.auth.expiresAt is unset"));
    assert!(!fixture.root().exists());
    let write = fixture.ix(&["config", "set", "logLevel", "warn"])?;
    assert!(success(&write).contains("Set core.logLevel"));
    let read = fixture.ix(&["config", "get", "logLevel"])?;
    assert!(success(&read).contains("warn"));
    assert!(success(&read).contains("user"));
    let write = fixture.ix(&[
        "config",
        "set",
        "local",
        "cluster.defaultTags",
        r#"["ix-data","ix-core"]"#,
        "ignored",
    ])?;
    assert!(success(&write).contains("Set local.cluster.defaultTags"));
    let read = fixture.ix(&["config", "get", "local", "cluster.defaultTags"])?;
    assert!(success(&read).contains(r#"["ix-data","ix-core"]"#));
    assert_error(
        &fixture.ix(&["config", "get", "unregistered", "key"])?,
        Outcome::Invalid,
        "config_namespace_unknown",
        "unknown_namespace",
    );
    let rejected = fixture.ix(&[
        "config",
        "set",
        "local",
        "cluster.defaultTags",
        "INVALID-SENTINEL",
    ])?;
    assert_error(
        &rejected,
        Outcome::Invalid,
        "config_invalid",
        "invalid_field",
    );
    assert!(!text(&rejected.stderr).contains("INVALID-SENTINEL"));
    Ok(())
}

#[trace("FR-075-AC-1", "FR-077-AC-3", "FR-051-AC-1")]
#[test]
fn config_doctor_and_get_report_the_same_origins_and_sanitized_incidents()
-> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    fixture.user_file("config.yaml", "theme: light\n")?;
    file(&fixture.path(".ix/config.yaml"), "theme: dark\n")?;
    let unregistered = fixture.user_file("config.d/unknown.yaml", "[UNREADABLE-UNKNOWN\n")?;
    for (flags, value, origin) in [
        (&[][..], "dark", "project"),
        (&["--no-project-config"][..], "light", "user"),
    ] {
        let mut command = fixture.command();
        let read = command
            .args(["config", "get", "theme"])
            .args(flags)
            .output()?;
        assert!(success(&read).contains(value));
        assert!(
            success(&read)
                .lines()
                .any(|line| line.contains("Origin") && line.contains(origin))
        );
        let doctor = fixture.ix(&[&["config", "doctor"][..], flags].concat())?;
        assert!(
            success(&doctor)
                .lines()
                .any(|line| line.contains("core.theme")
                    && line.contains(&format!("origin: {origin}")))
        );
        assert!(success(&doctor).contains("unregistered file"));
        assert!(!success(&doctor).contains("UNREADABLE-UNKNOWN"));
    }
    let alternate = fixture.path("explicit configuration root");
    file(&alternate.join("config.yaml"), "theme: dark\n")?;
    let overridden = fixture
        .command()
        .args([
            "config",
            "get",
            "theme",
            "--no-project-config",
            "--config-root",
        ])
        .arg(alternate)
        .output()?;
    assert!(
        success(&overridden)
            .lines()
            .any(|line| line.contains("core.theme") && line.contains("dark"))
    );
    let original = "extra: CREDENTIAL-SENTINEL\n";
    let core = fixture.user_file("config.yaml", original)?;
    let rejected = fixture.ix(&["config", "set", "theme", "auto", "--no-project-config"])?;
    assert_error(
        &rejected,
        Outcome::Invalid,
        "config_invalid",
        "invalid_field",
    );
    assert!(text(&rejected.stderr).contains("ix config edit"));
    assert_eq!(fs::read_to_string(&core)?, original);
    let doctor = fixture.ix(&["config", "doctor"])?;
    assert_eq!(
        doctor.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    assert!(text(&doctor.stdout).contains("unregistered file"));
    assert!(text(&doctor.stderr).contains("config_invalid"));
    assert!(!text(&doctor.stdout).contains("CREDENTIAL-SENTINEL"));
    assert!(!text(&doctor.stderr).contains("CREDENTIAL-SENTINEL"));
    assert_eq!(fs::read_to_string(unregistered)?, "[UNREADABLE-UNKNOWN\n");
    Ok(())
}

#[cfg(unix)]
#[trace("FR-075-AC-7")]
#[test]
fn a_settings_file_that_others_can_read_is_named_before_the_command() -> Result<(), Box<dyn Error>>
{
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new()?;
    let settings = fixture.user_file("config.yaml", "theme: light\n")?;
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o644))?;
    let read = fixture.ix(&["config", "get", "theme"])?;
    assert!(read.status.success(), "{}", text(&read.stderr));
    assert!(!text(&read.stdout).contains("light"));
    let warning: Value = serde_json::from_slice(&read.stderr)?;
    for (field, expected) in [
        ("kind", "settings_ignored"),
        ("reason", "unsafe_permissions"),
        ("path", settings.to_str().ok_or("a path is not text")?),
    ] {
        assert_eq!(warning.get(field).and_then(Value::as_str), Some(expected));
    }
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600))?;
    assert!(success(&fixture.ix(&["config", "get", "theme"])?).contains("light"));
    Ok(())
}

#[cfg(unix)]
#[trace("FR-075-AC-8")]
#[test]
fn a_local_command_names_only_the_cluster_settings_that_it_cannot_use() -> Result<(), Box<dyn Error>>
{
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new()?;
    let core = fixture.user_file("config.yaml", "theme: light\n")?;
    let local = fixture.user_file("config.d/local.yaml", "domain: {}\n")?;
    for path in [&core, &local] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    }
    // Without kind or kubectl the command itself cannot reach a cluster.
    let status = fixture
        .command()
        .args(["local", "status"])
        .env("PATH", "")
        .output()?;
    let mut ignored = Vec::new();
    for line in text(&status.stderr).lines() {
        let record: Value = serde_json::from_str(line)?;
        if record.get("kind").and_then(Value::as_str) == Some("settings_ignored") {
            ignored.push(record);
        }
    }
    let [record] = ignored.as_slice() else {
        return Err(format!("one warning is expected: {ignored:?}").into());
    };
    for (field, expected) in [
        ("subject", "local"),
        ("reason", "unsafe_permissions"),
        ("path", local.to_str().ok_or("a path is not text")?),
    ] {
        assert_eq!(record.get(field).and_then(Value::as_str), Some(expected));
    }
    Ok(())
}

#[cfg(unix)]
#[trace("FR-077-AC-2", "FR-076-AC-3")]
#[test]
fn config_edit_prefers_visual_and_changes_the_staged_document() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let file = fixture.user_file("config.yaml", "theme: invalid\n")?;
    let output = fixture
        .command()
        .args(["config", "edit"])
        .env("VISUAL", "sed -i.bak s/invalid/dark/")
        .env("EDITOR", "false")
        .output()?;
    assert!(success(&output).contains("Validated."));
    assert_eq!(fs::read_to_string(&file)?, "theme: dark\n");
    assert_eq!(fixture.root().read_dir()?.count(), 1);
    let failure = fixture
        .command()
        .args(["config", "edit"])
        .env("EDITOR", "false")
        .output()?;
    assert_error(
        &failure,
        Outcome::Refused,
        "config_editor_failed",
        "editor_failed",
    );
    assert_eq!(fs::read_to_string(file)?, "theme: dark\n");
    Ok(())
}

#[trace("FR-076-AC-4", "FR-047-AC-3")]
#[test]
#[ignore = "requires the pinned npm launcher from the compatibility replay instructions"]
fn config_yaml_round_trips_with_the_pinned_npm_binary() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let node = std::env::var_os("IX_BASELINE_NODE").unwrap_or_else(|| "node".into());
    let launcher =
        std::env::var_os("IX_BASELINE_LAUNCHER").ok_or("pinned npm launcher required")?;
    let npm = |args: &[&str]| -> std::io::Result<Output> {
        let mut command = Command::new(&node);
        fixture.environment(&mut command);
        command
            .env("IX_SECRETS_BACKEND", "age-file")
            .arg(&launcher)
            .args(args)
            .output()
    };
    let written = npm(&["config", "set", "local", "concurrency.helmInstall", "14"])?;
    assert!(written.status.success(), "{}", text(&written.stderr));
    let read = fixture.ix(&["config", "get", "local", "concurrency.helmInstall"])?;
    assert!(success(&read).contains("14"));
    let written = fixture.ix(&["config", "set", "local", "concurrency.dockerPull", "17"])?;
    assert!(success(&written).contains("Set local.concurrency.dockerPull"));
    for (key, expected) in [
        ("concurrency.helmInstall", "14"),
        ("concurrency.dockerPull", "17"),
    ] {
        let native = fixture.ix(&["config", "get", "local", key])?;
        assert!(success(&native).contains(expected));
        let read_back = npm(&["config", "get", "local", key])?;
        assert!(read_back.status.success(), "{}", text(&read_back.stderr));
        assert!(text(&read_back.stdout).contains(expected));
    }
    Ok(())
}

#[trace("FR-077-AC-1")]
#[test]
fn config_get_preserves_long_json_collections_on_one_line() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let long = format!("{}\u{009b}🦀", "a value with spaces ".repeat(12));
    for (key, value) in [
        ("cluster.defaultTags", serde_json::json!([long])),
        (
            "auth.clientAudienceAllowlist",
            serde_json::json!({ "client": [long] }),
        ),
    ] {
        let written = fixture.ix(&["config", "set", "local", key, &value.to_string()])?;
        assert!(success(&written).contains("Set local."));
        let read = fixture.ix(&["config", "get", "local", key])?;
        let stdout = success(&read);
        assert!(stdout.contains(&format!("local.{key}")));
        assert!(!stdout.contains('\u{009b}'));
        let decoded = stdout
            .lines()
            .find_map(|line| serde_json::from_str::<Value>(line).ok());
        assert_eq!(decoded, Some(value));
    }
    Ok(())
}

#[trace("FR-077-AC-3")]
#[test]
fn config_doctor_reports_discovery_failure_and_keeps_healthy_rows() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    fixture.user_file("config.yaml", "theme: dark\n")?;
    fixture.user_file("config.d", "namespace directory unavailable\n")?;
    file(
        &fixture.path(".ix/config.d/unregistered-project.yaml"),
        "[bad yaml\n",
    )?;
    let outcome = fixture.ix(&["config", "doctor"])?;
    assert_eq!(
        outcome.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    let stdout = text(&outcome.stdout);
    assert!(stdout.contains("core (user)"));
    assert!(stdout.contains("local (user)"));
    assert!(stdout.contains("Namespace discovery (user)"));
    assert!(stdout.contains("unregistered-project (project)"));
    assert!(stdout.contains("unregistered file"));
    let records = text(&outcome.stderr)
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(records.iter().any(|record| {
        let text = |key| record.get(key).and_then(Value::as_str);
        text("kind") == Some("config_discovery_failed")
            && text("reason") == Some("discovery_failed")
            && text("subject") == Some("Namespace discovery (user)")
    }));
    Ok(())
}

#[cfg(unix)]
#[trace("FR-077-AC-2", "FR-076-AC-3")]
#[test]
fn config_edit_reports_invalid_staging_and_writer_conflicts() -> Result<(), Box<dyn Error>> {
    use std::io::{self, Write};
    use std::process::Stdio;

    let fixture = Fixture::new()?;
    let original = "# preserve original after invalid editor output\ntheme: dark\n";
    let file = fixture.user_file("config.yaml", original)?;
    let invalid = fixture
        .command()
        .args(["config", "edit"])
        .env("VISUAL", "sed -i.bak s/dark/[/")
        .output()?;
    assert_error(&invalid, Outcome::Invalid, "config_invalid", "invalid_yaml");
    assert_eq!(fs::read_to_string(&file)?, original);

    let mut editor = fixture
        .command()
        .args(["config", "edit"])
        .env("VISUAL", "sed -i.bak -f /dev/stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let committed = wait_for_edit_stage(&fixture.root())
        .and_then(|()| fixture.ix(&["config", "set", "theme", "light"]));
    let authoritative = fs::read(&file);
    let script = editor
        .stdin
        .take()
        .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
        .and_then(|mut input| input.write_all(b"s/dark/auto/\n"));
    let conflict = editor.wait_with_output()?;
    assert!(success(&committed?).contains("Set core.theme"));
    script?;
    assert_error(
        &conflict,
        Outcome::Refused,
        "config_conflict",
        "edit_conflict",
    );
    assert_eq!(fs::read(file)?, authoritative?);
    let resolved = fixture.ix(&["config", "get", "theme"])?;
    assert!(success(&resolved).contains("light"));
    Ok(())
}

#[cfg(unix)]
fn wait_for_edit_stage(root: &Path) -> std::io::Result<()> {
    use std::io;
    use std::time::{Duration, Instant};

    let start = Instant::now();
    loop {
        for entry in root.read_dir()? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".ix-config-edit-")
                && entry.path().join("config.yaml").is_file()
            {
                return Ok(());
            }
        }
        if start.elapsed() >= Duration::from_secs(5) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for editor staging file",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

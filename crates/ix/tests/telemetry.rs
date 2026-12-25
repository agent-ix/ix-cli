// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Consent, protection and route evidence from the assembled CLI.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_trace_rs::trace;
use serde_json::Value;

const YES: &str = "telemetry:\n  enabled: true\n";
const NO: &str = "telemetry:\n  enabled: false\n";

struct Fixture {
    _temporary: tempfile::TempDir,
    home: PathBuf,
    xdg: PathBuf,
    project: PathBuf,
    command_root: PathBuf,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let temporary = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let root = temporary.path().canonicalize()?;
        let home = root.join("home");
        let xdg = root.join("xdg");
        let project = root.join("project");
        let command_root = root.join("selected-command-root");
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true).mode(0o700);
        directory.create(home.join(".config/ix"))?;
        directory.create(xdg.join("ix"))?;
        directory.create(project.join(".ix"))?;
        directory.create(&command_root)?;
        Ok(Self {
            _temporary: temporary,
            home,
            xdg,
            project,
            command_root,
        })
    }

    fn command(&self, route: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .env_clear()
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg)
            .env("IX_CONFIG_ROOT", &self.command_root)
            .current_dir(&self.project)
            .args(route);
        command
    }

    fn record(&self) -> PathBuf {
        self.xdg.join("ix/telemetry/operation.json")
    }
    fn consent(&self) -> PathBuf {
        self.xdg.join("ix/config.yaml")
    }
}

fn private_file(path: &Path, contents: &str) -> io::Result<()> {
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(contents.as_bytes())
}

fn same_output(actual: &Output, expected: &Output) {
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.stdout, expected.stdout);
    assert_eq!(actual.stderr, expected.stderr);
}

fn event(path: &Path, operation: &str, outcome: &str) -> io::Result<Value> {
    let bytes = fs::read(path)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let fields = value.as_object().expect("event object");
    assert_eq!(fields.len(), 3);
    assert_eq!(
        fields.get("operation").and_then(Value::as_str),
        Some(operation)
    );
    assert_eq!(fields.get("outcome").and_then(Value::as_str), Some(outcome));
    assert!(matches!(
        fields.get("duration_bucket").and_then(Value::as_str),
        Some("under_10ms" | "10_to_99ms" | "100_to_999ms" | "1_to_9s" | "10s_or_more")
    ));
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    Ok(value)
}

#[test]
#[trace(
    "FR-087-AC-1",
    "FR-087-AC-2",
    "FR-087-AC-3",
    "FR-087-AC-5",
    "FR-047-AC-6"
)]
fn actual_binary_requires_consent_independent_of_invocation_configuration() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let route = ["config", "get", "theme"];
    let baseline = fixture.command(&route).output()?;
    assert!(baseline.status.success());
    assert!(!fixture.record().exists());
    private_file(&fixture.project.join(".ix/config.yaml"), YES)?;
    private_file(&fixture.command_root.join("config.yaml"), YES)?;
    same_output(&fixture.command(&route).output()?, &baseline);
    same_output(
        &fixture
            .command(&route)
            .arg("--config-root")
            .arg(&fixture.command_root)
            .output()?,
        &baseline,
    );
    assert!(!fixture.record().exists());
    assert!(!fixture.command_root.join("telemetry").exists());

    for malformed in [
        NO,
        "telemetry: {enabled: 'true'}",
        "{}",
        "telemetry: [",
        "telemetry: {enabled: true, enabled: true}",
        "telemetry: {enabled: true}\ntelemetry: {enabled: true}",
    ] {
        private_file(&fixture.consent(), malformed)?;
        same_output(&fixture.command(&route).output()?, &baseline);
        assert!(!fixture.record().exists(), "{malformed}");
    }
    private_file(&fixture.consent(), YES)?;
    OpenOptions::new()
        .write(true)
        .open(fixture.consent())?
        .set_len(1024 * 1024 + 1)?;
    same_output(&fixture.command(&route).output()?, &baseline);
    assert!(!fixture.record().exists());
    private_file(&fixture.consent(), YES)?;
    for value in ["false", "", "TRUE", " true", "true "] {
        same_output(
            &fixture
                .command(&route)
                .env("IX_TELEMETRY", value)
                .output()?,
            &baseline,
        );
        assert!(!fixture.record().exists());
    }
    same_output(
        &fixture
            .command(&route)
            .env("IX_TELEMETRY", std::ffi::OsString::from_vec(vec![0xff]))
            .output()?,
        &baseline,
    );
    assert!(!fixture.record().exists());
    check_default_root_precedence(&fixture, &route, &baseline)?;
    private_file(&fixture.consent(), NO)?;
    same_output(
        &fixture
            .command(&route)
            .env("IX_TELEMETRY", "true")
            .output()?,
        &baseline,
    );
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;
    fs::remove_file(fixture.consent())?;
    same_output(
        &fixture
            .command(&route)
            .env("IX_TELEMETRY", "true")
            .output()?,
        &baseline,
    );
    let _ = event(&fixture.record(), "config", "ok")?;
    Ok(())
}

fn check_default_root_precedence(
    fixture: &Fixture,
    route: &[&str],
    baseline: &Output,
) -> io::Result<()> {
    same_output(
        &fixture.command(route).env_remove("HOME").output()?,
        baseline,
    );
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;
    private_file(&fixture.home.join(".config/ix/config.yaml"), YES)?;
    same_output(
        &fixture.command(route).env("XDG_CONFIG_HOME", "").output()?,
        baseline,
    );
    let home_record = fixture.home.join(".config/ix/telemetry/operation.json");
    let _ = event(&home_record, "config", "ok")?;
    fs::remove_file(&home_record)?;
    same_output(
        &fixture
            .command(route)
            .env("XDG_CONFIG_HOME", ".")
            .output()?,
        baseline,
    );
    same_output(
        &fixture
            .command(route)
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", ".")
            .output()?,
        baseline,
    );
    same_output(
        &fixture
            .command(route)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .env("IX_TELEMETRY", "true")
            .output()?,
        baseline,
    );
    assert!(!fixture.record().exists() && !home_record.exists());
    Ok(())
}

#[test]
#[trace("FR-087-AC-4", "FR-089-AC-3")]
fn protected_roots_refuse_unsafe_consent_and_publication_paths() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let route = ["config", "get", "theme"];
    let target = fixture.home.join("consent-sentinel");
    private_file(&target, YES)?;
    symlink(&target, fixture.consent())?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::remove_file(fixture.consent())?;
    fs::hard_link(&target, fixture.consent())?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::remove_file(fixture.consent())?;
    rustix::fs::mkfifoat(rustix::fs::CWD, fixture.consent(), rustix::fs::Mode::RUSR)?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::remove_file(fixture.consent())?;
    private_file(&fixture.consent(), YES)?;
    fs::set_permissions(fixture.consent(), fs::Permissions::from_mode(0o644))?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::set_permissions(fixture.consent(), fs::Permissions::from_mode(0o600))?;
    let alternate = fixture.home.join("xdg-alias");
    symlink(&fixture.xdg, &alternate)?;
    assert!(
        fixture
            .command(&route)
            .env("XDG_CONFIG_HOME", alternate)
            .status()?
            .success()
    );
    assert!(!fixture.record().exists());

    let telemetry = fixture.xdg.join("ix/telemetry");
    symlink(&fixture.home, &telemetry)?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.home.join("operation.json").exists());
    fs::remove_file(&telemetry)?;
    fs::create_dir(&telemetry)?;
    fs::set_permissions(&telemetry, fs::Permissions::from_mode(0o700))?;
    symlink(&target, fixture.record())?;
    assert!(fixture.command(&route).status()?.success());
    assert_eq!(fs::read_to_string(&target)?, YES);
    assert!(fs::symlink_metadata(fixture.record())?.is_symlink());
    fs::remove_file(fixture.record())?;
    File::create(fixture.record())?;
    fs::set_permissions(fixture.record(), fs::Permissions::from_mode(0o644))?;
    assert!(fixture.command(&route).status()?.success());
    assert_eq!(fs::metadata(fixture.record())?.len(), 0);
    Ok(())
}

#[test]
#[trace("FR-088-AC-1", "FR-088-AC-3", "FR-089-AC-1", "FR-051-AC-5")]
fn actual_binary_observes_canonical_routes_and_never_exports_offline() -> io::Result<()> {
    let fixture = Fixture::new()?;
    for route in [
        &["--help"][..],
        &["version"],
        &["completion", "bash"],
        &["unknown"],
        &["search", "--offline"],
        &["config", "get"],
    ] {
        let _ = fixture
            .command(route)
            .env("IX_TELEMETRY", "true")
            .output()?;
        assert!(!fixture.record().exists(), "{route:?}");
    }
    for route in [
        &["search", "sentinel-query"][..],
        &["marketplace", "search", "sentinel-query"],
    ] {
        let result = fixture
            .command(route)
            .env("IX_TELEMETRY", "true")
            .env("SENTINEL", "sentinel-environment")
            .output()?;
        assert!(result.status.success());
        let value = event(&fixture.record(), "marketplace_search", "ok")?;
        assert!(!value.to_string().contains("sentinel"));
    }
    let failed = fixture
        .command(&["marketplace", "refresh", "--source", "sentinel-source"])
        .env("IX_TELEMETRY", "true")
        .output()?;
    assert!(!failed.status.success());
    let value = event(&fixture.record(), "marketplace_refresh", "invalid")?;
    assert!(!value.to_string().contains("sentinel"));
    Ok(())
}

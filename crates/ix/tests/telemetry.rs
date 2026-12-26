// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Consent, protection and route evidence from the assembled CLI.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_cli_kit::Outcome;
use ix_config::{CORE, ConfigError, ConfigRoots, ConfigStore};
use ix_trace_rs::trace;
use serde_json::Value;

const YES: &str = "telemetry:\n  enabled: true\n";
const NO: &str = "telemetry:\n  enabled: false\n";

struct Fixture {
    temporary: tempfile::TempDir,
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
            temporary,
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
            .env("IX_OFFICIAL_CATALOG", "off")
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

/// Publishes a complete settings fixture through a Rust config transaction.
fn confirmed(path: &Path, settings: &str) -> io::Result<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    let root = path.parent().expect("config root");
    let roots = ConfigRoots::resolve(root, Some(root.as_os_str()), true, &|_: &str| {
        None::<OsString>
    })
    .map_err(io::Error::other)?;
    ConfigStore::new(roots, &[CORE])
        .and_then(|store| {
            store.edit("core", |staged| {
                private_file(staged, settings).map_err(|source| ConfigError::Io {
                    operation: "write",
                    path: staged.to_owned(),
                    source,
                })
            })
        })
        .map(drop)
        .map_err(io::Error::other)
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
    confirmed(&fixture.project.join(".ix/config.yaml"), YES)?;
    confirmed(&fixture.command_root.join("config.yaml"), YES)?;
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
    confirmed(&fixture.consent(), YES)?;
    let oversized = OpenOptions::new().write(true).open(fixture.consent())?;
    let modified = oversized.metadata()?.modified()?;
    oversized.set_len(1024 * 1024 + 1)?;
    oversized.set_modified(modified)?;
    same_output(&fixture.command(&route).output()?, &baseline);
    assert!(!fixture.record().exists());
    confirmed(&fixture.consent(), YES)?;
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

#[test]
#[trace("FR-087-AC-7")]
fn actual_binary_turns_recording_off_with_the_documented_setting() -> io::Result<()> {
    let fixture = Fixture::new()?;
    // Consent and the edited settings share one root unless the operator selects another.
    let run = |route: &[&str]| fixture.command(route).env_remove("IX_CONFIG_ROOT").output();
    let enabled = ["config", "set", "telemetry.enabled", "true"];
    let read = ["config", "get", "theme"];

    assert!(run(&enabled)?.status.success());
    assert!(run(&read)?.status.success());
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;

    let disabled = run(&["config", "set", "telemetry.enabled", "false"])?;
    assert!(disabled.status.success(), "{disabled:?}");
    assert!(!fixture.record().exists());
    assert!(fs::read_to_string(fixture.consent())?.contains(NO));
    assert!(run(&read)?.status.success());
    assert!(!fixture.record().exists());

    for value in ["0", "no", "off"] {
        let refused = run(&["config", "set", "telemetry.enabled", value])?;
        assert_eq!(
            refused.status.code(),
            Some(i32::from(Outcome::Invalid.code())),
            "{value}"
        );
    }
    private_file(&fixture.consent(), "telemetry:\n  enabled: 'true'\n")?;
    assert!(run(&["config", "set", "theme", "dark"])?.status.success());
    assert!(run(&read)?.status.success());
    assert!(!fixture.record().exists());
    Ok(())
}

#[test]
#[trace("FR-204-AC-8", "FR-204-AC-9", "FR-087-AC-2")]
fn a_stored_true_records_nothing_until_the_operator_confirms_it() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let run = |route: &[&str]| -> io::Result<()> {
        let output = fixture
            .command(route)
            .env_remove("IX_CONFIG_ROOT")
            .env("PATH", &fixture.command_root)
            .env("DOCKER_HOST", "unix:///fixture/docker.sock")
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, b"");
        Ok(())
    };
    let read = ["config", "get", "theme"];
    let cleanup = ["local", "ephemeral", "cleanup"];
    // The npm `ix` stores this for `config set telemetry.enabled false`.
    private_file(&fixture.consent(), YES)?;
    run(&read)?;
    run(&cleanup)?;
    run(&["config", "set", "theme", "dark"])?;
    run(&read)?;
    assert!(!fixture.record().exists());

    run(&["config", "set", "telemetry.enabled", "true"])?;
    run(&read)?;
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;
    run(&cleanup)?;
    let _ = event(&fixture.record(), "local_ephemeral", "ok")?;
    fs::remove_file(fixture.record())?;
    run(&["config", "set", "theme", "light"])?;
    run(&read)?;
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;

    let modified = fixture.consent().metadata()?.modified()?;
    let replacement = fixture.xdg.join("ix/config.yaml.tmp");
    private_file(
        &replacement,
        &format!("# Managed by ix — `ix config edit` to modify safely.\n{YES}theme: light\n"),
    )?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(modified)?;
    fs::rename(replacement, fixture.consent())?;
    assert_eq!(fixture.consent().metadata()?.modified()?, modified);
    run(&read)?;
    assert!(!fixture.record().exists(), "another program wrote the file");
    run(&cleanup)?;
    assert!(
        !fixture.record().exists(),
        "ephemeral cleanup also lacks consent"
    );
    run(&["config", "set", "telemetry.enabled", "false"])?;
    run(&read)?;
    assert!(!fixture.record().exists());
    Ok(())
}

#[test]
#[trace("FR-204-AC-4", "FR-204-AC-9", "FR-087-AC-4")]
fn doctors_and_delivery_reject_an_owner_read_only_confirmation() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let run = |route: &[&str]| {
        fixture
            .command(route)
            .env_remove("IX_CONFIG_ROOT")
            .env("PATH", &fixture.command_root)
            .output()
    };
    confirmed(&fixture.consent(), YES)?;
    let read = ["config", "get", "theme"];
    assert!(run(&read)?.status.success());
    let _ = event(&fixture.record(), "config", "ok")?;
    fs::remove_file(fixture.record())?;

    let confirmation = fixture.xdg.join("ix/rust-state/confirmed-core.json");
    fs::set_permissions(&confirmation, fs::Permissions::from_mode(0o400))?;
    for route in [&["doctor"][..], &["config", "doctor"]] {
        let output = run(route)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("core.telemetry.enabled"), "{stderr}");
        assert!(
            stderr.contains("ix config set telemetry.enabled true"),
            "{stderr}"
        );
        assert!(!fixture.record().exists());
    }
    assert!(run(&["config", "set", "theme", "dark"])?.status.success());
    assert!(run(&read)?.status.success());
    assert!(!fixture.record().exists());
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
    confirmed(&fixture.home.join(".config/ix/config.yaml"), YES)?;
    same_output(
        &fixture.command(route).env("XDG_CONFIG_HOME", "").output()?,
        baseline,
    );
    let home_record = fixture.home.join(".config/ix/telemetry/operation.json");
    let _ = event(&home_record, "config", "ok")?;
    fs::remove_dir_all(fixture.home.join(".config/ix/telemetry"))?;
    check_relative_roots(fixture, route, baseline)?;
    same_output(
        &fixture
            .command(route)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .output()?,
        baseline,
    );
    same_output(
        &fixture
            .command(route)
            .env("XDG_CONFIG_HOME", "")
            .env("HOME", "")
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

fn check_relative_roots(fixture: &Fixture, route: &[&str], baseline: &Output) -> io::Result<()> {
    let cwd_as_xdg = fixture.project.join("ix");
    let cwd_as_home = fixture.project.join(".config/ix");
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true).mode(0o700);
    for candidate in [&cwd_as_xdg, &cwd_as_home] {
        directories.create(candidate)?;
        confirmed(&candidate.join("config.yaml"), YES)?;
    }

    same_output(
        &fixture
            .command(route)
            .env("XDG_CONFIG_HOME", ".")
            .output()?,
        baseline,
    );
    assert!(!cwd_as_xdg.join("telemetry").exists());
    assert!(!fixture.home.join(".config/ix/telemetry").exists());

    same_output(
        &fixture
            .command(route)
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", ".")
            .output()?,
        baseline,
    );
    assert!(!cwd_as_home.join("telemetry").exists());
    Ok(())
}

#[test]
#[ignore = "requires Bubblewrap and permission to create a private Linux mount namespace"]
#[trace("FR-087-AC-5")]
fn actual_binary_ignores_populated_account_home_without_inherited_authority() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let directory = fixture.temporary.path().canonicalize()?;
    let sandbox_root = directory.join("sandbox-root");
    fs::DirBuilder::new().mode(0o700).create(&sandbox_root)?;
    let account = fixture.home.join(".config/ix");
    confirmed(&account.join("config.yaml"), &format!("{YES}theme: dark\n"))?;
    let passwd = directory.join("passwd");
    fs::write(
        &passwd,
        format!(
            "ix-fixture:x:{}:{}:IX fixture:/work/home:/bin/false\n",
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        ),
    )?;
    let nss = directory.join("nsswitch.conf");
    fs::write(&nss, "passwd: files\ngroup: files\n")?;

    let sandbox = || {
        let mut command = Command::new("bwrap");
        command
            .env_clear()
            .args([
                "--die-with-parent",
                "--unshare-user",
                "--unshare-net",
                "--bind",
            ])
            .arg(&sandbox_root)
            .args(["/", "--ro-bind", "/usr", "/usr"])
            .args(["--ro-bind-try", "/lib", "/lib"])
            .args(["--ro-bind-try", "/lib64", "/lib64"])
            .arg("--bind")
            .arg(&directory)
            .args(["/work", "--ro-bind"])
            .arg(&passwd)
            .arg("/etc/passwd")
            .arg("--ro-bind")
            .arg(&nss)
            .arg("/etc/nsswitch.conf")
            .args(["--ro-bind", env!("CARGO_BIN_EXE_ix"), "/ix"])
            .args([
                "--chdir",
                "/work/project",
                "--",
                "/ix",
                "config",
                "get",
                "theme",
            ]);
        command
    };

    let fallback = sandbox().output()?;
    assert!(fallback.status.success(), "{fallback:?}");
    assert!(
        String::from_utf8_lossy(&fallback.stdout).contains("dark"),
        "ordinary configuration reads the isolated account home"
    );
    assert!(!account.join("telemetry").exists());

    let empty = sandbox()
        .env("HOME", "")
        .env("XDG_CONFIG_HOME", "")
        .output()?;
    assert!(empty.status.success(), "{empty:?}");
    assert!(!account.join("telemetry").exists());

    let explicit = sandbox().env("HOME", "/work/home").output()?;
    same_output(&explicit, &fallback);
    let _ = event(&account.join("telemetry/operation.json"), "config", "ok")?;
    Ok(())
}

#[test]
#[trace("FR-087-AC-4", "FR-089-AC-3")]
fn protected_roots_refuse_unsafe_consent_and_publication_paths() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let route = ["config", "get", "theme"];
    let target = fixture.home.join("consent-sentinel");
    confirmed(&fixture.consent(), YES)?;
    fs::rename(fixture.consent(), &target)?;
    let original = fs::read(&target)?;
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
    confirmed(&fixture.consent(), YES)?;
    fs::set_permissions(fixture.consent(), fs::Permissions::from_mode(0o644))?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::set_permissions(fixture.consent(), fs::Permissions::from_mode(0o600))?;
    let confirmation = fixture.xdg.join("ix/rust-state/confirmed-core.json");
    fs::set_permissions(&confirmation, fs::Permissions::from_mode(0o644))?;
    assert!(fixture.command(&route).status()?.success());
    assert!(!fixture.record().exists());
    fs::set_permissions(&confirmation, fs::Permissions::from_mode(0o600))?;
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
    assert_eq!(fs::read(&target)?, original);
    assert!(fs::symlink_metadata(fixture.record())?.is_symlink());
    fs::remove_file(fixture.record())?;
    File::create(fixture.record())?;
    fs::set_permissions(fixture.record(), fs::Permissions::from_mode(0o644))?;
    assert!(fixture.command(&route).status()?.success());
    assert_eq!(fs::metadata(fixture.record())?.len(), 0);
    Ok(())
}

#[test]
#[trace(
    "FR-088-AC-1",
    "FR-088-AC-3",
    "FR-088-AC-5",
    "FR-089-AC-1",
    "FR-051-AC-5"
)]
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
    for (route, operation) in [
        (&["modules"][..], "module_lifecycle"),
        (&["modules", "authority"], "module_authority"),
        (&["module", "validate", "sentinel-path"], "module_authoring"),
        (&["doctor"], "doctor"),
    ] {
        let _ = fixture
            .command(route)
            .env("IX_TELEMETRY", "true")
            .output()?;
        let value: Value = serde_json::from_slice(&fs::read(fixture.record())?)?;
        assert_eq!(
            value.get("operation").and_then(Value::as_str),
            Some(operation),
            "{route:?}"
        );
        assert!(!value.to_string().contains("sentinel"));
        fs::remove_file(fixture.record())?;
    }
    // Without a Docker program or daemon, the run ends before it records a cluster.
    for (route, succeeds) in [
        (
            &[
                "local",
                "ephemeral",
                "run",
                "--profile",
                "sentinel/module:name",
                "--",
                "sentinel-command",
            ][..],
            false,
        ),
        (&["local", "ephemeral", "cleanup"], true),
    ] {
        let result = fixture
            .command(route)
            .env("IX_TELEMETRY", "true")
            .env("PATH", &fixture.command_root)
            .env("DOCKER_HOST", "unix:///sentinel/docker.sock")
            .output()?;
        assert_eq!(result.status.success(), succeeds, "{result:?}");
        let value: Value = serde_json::from_slice(&fs::read(fixture.record())?)?;
        assert_eq!(
            value.get("operation").and_then(Value::as_str),
            Some("local_ephemeral")
        );
        assert!(!value.to_string().contains("sentinel"));
        fs::remove_file(fixture.record())?;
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
        fs::remove_file(fixture.record())?;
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

#[test]
#[trace("FR-078-AC-6", "FR-088-AC-3", "FR-047-AC-6")]
fn credential_values_and_arguments_stay_out_of_every_observation() -> io::Result<()> {
    const SECRET: &str = "sentinel-credential-value";
    let fixture = Fixture::new()?;
    let run = |route: &[&str]| {
        fixture
            .command(route)
            .env("IX_TELEMETRY", "true")
            .env("IX_GITHUB_TOKEN", SECRET)
            .output()
    };
    let found = run(&["secrets", "which", "core.github-token"])?;
    assert!(found.status.success(), "{found:?}");
    assert_eq!(found.stdout, b"env\n");
    assert_eq!(found.stderr, b"");
    let value = event(&fixture.record(), "secrets", "ok")?;
    assert!(!value.to_string().contains("sentinel"));
    fs::remove_file(fixture.record())?;

    // A credential given as an argument is rejected before an operation is selected.
    let rejected = run(&["secrets", "set", "core.github-token", SECRET])?;
    assert_eq!(
        rejected.status.code(),
        Some(i32::from(Outcome::Invalid.code()))
    );
    assert_eq!(rejected.stdout, b"");
    assert!(!String::from_utf8_lossy(&rejected.stderr).contains(SECRET));
    assert!(!fixture.record().exists());

    let argument = run(&["config", "set", "theme", "sentinel-argument"])?;
    assert_eq!(
        argument.status.code(),
        Some(i32::from(Outcome::Invalid.code()))
    );
    let value = event(&fixture.record(), "config", "invalid")?;
    assert!(!value.to_string().contains("sentinel"));
    Ok(())
}

/// Copy the built `ix` and the programs of an empty cluster into `directory`.
///
/// `docker` replaces the copy with a program that ends each stage with the status in the
/// file `stage`. The running `ix` is the built one, and it starts its stages by path.
fn ephemeral_site(directory: &Path) -> io::Result<()> {
    let site = directory.display();
    for (name, body) in [
        ("stage-program", format!("exit \"$(cat '{site}/stage')\"")),
        (
            "docker",
            format!(
                "[ \"$1\" = info ] || exit 1\ncp '{site}/stage-program' '{site}/next' && mv '{site}/next' '{site}/ix'\necho daemon"
            ),
        ),
        ("kind", String::new()),
        ("kubectl", "exit 1".to_owned()),
    ] {
        let source = directory.join("script");
        fs::write(&source, format!("#!/bin/sh\n{body}\n"))?;
        install(&source, &directory.join(name))?;
    }
    Ok(())
}

/// Another process writes the executable. A write handle in this one could leak into a
/// concurrent child and make the new file busy.
fn install(source: &Path, target: &Path) -> io::Result<()> {
    let status = Command::new("/usr/bin/install")
        .args(["-m", "700"])
        .args([source, target])
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
#[trace("FR-088-AC-5")]
fn an_ephemeral_run_records_its_own_result_and_not_that_of_its_command() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let site = fixture.command_root.join("site");
    fs::create_dir(&site)?;
    ephemeral_site(&site)?;
    let ix = site.join("ix");
    for (stage, command, status, outcome) in [
        ("0", &["true"][..], 0, Some("ok")),
        ("0", &["sh", "-c", "exit 1"], 1, None),
        ("0", &["sh", "-c", "exit 2"], 2, None),
        ("0", &["sh", "-c", "exit 4"], 4, None),
        ("0", &["sh", "-c", "exit 7"], 7, None),
        ("0", &["sh", "-c", "kill -KILL $$"], 1, None),
        ("0", &["sentinel-absent-program"], 1, Some("partial")),
        ("3", &["true"], 3, Some("invalid")),
    ] {
        fs::write(site.join("stage"), stage)?;
        install(Path::new(env!("CARGO_BIN_EXE_ix")), &ix)?;
        let result = Command::new(&ix)
            .args(["local", "ephemeral", "run", "--profile", "a/b:c", "--"])
            .args(command)
            .env_clear()
            .env("HOME", &fixture.home)
            .env("XDG_CONFIG_HOME", &fixture.xdg)
            .env("PATH", format!("{}:/usr/bin:/bin", site.display()))
            .env("DOCKER_HOST", "unix:///fixture/docker.sock")
            .env("IX_TELEMETRY", "true")
            .current_dir(&fixture.project)
            .output()?;
        let log = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(status), "{command:?}: {log}");
        assert_eq!(log.contains("running"), stage == "0", "{log}");
        assert!(log.contains(": deleted"), "{log}");
        if let Some(outcome) = outcome {
            let value = event(&fixture.record(), "local_ephemeral", outcome)?;
            assert!(!value.to_string().contains("sentinel"));
            fs::remove_file(fixture.record())?;
        } else {
            assert!(!fixture.record().exists(), "{command:?}");
        }
    }
    Ok(())
}

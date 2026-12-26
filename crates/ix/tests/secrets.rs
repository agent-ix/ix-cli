// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native secret and catalog command fixtures using disposable age stores.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::fs::{self, Permissions};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_cli_kit::Outcome;
use ix_secrets::{AgeStores, BackendMode, Declaration, LegacyId, Session, SystemKeyring};
use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::TempDir;

const IX: &str = env!("CARGO_BIN_EXE_ix");
const FIXTURE_IDENTITY: &[u8] =
    include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const FIXTURE_BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
const ISOLATED: &str = "rust-state/age/legacy";
const SECRET: &str = "fixture-never-echo-credential";

#[path = "support/credential_pty.rs"]
mod credential_pty;

fn prompt(command: &mut Command, input: Option<&[u8]>) -> io::Result<credential_pty::Capture> {
    credential_pty::prompt(command, input, SECRET)
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .expect("private fixture root");
        let root = temp.path().canonicalize().expect("canonical config root");
        Self { _temp: temp, root }
    }

    fn npm(&self) {
        seed_npm(&self.root);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Self::at(&self.root, Command::new(IX), args);
        command.current_dir(&self.root);
        command
    }

    /// Runs `ix` with the permissive umask of a host that uses per-user groups.
    fn group_writable(root: &Path, args: &[&str]) -> Command {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "umask 0002; exec \"$0\" \"$@\"", IX]);
        Self::at(root, shell, args)
    }

    fn at(root: &Path, mut command: Command, args: &[&str]) -> Command {
        command
            .env_clear()
            .current_dir("/")
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
            .env("IX_OFFICIAL_CATALOG", "off")
            .args(["--config-root"])
            .arg(root)
            .args(args);
        command
    }

    fn json(&self, args: &[&str]) -> Command {
        let mut command = self.command(args);
        command.arg("--diagnostics-format=json");
        command
    }

    fn isolated(&self, args: &[&str]) -> Command {
        let mut command = self.command(args);
        command.env("IX_AGE_STORE", "isolated");
        command
    }
}

fn seed_npm(root: &Path) {
    let blobs = root.join("secrets.d");
    fs::create_dir(&blobs).expect("source blob directory");
    protect(&blobs, 0o700);
    overwrite(&root.join("secrets.key"), FIXTURE_IDENTITY);
    overwrite(&blobs.join("core.age"), FIXTURE_BLOB);
}

fn protect(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).expect("private fixture mode");
}

fn overwrite(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("synthetic fixture");
    protect(path, 0o600);
}

fn ok(command: &mut Command) -> String {
    let output = command.output().expect("run native ix");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr, b"");
    String::from_utf8(output.stdout).expect("ordinary UTF-8 result")
}

fn failure(command: &mut Command, outcome: Outcome, kind: &str) -> Value {
    let output = command.output().expect("run native ix");
    assert_eq!(
        output.status.code(),
        Some(i32::from(outcome.code())),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"");
    assert!(!String::from_utf8_lossy(&output.stderr).contains(SECRET));
    let diagnostic: Value = serde_json::from_slice(&output.stderr).expect("exactly one diagnostic");
    assert_eq!(diagnostic.get("kind").and_then(Value::as_str), Some(kind));
    diagnostic
}

#[test]
#[trace("FR-053-AC-5")]
fn native_init_refuses_shared_age_before_prompt_or_provider_dispatch() {
    let fixture = Fixture::new();
    fixture.npm();
    let kubeconfig = fixture.root.join("sentinel-kubeconfig");
    overwrite(&kubeconfig, b"untouched target fixture");
    let linked = fixture.root.join("root-link");
    symlink(&fixture.root, &linked).expect("linked config root");
    for (root, flags) in [
        (&fixture.root, &["local", "init"][..]),
        (
            &fixture.root,
            &["local", "init", "--reconfigure-credentials"],
        ),
        (&linked, &["local", "init"]),
    ] {
        let mut command = Fixture::at(root, Command::new(IX), flags);
        command
            .arg("--diagnostics-format=json")
            .env("HOME", &fixture.root)
            .env("PATH", fixture.root.join("no-providers"))
            .env("KUBECONFIG", &kubeconfig);
        if flags.contains(&"--reconfigure-credentials") {
            command.env("IX_GHCR_TOKEN", SECRET);
        }
        let report = failure(
            &mut command,
            Outcome::Refused,
            "secret_shared_age_read_only",
        );
        assert_eq!(
            report.get("subject").and_then(Value::as_str),
            fixture.root.to_str()
        );
        assert_eq!(
            fs::read(&kubeconfig).expect("kubeconfig marker"),
            b"untouched target fixture"
        );
        assert_eq!(
            fs::read(fixture.root.join("secrets.key")).expect("shared identity"),
            FIXTURE_IDENTITY
        );
        assert_eq!(
            fs::read(fixture.root.join("secrets.d/core.age")).expect("shared ciphertext"),
            FIXTURE_BLOB
        );
        assert!(!fixture.root.join("secrets.d/local.age").exists());
        assert!(!fixture.root.join(".cache/ix/cluster-locks").exists());
    }
}

#[test]
#[trace("FR-054-AC-6", "FR-067-AC-2")]
fn native_init_without_a_terminal_names_the_credential_setup_before_providers() {
    let fixture = Fixture::new();
    for route in [
        &["local", "init"][..],
        &["local", "init", "--reconfigure-credentials"],
    ] {
        let output = fixture
            .isolated(route)
            .env("HOME", &fixture.root)
            .env("PATH", fixture.root.join("no-providers"))
            .arg("--diagnostics-format=json")
            .output()
            .expect("preflight with an isolated backend");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"");
        let report: Value = serde_json::from_slice(&output.stderr).expect("one diagnostic");
        assert_eq!(
            report.get("kind").and_then(Value::as_str),
            Some("cluster_unavailable")
        );
        let message = report.get("message").and_then(Value::as_str);
        assert!(
            message.is_some_and(|text| text.contains("IX_GHCR_TOKEN")),
            "{message:?}"
        );
        assert!(!fixture.root.join(ISOLATED).exists());
        assert!(!fixture.root.join(".cache/ix/cluster-locks").exists());
    }
}

#[test]
#[trace("FR-078-AC-4", "FR-078-AC-6", "FR-082-AC-1", "FR-047-AC-4")]
fn metadata_commands_report_sources_and_redact_failures() {
    let fixture = Fixture::new();
    fixture.npm();
    let which = ["secrets", "which", "core.github-token"];
    assert_eq!(ok(&mut fixture.command(&which)).trim(), "age-file");
    assert_eq!(
        ok(fixture
            .command(&which)
            .env("IX_GITHUB_TOKEN", SECRET)
            .env("IX_AGE_STORE", "invalid-fixture-selector"))
        .trim(),
        "env"
    );
    let listing = ok(fixture
        .command(&["secrets", "list"])
        .env("IX_SECRETS_BACKEND", "auto")
        .env("IX_GITHUB_TOKEN", SECRET)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/missing-bus", fixture.root.display()),
        ));
    let ids = [
        "core.auth-access-token",
        "core.auth-refresh-token",
        "core.github-token",
        "local.cloudflare-tunnel-token",
        "local.ghcr-token",
    ];
    let offsets: Vec<_> = ids
        .iter()
        .map(|id| listing.find(id).expect("declared ID"))
        .collect();
    assert!(offsets.is_sorted());
    assert!(listing.contains("env (backend=age-file)"));
    assert!(listing.contains("secret_keyring_unavailable"));
    assert!(!listing.contains(SECRET));
    assert!(!fixture.root.join("rust-state").exists());

    overwrite(&fixture.root.join("secrets.d/core.age"), SECRET.as_bytes());
    for args in [&which[..], &["secrets", "list"]] {
        failure(
            &mut fixture.json(args),
            Outcome::Refused,
            "secret_ciphertext_invalid",
        );
    }
    for args in [&which[..], &["secrets", "list"]] {
        failure(
            fixture.json(args).env("IX_SECRETS_BACKEND", "keyring").env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/missing-bus", fixture.root.display()),
            ),
            Outcome::Refused,
            "secret_keyring_unavailable",
        );
    }
    for args in [
        &["--help"][..],
        &["version"],
        &["completion", "bash"],
        &["config", "get", "secretsBackend"],
    ] {
        assert_ne!(
            ok(fixture
                .command(args)
                .env("IX_AGE_STORE", "invalid-fixture-selector")),
            ""
        );
    }
    assert_eq!(
        fs::read(fixture.root.join("secrets.d/core.age")).expect("preserved blob"),
        SECRET.as_bytes()
    );
}

#[test]
#[trace("FR-082-AC-3")]
fn remove_respects_shared_authority_and_reports_retained_environment() {
    for strict in [false, true] {
        let fixture = Fixture::new();
        fixture.npm();
        let mut rm = vec!["secrets", "rm", "core.github-token"];
        if strict {
            rm.push("--strict");
        }
        failure(
            fixture.json(&rm).env("IX_GITHUB_TOKEN", SECRET),
            Outcome::Refused,
            "secret_shared_age_read_only",
        );
        assert_eq!(
            fs::read(fixture.root.join("secrets.d/core.age")).expect("source blob"),
            FIXTURE_BLOB
        );
        ok(&mut fixture.isolated(&["secrets", "age", "import"]));
        let mut command = fixture.json(&rm);
        command
            .env("IX_AGE_STORE", "isolated")
            .env("IX_GITHUB_TOKEN", SECRET);
        if strict {
            let diagnostic = failure(
                &mut command,
                Outcome::Refused,
                "secret_environment_retained",
            );
            assert!(diagnostic.to_string().contains("which=env"));
        } else {
            let output = command.output().expect("delete with notice");
            assert!(output.status.success());
            assert_eq!(output.stdout, b"Removed stored credential.\n");
            let diagnostic: Value = serde_json::from_slice(&output.stderr).expect("one notice");
            assert_eq!(
                diagnostic.get("kind").and_then(Value::as_str),
                Some("secret_environment_retained")
            );
            assert!(diagnostic.to_string().contains("which=env"));
            assert!(!diagnostic.to_string().contains(SECRET));
        }
        assert!(
            !fixture
                .root
                .join(ISOLATED)
                .join("secrets.d/core.age")
                .exists()
        );
        assert_eq!(
            fs::read(fixture.root.join("secrets.d/core.age")).expect("unchanged source"),
            FIXTURE_BLOB
        );
    }
}

#[test]
#[trace("FR-182-AC-4")]
fn module_ids_need_a_declaration_except_for_removal() {
    let fixture = Fixture::new();
    let id = "mod-4-acme-tools.service-token";
    for action in ["which", "set"] {
        failure(
            &mut fixture.json(&["secrets", action, id]),
            Outcome::Invalid,
            "secret_undeclared",
        );
    }
    assert_eq!(
        ok(&mut fixture.isolated(&["secrets", "rm", id])),
        "Stored credential already absent.\n"
    );
    failure(
        &mut fixture.json(&["secrets", "which", "core.github-token", "--project"]),
        Outcome::Invalid,
        "invalid_invocation",
    );
    assert!(!fixture.root.join("rust-state/age/module").exists());
}

#[test]
#[trace("FR-081-AC-5", "FR-082-AC-4")]
fn import_requires_operator_selection_and_validates_before_publication() {
    let fixture = Fixture::new();
    fixture.npm();
    let project = fixture.root.join(".ix");
    fs::create_dir(&project).expect("project fixture");
    protect(&project, 0o700);
    overwrite(&project.join("config.yaml"), b"secretsAgeStore: isolated\n");
    let import = ["secrets", "age", "import"];
    let rm = ["secrets", "rm", "core.github-token"];
    failure(
        &mut fixture.json(&rm),
        Outcome::Refused,
        "secret_shared_age_read_only",
    );
    failure(
        &mut fixture.json(&import),
        Outcome::Invalid,
        "secret_age_selection_invalid",
    );
    assert!(!fixture.root.join(ISOLATED).exists());
    overwrite(
        &fixture.root.join("secrets.d/core.age"),
        b"synthetic corrupt ciphertext",
    );
    failure(
        fixture.json(&import).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "secret_ciphertext_invalid",
    );
    assert!(!fixture.root.join(ISOLATED).exists());
    overwrite(&fixture.root.join("secrets.d/core.age"), FIXTURE_BLOB);
    assert!(ok(&mut fixture.isolated(&import)).contains("Imported credentials"));
    assert!(
        fixture
            .root
            .join(ISOLATED)
            .join("secrets.d/core.age")
            .is_file()
    );
    assert_eq!(
        fs::read(fixture.root.join("secrets.key")).expect("legacy identity"),
        FIXTURE_IDENTITY
    );
    assert!(
        ok(&mut fixture.command(&["secrets", "age", "import", "--help"]))
            .contains("Stop npm age writers")
    );
}

#[test]
#[trace("FR-082-AC-2")]
fn masked_set_keeps_input_off_the_terminal_and_rejects_invalid_mutations() -> io::Result<()> {
    let fixture = Fixture::new();
    let set = ["secrets", "set", "core.github-token"];
    failure(
        &mut fixture.json(&set),
        Outcome::Refused,
        "secret_shared_age_read_only",
    );
    failure(
        fixture.json(&set).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "secret_interrupted",
    );
    failure(
        fixture
            .json(&set)
            .env("IX_AGE_STORE", "isolated")
            .env("IX_GITHUB_TOKEN", SECRET),
        Outcome::Refused,
        "secret_environment_override",
    );
    failure(
        fixture
            .json(&["secrets", "set", "core.github-token", SECRET])
            .env("IX_AGE_STORE", "isolated"),
        Outcome::Invalid,
        "invalid_invocation",
    );
    for (input, exit, message) in [
        ("\r", Outcome::Invalid, "Enter a nonempty credential value"),
        (
            "fixture-never-echo-credential\x03",
            Outcome::Refused,
            "Credential input was cancelled or unavailable",
        ),
    ] {
        let captured = prompt(&mut fixture.isolated(&set), Some(input.as_bytes()))?;
        assert_eq!(captured.status.code(), Some(i32::from(exit.code())));
        assert!(captured.terminal.contains(message));
        assert_eq!(captured.stdout, b"");
        assert!(!fixture.root.join(ISOLATED).exists());
    }
    let lost = prompt(&mut fixture.isolated(&set), None)?;
    assert_eq!(lost.status.code(), Some(i32::from(Outcome::Refused.code())));
    assert_eq!(lost.terminal.matches("secret_interrupted").count(), 1);
    assert!(lost.terminal.contains("\x1b[?25h"));
    assert_eq!(lost.stdout, b"");
    assert!(!fixture.root.join(ISOLATED).exists());
    let captured = prompt(
        &mut fixture.isolated(&set),
        Some(b"fixture-never-echo-credential\r"),
    )?;
    assert!(captured.status.success(), "{}", captured.terminal);
    assert_eq!(captured.stdout, b"Stored credential.\n");
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(fixture.root.clone(), Some("isolated".into()), None),
        |_: &str| None,
    );
    let declaration = Declaration::legacy(
        LegacyId::try_new("core.github-token").expect("valid ID"),
        None,
    )
    .expect("declared ID");
    assert_eq!(
        session
            .resolve(&declaration, None)
            .expect("resolve")
            .expect("stored value")
            .value
            .expose_secret(),
        SECRET
    );
    Ok(())
}

#[test]
#[trace("FR-083-AC-2", "FR-083-AC-3")]
fn catalog_commands_bind_storage_and_refuse_missing_or_changed_authority() -> io::Result<()> {
    let fixture = Fixture::new();
    fixture.npm();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let origin = format!("https://{}", listener.local_addr()?);
    let reference = "core/github-token";
    let add = |source: &str, location: &str| {
        ok(&mut fixture.command(&[
            "marketplace",
            "add",
            source,
            "--kind",
            "private",
            "--location",
            location,
            "--publisher",
            "alpha",
            "--credential-ref",
            reference,
        ]));
    };
    add("fixture", &format!("{origin}/first"));
    let listing = ok(fixture
        .command(&["marketplace", "list", "--json"])
        .env("IX_AGE_STORE", "invalid-fixture-selector"));
    assert!(listing.contains(reference));
    ok(&mut fixture.isolated(&["secrets", "age", "import"]));
    let which = ["secrets", "which", reference];
    assert_eq!(ok(&mut fixture.isolated(&which)).trim(), "unset");
    let refresh = ["marketplace", "refresh", "--source", "fixture", "--json"];
    let failed = failure(
        fixture.json(&refresh).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert!(!failed.to_string().contains(&origin));
    assert_eq!(
        listener.accept().expect_err("no network call").kind(),
        io::ErrorKind::WouldBlock
    );
    failure(
        &mut fixture.json(&["search", "--source", "fixture", "--offline", "--json"]),
        Outcome::Refused,
        "offline_catalog_cache_miss",
    );
    let set = ["secrets", "set", reference];
    assert!(
        prompt(&mut fixture.isolated(&set), Some(b" \r"))?
            .status
            .success()
    );
    let invalid = failure(
        fixture.json(&refresh).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert!(!invalid.to_string().contains(&origin));
    assert_eq!(
        listener
            .accept()
            .expect_err("invalid header has no request")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(
        prompt(
            &mut fixture.isolated(&set),
            Some(b"Bearer fixture-never-echo-credential\r")
        )?
        .status
        .success()
    );
    assert_eq!(ok(&mut fixture.isolated(&which)).trim(), "age-file");
    add("ambiguous", &format!("{origin}/other"));
    failure(
        fixture.json(&which).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "secret_catalog_binding_denied",
    );
    ok(&mut fixture.command(&["marketplace", "remove", "ambiguous"]));
    ok(&mut fixture.command(&["marketplace", "remove", "fixture"]));
    add("fixture", &format!("{origin}/changed"));
    failure(
        fixture.json(&refresh).env("IX_AGE_STORE", "isolated"),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert_eq!(
        listener
            .accept()
            .expect_err("changed tuple has no credential to send")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    Ok(())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("fixture metadata")
        .permissions()
        .mode()
        & 0o7777
}

fn add_private<'a>(reference: &'a str, id: &'a str) -> [&'a str; 11] {
    [
        "marketplace",
        "add",
        id,
        "--kind",
        "private",
        "--location",
        "https://vendor.example.test/index.json",
        "--publisher",
        "alpha",
        "--credential-ref",
        reference,
    ]
}

#[test]
#[trace("FR-072-AC-6", "FR-080-AC-11")]
fn marketplace_creates_a_root_that_age_admits_and_leaves_existing_modes() {
    let fixture = Fixture::new();
    let add = add_private("core/github-token", "fixture");
    let which = ["secrets", "which", "core.github-token"];
    let fresh = fixture.root.join("fresh/config");
    ok(&mut Fixture::group_writable(&fresh, &add));
    for created in [
        &*fixture.root.join("fresh"),
        &fresh,
        &fresh.join("marketplace"),
    ] {
        assert_eq!(mode(created), 0o700);
    }
    assert_eq!(
        ok(&mut Fixture::group_writable(&fresh, &which)).trim(),
        "unset"
    );

    let existing = fixture.root.join("existing");
    fs::create_dir(&existing).expect("root of an earlier program");
    protect(&existing, 0o775);
    ok(&mut Fixture::group_writable(&existing, &add));
    let named = existing.display().to_string();
    for args in [&which[..], &["secrets", "age", "import"]] {
        let run = || {
            let mut command = Fixture::group_writable(&existing, args);
            command.env("IX_AGE_STORE", "isolated");
            command
        };
        let diagnostic = failure(
            run().arg("--diagnostics-format=json"),
            Outcome::Refused,
            "secret_permissions_denied",
        );
        assert_eq!(
            diagnostic.get("path").and_then(Value::as_str),
            Some(named.as_str())
        );
        let output = run().output().expect("human refusal");
        // Human diagnostics wrap at the terminal width, including inside a path.
        let unwrapped: String = String::from_utf8_lossy(&output.stderr)
            .split_whitespace()
            .collect();
        assert!(unwrapped.contains(&named), "{unwrapped}");
    }
    let refresh = ["marketplace", "refresh", "--source", "fixture"];
    let diagnostic = failure(
        Fixture::group_writable(&existing, &refresh)
            .env("IX_AGE_STORE", "isolated")
            .arg("--diagnostics-format=json"),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert_eq!(
        diagnostic.get("path").and_then(Value::as_str),
        Some(named.as_str())
    );
    assert_eq!(mode(&existing), 0o775);
    assert!(!existing.join("rust-state").exists());

    protect(&existing, 0o700);
    assert_eq!(
        ok(&mut Fixture::group_writable(&existing, &which)).trim(),
        "unset"
    );
}

#[test]
#[trace("FR-080-AC-12")]
fn a_linked_root_selects_the_same_stores_as_its_target() -> io::Result<()> {
    let fixture = Fixture::new();
    let parent = fixture.root.join("real");
    let root = parent.join("config");
    fs::create_dir_all(&root)?;
    protect(&parent, 0o700);
    protect(&root, 0o700);
    seed_npm(&root);
    let linked_root = fixture.root.join("root-link");
    let linked_parent = fixture.root.join("parent-link");
    symlink(&root, &linked_root)?;
    symlink(&parent, &linked_parent)?;
    let nested = linked_parent.join("config");
    let reference = "core/fixture-token";
    let which = ["secrets", "which", "core.github-token"];
    let isolated = |root: &Path, args: &[&str]| {
        let mut command = Fixture::at(root, Command::new(IX), args);
        command.env("IX_AGE_STORE", "isolated");
        command
    };

    ok(&mut isolated(
        &linked_root,
        &add_private(reference, "fixture"),
    ));
    ok(&mut isolated(&linked_root, &["secrets", "age", "import"]));
    let set = ["secrets", "set", reference];
    let provisioned = prompt(
        &mut isolated(&nested, &set),
        Some(b"fixture-never-echo-credential\r"),
    )?;
    assert!(provisioned.status.success(), "{}", provisioned.terminal);
    for selected in [&root, &linked_root, &nested] {
        for id in ["core.github-token", reference] {
            assert_eq!(
                ok(&mut isolated(selected, &["secrets", "which", id])).trim(),
                "age-file"
            );
        }
        let mut shared = Fixture::at(selected, Command::new(IX), &which);
        assert_eq!(ok(&mut shared).trim(), "age-file");
    }

    let absent = linked_parent.join("absent");
    assert_eq!(ok(&mut isolated(&absent, &which)).trim(), "unset");
    assert!(!parent.join("absent").exists());

    let dangling = fixture.root.join("dangling");
    symlink(fixture.root.join("missing"), &dangling)?;
    let mut command = isolated(&dangling, &which);
    command.arg("--diagnostics-format=json");
    failure(&mut command, Outcome::Refused, "secret_age_alias");
    Ok(())
}

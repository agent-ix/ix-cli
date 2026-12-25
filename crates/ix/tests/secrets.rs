// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native secret and catalog command fixtures using disposable age stores.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_secrets::{AgeStores, BackendMode, Declaration, LegacyId, Session, SystemKeyring};
use ix_trace_rs::trace;
use nix::fcntl::{OFlag, open};
use nix::poll::{PollFd, PollFlags, poll};
use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
use nix::sys::stat::Mode;
use nix::sys::termios::tcgetattr;
use serde_json::Value;
use tempfile::TempDir;

const IX: &str = env!("CARGO_BIN_EXE_ix");
const FIXTURE_IDENTITY: &[u8] =
    include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const FIXTURE_BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
const ISOLATED: &str = "rust-state/age/legacy";
const PROMPT: &str = "Enter credential value";
const SECRET: &str = "fixture-never-echo-credential";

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
        let blobs = self.root.join("secrets.d");
        fs::create_dir(&blobs).expect("source blob directory");
        protect(&blobs, 0o700);
        overwrite(&self.root.join("secrets.key"), FIXTURE_IDENTITY);
        overwrite(&blobs.join("core.age"), FIXTURE_BLOB);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(IX);
        command
            .env_clear()
            .current_dir(&self.root)
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
            .args(["--config-root"])
            .arg(&self.root)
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
#[trace("FR-078-AC-4", "FR-082-AC-1")]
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
        AgeStores::new(fixture.root.clone(), Some("isolated".into())),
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
#[trace("FR-083-AC-2")]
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

struct PromptChild(Child);

impl Drop for PromptChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

struct Capture {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    terminal: String,
}

fn prompt(command: &mut Command, input: Option<&[u8]>) -> io::Result<Capture> {
    let (mut master, slave) = pty()?;
    let (mut input_handle, input_slave) = if input.is_some() {
        (Some(master.try_clone()?), slave.try_clone()?)
    } else {
        let (input_master, input_slave) = pty()?;
        (Some(input_master), input_slave)
    };
    let before = tcgetattr(&slave)?;
    let mut child = PromptChild(
        command
            .stdin(Stdio::from(input_slave))
            .stdout(Stdio::piped())
            .stderr(Stdio::from(slave.try_clone()?))
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut transcript = Vec::new();
    while !String::from_utf8_lossy(&transcript).contains(PROMPT) {
        read_available(&mut master, &mut transcript, deadline)?;
    }
    input_handle
        .as_mut()
        .ok_or_else(|| io::Error::other("no input PTY"))?
        .write_all(input.unwrap_or(b"x"))?;
    if input.is_none() {
        while !String::from_utf8_lossy(&transcript).contains('•') {
            read_available(&mut master, &mut transcript, deadline)?;
        }
    }
    drop(input_handle);
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        read_available(&mut master, &mut transcript, deadline)?;
    };
    assert_eq!(
        before,
        tcgetattr(&slave)?,
        "the diagnostic terminal exits in its original mode"
    );
    drop(slave);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    match master.read_to_end(&mut transcript) {
        Ok(_) => (),
        Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => (),
        Err(error) => return Err(error),
    }
    let mut stdout = Vec::new();
    child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?
        .read_to_end(&mut stdout)?;
    let terminal = String::from_utf8_lossy(&transcript).into_owned();
    assert!(!terminal.contains(SECRET));
    assert!(!String::from_utf8_lossy(&stdout).contains(SECRET));
    Ok(Capture {
        status,
        stdout,
        terminal,
    })
}

fn pty() -> io::Result<(File, File)> {
    let options = OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
    let master = posix_openpt(options)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let slave = open(ptsname_r(&master)?.as_str(), options, Mode::empty())?;
    Ok((File::from(OwnedFd::from(master)), File::from(slave)))
}

fn read_available(
    master: &mut File,
    transcript: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<()> {
    if Instant::now() >= deadline || transcript.len() > 128 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "native credential prompt did not complete within its fixture bounds",
        ));
    }
    let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
    if poll(&mut fds, 50_u16)? > 0 {
        let mut buffer = [0; 4096];
        let read = master.read(&mut buffer)?;
        transcript.extend_from_slice(
            buffer
                .get(..read)
                .ok_or_else(|| io::Error::other("invalid terminal read length"))?,
        );
    }
    Ok(())
}

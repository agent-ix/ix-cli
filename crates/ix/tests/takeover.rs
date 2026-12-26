// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The switch from the npm `ix` on disposable homes (FR-204). Every command pins the age
//! backend, so none of them opens an operating-system keyring.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_cli_kit::Outcome;
use ix_secrets::{
    AgeStores, BackendMode, Declaration, LegacyId, SecretValue, Session, SystemKeyring,
};
use ix_trace_rs::trace;
use serde_json::Value;

#[path = "support/approval.rs"]
mod approval;

const IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
const CORE_TRUE: &str = "telemetry:\n  enabled: true\nupdateCheck:\n  enabled: true\n";
const LOCAL_TRUE: &str = "domain:\n  enableExternal: true\n";
const SETTINGS: [(&str, &[&str]); 3] = [
    ("core.telemetry.enabled", &["telemetry.enabled"]),
    ("core.updateCheck.enabled", &["updateCheck.enabled"]),
    (
        "local.domain.enableExternal",
        &["local", "domain.enableExternal"],
    ),
];
const TAKEOVER: [&str; 2] = ["config", "takeover"];
const REMOVE: [&str; 3] = ["secrets", "rm", "core.github-token"];
const WHICH: [&str; 3] = ["secrets", "which", "core.github-token"];

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

struct Home {
    _temp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
}

impl Home {
    /// A home whose config root holds the age store of the npm `ix`.
    fn npm() -> Result<Self> {
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let base = temp.path().canonicalize()?;
        let home = Self {
            _temp: temp,
            root: base.join("settings"),
            base,
        };
        for directory in [
            home.base.join("programs"),
            home.root.clone(),
            home.root.join("secrets.d"),
            home.root.join("config.d"),
        ] {
            fs::create_dir(&directory)?;
            fs::set_permissions(&directory, Permissions::from_mode(0o700))?;
        }
        home.write("secrets.key", IDENTITY)?;
        home.write("secrets.d/core.age", BLOB)?;
        Ok(home)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> io::Result<()> {
        let path = self.root.join(name);
        fs::write(&path, bytes)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))
    }

    fn doubtful(&self) -> io::Result<()> {
        self.write("config.yaml", format!("theme: dark\n{CORE_TRUE}"))?;
        self.write("config.d/local.yaml", LOCAL_TRUE)
    }

    fn environment(&self, command: &mut Command) {
        command
            .env_clear()
            .current_dir(&self.base)
            .env("HOME", &self.base)
            .env("PATH", self.base.join("programs"))
            .env("IX_CONFIG_ROOT", &self.root)
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("IX_UPDATE_CHECK", "false")
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("NO_COLOR", "1");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        self.environment(&mut command);
        command.args(args);
        command
    }

    fn ix(&self, args: &[&str]) -> io::Result<Output> {
        self.command(args).output()
    }

    /// The diagnostic records of a command without a terminal.
    fn records(&self, args: &[&str]) -> Result<(Output, Vec<Value>)> {
        let output = self
            .command(args)
            .arg("--diagnostics-format=json")
            .output()?;
        let records = std::str::from_utf8(&output.stderr)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        Ok((output, records))
    }

    fn refused(&self, args: &[&str], outcome: Outcome, kind: &str) -> Result<Value> {
        let before = self.store()?;
        let (output, records) = self.records(args)?;
        let [record] = records.as_slice() else {
            return Err(format!("expected one diagnostic: {records:?}").into());
        };
        assert_eq!(output.status.code(), Some(i32::from(outcome.code())));
        assert_eq!(output.stdout, b"");
        assert_eq!(field(record, "kind"), kind);
        assert_eq!(self.store()?, before);
        Ok(record.clone())
    }

    fn store(&self) -> io::Result<[Option<Vec<u8>>; 3]> {
        let read = |name| match fs::read(self.root.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        };
        Ok([
            read("secrets.key")?,
            read("secrets.d/core.age")?,
            read("secrets.d/local.age")?,
        ])
    }

    /// Puts an `ix` that belongs to the npm package at `script` on `PATH`.
    fn link(&self, script: &Path) -> io::Result<PathBuf> {
        let program = self.base.join("programs/ix");
        symlink(script, &program)?;
        Ok(program)
    }

    fn typescript(&self) -> io::Result<PathBuf> {
        let package = self.base.join("lib/node_modules/@agent-ix/ix");
        fs::create_dir_all(package.join("bin"))?;
        fs::write(
            package.join("package.json"),
            r#"{"name":"@agent-ix/ix","version":"0.10.3","oclif":{"bin":"ix"}}"#,
        )?;
        let script = package.join("bin/ix.js");
        fs::write(&script, "#!/usr/bin/env node\n")?;
        fs::set_permissions(&script, Permissions::from_mode(0o755))?;
        self.link(&script)
    }

    fn set_secret(&self, id: &str, value: &str) -> Result {
        let stores = AgeStores::new(
            self.root.clone(),
            None,
            Some(self.base.join("programs").into()),
        );
        let session = Session::new(BackendMode::AgeFile, SystemKeyring, stores, |_: &str| {
            None::<OsString>
        });
        let declaration = Declaration::legacy(LegacyId::try_new(id)?, None)?;
        session.set(&declaration, &SecretValue::new(value), &|| false)?;
        Ok(())
    }
}

fn field<'a>(record: &'a Value, name: &str) -> &'a str {
    record.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn success(output: &Output) -> String {
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{diagnostics}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Subjects of the reported settings, each of which must name its confirming commands.
fn unconfirmed(records: &[Value]) -> Vec<&str> {
    records
        .iter()
        .filter(|record| field(record, "kind") == "setting_unconfirmed")
        .map(|record| {
            let subject = field(record, "subject");
            let (_, arguments) = SETTINGS
                .iter()
                .find(|(name, _)| *name == subject)
                .expect("a known setting");
            let remedy = field(record, "remedy");
            for value in ["true", "false"] {
                let command = format!("`ix config set {} {value}`", arguments.join(" "));
                assert!(remedy.contains(&command), "{remedy}");
            }
            subject
        })
        .collect()
}

fn notices(output: &Output) -> usize {
    String::from_utf8_lossy(&output.stderr)
        .matches("is stored as true")
        .count()
}

fn confirm(home: &Home, setting: &[&str], value: &str) -> Output {
    approval::watch(home.command(&[&["config", "set"][..], setting, &[value]].concat()))
}

#[trace("FR-204-AC-1", "FR-204-AC-5", "FR-204-AC-6")]
#[test]
fn the_operator_gives_and_returns_the_write_authority() -> Result {
    let home = Home::npm()?;
    let refused = |home: &Home| -> Result {
        let record = home.refused(&REMOVE, Outcome::Refused, "secret_shared_age_read_only")?;
        assert!(field(&record, "message").contains("ix config takeover"));
        assert_eq!(success(&home.ix(&WHICH)?), "age-file");
        Ok(())
    };
    // First run, a doctor and an update check give no authority.
    let _ = home.ix(&["doctor"])?;
    let _ = home.ix(&["update", "--check", "--offline"])?;
    refused(&home)?;
    let _ = home.refused(&TAKEOVER, Outcome::Invalid, "invalid_invocation")?;
    let both = home.ix(&["config", "takeover", "--yes", "--undo"])?;
    assert_eq!(both.status.code(), Some(i32::from(Outcome::Invalid.code())));
    refused(&home)?;

    let before = home.store()?;
    let taken = success(&home.ix(&["config", "takeover", "--yes"])?);
    assert!(taken.contains("The Rust ix now writes this age store."));
    let repeated = success(&home.ix(&["config", "takeover", "--yes"])?);
    assert!(repeated.contains("The Rust ix already writes this age store."));
    assert_eq!(home.store()?, before);
    let undone = success(&home.ix(&["config", "takeover", "--undo"])?);
    assert!(undone.contains("The npm ix writes this age store again."));
    refused(&home)?;
    let absent = success(&home.ix(&["config", "takeover", "--undo"])?);
    assert!(absent.contains("No takeover is recorded."));

    success(&home.ix(&["config", "takeover", "--yes"])?);
    success(&home.ix(&REMOVE)?);
    assert_eq!(success(&home.ix(&WHICH)?), "unset");
    assert_eq!(home.store()?, [Some(IDENTITY.to_vec()), None, None]);
    Ok(())
}

#[trace("FR-204-AC-5", "FR-204-AC-6")]
#[test]
fn a_terminal_takeover_needs_the_operators_confirmation() -> Result {
    let home = Home::npm()?;
    let before = home.store()?;
    let declined = approval::answer(home.command(&TAKEOVER), "n");
    assert_eq!(success(&declined), "Cancelled. Nothing changed.");
    let plan = String::from_utf8_lossy(&declined.stderr).into_owned();
    assert!(
        plan.contains("outside PATH") && plan.contains("version manager"),
        "{plan}"
    );
    assert!(!home.root.join("rust-state").exists());
    let accepted = approval::answer(home.command(&TAKEOVER), "y");
    assert!(success(&accepted).contains("The Rust ix now writes this age store."));
    assert_eq!(home.store()?, before);
    success(&home.ix(&REMOVE)?);
    Ok(())
}

#[trace("FR-204-AC-6")]
#[test]
fn a_typescript_ix_on_the_path_is_named_and_blocks_writes() -> Result {
    const KIND: &str = "secret_typescript_ix_present";
    let home = Home::npm()?;
    let program = home.typescript()?;
    let blocked = |args: &[&str]| -> Result {
        let record = home.refused(args, Outcome::Refused, KIND)?;
        assert_eq!(Some(field(&record, "path")), program.to_str());
        Ok(())
    };
    blocked(&["config", "takeover", "--yes"])?;
    fs::remove_file(&program)?;
    success(&home.ix(&["config", "takeover", "--yes"])?);
    home.typescript()?;
    blocked(&REMOVE)?;
    success(&home.ix(&["config", "takeover", "--undo"])?);
    fs::remove_file(&program)?;
    let _ = home.refused(&REMOVE, Outcome::Refused, "secret_shared_age_read_only")?;
    Ok(())
}

#[trace("FR-204-AC-4", "FR-204-AC-8", "FR-204-AC-9")]
#[test]
fn settings_that_npm_may_have_changed_are_named_until_they_are_confirmed() -> Result {
    const GET: [&str; 3] = ["config", "get", "theme"];
    const DOCTORS: [&[&str]; 2] = [&["doctor"], &["config", "doctor"]];
    let home = Home::npm()?;
    home.doubtful()?;
    // A store that others can read is not taken over, and the notice does not depend on it.
    let blob = home.root.join("secrets.d/core.age");
    fs::set_permissions(&blob, Permissions::from_mode(0o644))?;
    let record = home.refused(
        &["config", "takeover", "--yes"],
        Outcome::Refused,
        "secret_permissions_denied",
    )?;
    assert_eq!(Some(field(&record, "path")), blob.to_str());
    assert!(field(&record, "remedy").contains("access control list"));
    fs::set_permissions(&blob, Permissions::from_mode(0o600))?;

    let shown = approval::watch(home.command(&GET));
    assert_eq!(notices(&shown), 3, "{shown:?}");
    let (piped, records) = home.records(&GET)?;
    assert_eq!(records, Vec::<Value>::new());
    assert_eq!((shown.status, &shown.stdout), (piped.status, &piped.stdout));
    for silent in [&["version"][..], &["--help"], &["completion", "bash"]] {
        assert_eq!(notices(&approval::watch(home.command(silent))), 0);
    }
    // The stored values stay in effect.
    for (_, setting) in SETTINGS.iter().skip(1) {
        let read = home
            .command(&[&["config", "get"][..], *setting].concat())
            .env_remove("IX_UPDATE_CHECK")
            .output()?;
        let read = success(&read);
        assert!(read.contains("true"), "{read}");
    }

    // Another edit confirms nothing.
    let edited = approval::watch(home.command(&["config", "set", "theme", "dark"]));
    success(&edited);
    assert_eq!(notices(&edited), 3);
    for (index, (_, setting)) in SETTINGS.iter().enumerate() {
        let confirmed = confirm(&home, setting, "true");
        success(&confirmed);
        assert_eq!(notices(&confirmed), 2 - index, "{setting:?}");
    }
    assert_eq!(notices(&approval::watch(home.command(&GET))), 0);
    success(&home.ix(&["config", "set", "theme", "light"])?);
    assert_eq!(notices(&approval::watch(home.command(&GET))), 0);

    // Another program writes the files and leaves `true`.
    let confirmed = [
        home.records(&["doctor"])?,
        home.records(&["config", "doctor"])?,
    ];
    std::thread::sleep(std::time::Duration::from_millis(20));
    for file in ["config.yaml", "config.d/local.yaml"] {
        let path = home.root.join(file);
        fs::write(&path, fs::read(&path)?)?;
    }
    for (doctor, (before, records)) in DOCTORS.iter().zip(confirmed) {
        assert_eq!(unconfirmed(&records), [""; 0]);
        let (after, records) = home.records(doctor)?;
        assert_eq!(unconfirmed(&records), SETTINGS.map(|(subject, _)| subject));
        assert_eq!(
            (after.status, after.stdout),
            (before.status, before.stdout),
            "{doctor:?}"
        );
    }
    success(&confirm(&home, &["local", "domain.enableExternal"], "true"));
    assert_eq!(notices(&approval::watch(home.command(&GET))), 2);
    for (_, setting) in SETTINGS.iter().take(2) {
        success(&confirm(&home, setting, "false"));
    }
    assert_eq!(notices(&approval::watch(home.command(&GET))), 0);
    Ok(())
}

/// The refusal on a filesystem that the age store does not admit. `TMPDIR` selects it.
#[ignore = "requires a disposable TMPDIR on XFS, OverlayFS or an unadmitted macOS volume"]
#[trace("FR-204-AC-4", "FR-204-AC-7")]
#[test]
fn an_unadmitted_filesystem_is_refused_with_the_choices() -> Result {
    let home = Home::npm()?;
    home.doubtful()?;
    let record = home.refused(
        &["config", "takeover", "--yes"],
        Outcome::Refused,
        "secret_age_unavailable",
    )?;
    assert!(home.root.starts_with(field(&record, "path")));
    for choice in [
        "ix secrets set",
        "environment variable",
        "supported filesystem",
        "npm install -g @agent-ix/ix@0.10.3",
    ] {
        assert!(field(&record, "remedy").contains(choice), "{record}");
    }
    assert!(!home.root.join("rust-state").exists());
    let (_, records) = home.records(&["config", "doctor"])?;
    assert_eq!(unconfirmed(&records).len(), 3);
    if let Some(launcher) = std::env::var_os("IX_BASELINE_LAUNCHER") {
        assert!(npm_reads(&home, &launcher, "core.github-token")?);
    }
    Ok(())
}

fn npm(home: &Home, launcher: &OsStr, args: &[&str]) -> io::Result<Output> {
    let node = std::env::var_os("IX_BASELINE_NODE").unwrap_or_else(|| "node".into());
    let mut command = Command::new(node);
    home.environment(&mut command);
    command.arg(launcher).args(args).output()
}

fn npm_reads(home: &Home, launcher: &OsStr, id: &str) -> io::Result<bool> {
    npm(home, launcher, &["secrets", "which", id])
        .map(|output| success(&output).contains("age-file"))
}

#[trace("FR-204-AC-1", "FR-204-AC-4", "FR-204-AC-6", "FR-204-AC-9")]
#[test]
#[ignore = "requires the pinned npm launcher from the compatibility replay instructions"]
fn the_npm_binary_and_the_host_share_one_home_across_the_switch() -> Result {
    const GITHUB: &str = "core.github-token";
    const GHCR: &str = "local.ghcr-token";
    let launcher =
        std::env::var_os("IX_BASELINE_LAUNCHER").ok_or("pinned npm launcher required")?;
    let home = Home::npm()?;
    let run = |args: &[&str]| npm(&home, &launcher, args).map(|output| success(&output));
    run(&["config", "set", "theme", "dark"])?;
    for (_, setting) in SETTINGS {
        run(&[&["config", "set"][..], setting, &["false"]].concat())?;
    }
    assert!(success(&home.ix(&["config", "get", "theme"])?).contains("dark"));
    let (_, records) = home.records(&["config", "doctor"])?;
    assert_eq!(unconfirmed(&records), SETTINGS.map(|(subject, _)| subject));

    success(&home.ix(&["config", "takeover", "--yes"])?);
    assert_eq!(success(&home.ix(&WHICH)?), "age-file");
    home.set_secret(GHCR, "synthetic-token")?;
    assert!(npm_reads(&home, &launcher, GITHUB)? && npm_reads(&home, &launcher, GHCR)?);
    success(&home.ix(&REMOVE)?);
    assert!(!npm_reads(&home, &launcher, GITHUB)?);

    let program = home.link(Path::new(&launcher))?;
    let remove = ["secrets", "rm", GHCR];
    let _ = home.refused(&remove, Outcome::Refused, "secret_typescript_ix_present")?;
    assert!(npm_reads(&home, &launcher, GHCR)?);
    run(&remove)?;
    assert!(!npm_reads(&home, &launcher, GHCR)?);
    fs::remove_file(program)?;

    for (_, setting) in SETTINGS {
        success(&home.ix(&[&["config", "set"][..], setting, &["true"]].concat())?);
    }
    run(&["config", "set", "theme", "light"])?;
    let (_, records) = home.records(&["config", "doctor"])?;
    assert_eq!(
        unconfirmed(&records),
        ["core.telemetry.enabled", "core.updateCheck.enabled"]
    );
    Ok(())
}

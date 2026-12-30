// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Candidates made from scripts that answer as `ix`. npm runs offline with its own
//! prefix and cache.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ix_dist::release::{Decision, SourceAvailability};
use ix_dist::{Code, Record, archive, assemble, assemble_approved, install, rollback};
use ix_trace_rs::trace;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

/// Another test that starts a process could inherit a write handle of a new binary,
/// which then cannot be executed.
static PROCESSES: Mutex<()> = Mutex::new(());

const MODULE: &str = r#"id = "agent-ix/flow"
[[commands]]
root = "flow"
[[commands.routes]]
path = []
[[commands.routes]]
path = ["run"]
"#;

struct Fixture {
    root: TempDir,
    _processes: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let fixture = Self {
            _processes: PROCESSES.lock().unwrap_or_else(PoisonError::into_inner),
            root: tempfile::tempdir()?,
        };
        fs::create_dir_all(fixture.path("repo/crates/ix-flow/module"))?;
        fs::write(
            fixture.path("repo/crates/ix-flow/module/ix-module.toml"),
            MODULE,
        )?;
        fs::write(fixture.path("repo/LICENSE"), "license text")?;
        fs::write(
            fixture.path("repo/Cargo.toml"),
            "[workspace.package]\nlicense = \"AGPL-3.0-or-later\"\n",
        )?;
        fs::write(
            fixture.path("repo/Cargo.lock"),
            "source = \"git+https://example.test/kit#aa\"\nsource = \"registry+x\"\n",
        )?;
        fixture.git(&["init", "-q"])?;
        fixture.commit("previous")?;
        fixture.git(&["tag", PREVIOUS])?;
        fs::write(fixture.path("state"), "1")?;
        Ok(fixture)
    }

    fn path(&self, location: &str) -> PathBuf {
        self.root.path().join(location)
    }

    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(["-c", "commit.gpgsign=false", "-C"])
            .arg(self.path("repo"))
            .args(args)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn commit(&self, message: &str) -> TestResult {
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-q", "--allow-empty", "-m", message])?;
        Ok(())
    }

    /// A binary of the current commit that reads state up to version `reads`.
    fn binary(
        &self,
        source_state: &str,
        formats: &str,
        reads: u8,
    ) -> Result<PathBuf, Box<dyn Error>> {
        let revision = self.git(&["rev-parse", "HEAD"])?;
        let state = self.path("state");
        let body = format!(
            r#"#!/bin/sh
# GLIBC_2.17 GLIBC_2.9
case "$*" in
"version --json") echo '{{"version":"1.0.0","revision":"{revision}","source_state":"{source_state}"{formats},"later":1}}' ;;
"--help") printf 'TOPICS\n  config  Settings\n\nCOMMANDS\n  up      Deploy\n          selected\n  help    Help\n' ;;
"--diagnostics-format=json board"|"--diagnostics-format=json relay") echo '{{"kind":"command_not_found","message":"Unknown command.","severity":"error","remedy":"ix --help"}}' >&2; exit 5 ;;
"config --help") printf 'COMMANDS\n  config get   Read\n  config help  Help\n' ;;
"modules") [ "$(cat '{}')" -le {reads} ] ;;
"echo "*) shift; echo "$*"; exit 7 ;;
"terminate") kill -TERM $$ ;;
esac
"#,
            state.display()
        );
        let path = self.path("ix");
        fs::write(&path, body)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    /// Archives the current commit into a new directory.
    fn archived(
        &self,
        name: &str,
        formats: &str,
        reads: u8,
    ) -> Result<(PathBuf, Record), Box<dyn Error>> {
        let directory = self.path(name);
        fs::create_dir(&directory)?;
        let record = archive(
            &self.path("repo"),
            &self.binary("clean", formats, reads)?,
            None,
            &directory,
        )?;
        Ok((directory, record))
    }
}

/// Tag of the first commit in the fixture repository.
const PREVIOUS: &str = "rust-v0.1.0";
const FORMATS: &str = r#","state_formats":{"module-generations":1}"#;

fn sha256(path: &Path) -> std::io::Result<String> {
    Ok(hex::encode(Sha256::digest(fs::read(path)?)))
}

fn code<T>(result: Result<T, ix_dist::Error>) -> Option<Code> {
    result.err().map(|error| error.code())
}

fn files(directory: &Path) -> std::io::Result<usize> {
    Ok(fs::read_dir(directory)?.count())
}

#[test]
#[trace("FR-214-AC-1")]
fn a_clean_binary_is_archived_with_its_source_and_others_are_refused() -> TestResult {
    let fixture = Fixture::new()?;
    let (first, record) = fixture.archived("first", FORMATS, 1)?;
    let (second, again) = fixture.archived("second", FORMATS, 1)?;
    assert_eq!(record, again);
    assert_eq!(
        fs::read(first.join(&record.archive.file))?,
        fs::read(second.join(&record.archive.file))?
    );
    assert_eq!(record.version, "1.0.0");
    assert_eq!(record.revision, fixture.git(&["rev-parse", "HEAD"])?);
    assert_eq!(record.license, "AGPL-3.0-or-later");
    assert_eq!(record.inputs.git_sources, ["https://example.test/kit#aa"]);
    assert_eq!(
        record.inputs.cargo_lock_sha256,
        sha256(&fixture.path("repo/Cargo.lock"))?
    );
    assert_eq!(record.binary_sha256, sha256(&fixture.path("ix"))?);
    assert_eq!(
        record.archive.sha256,
        sha256(&first.join(&record.archive.file))?
    );
    let glibc = cfg!(target_os = "linux").then_some("2.17");
    assert_eq!(record.glibc.as_deref(), glibc);
    assert_eq!(record.state_formats.get("module-generations"), Some(&1));
    assert_eq!(record.inventory.standard, ["config get", "up"]);
    let [flow] = record.inventory.optional.as_slice() else {
        return Err("one optional module".into());
    };
    assert_eq!(
        (&*flow.module, &*flow.routes),
        (
            "agent-ix/flow",
            &["flow".to_owned(), "flow run".to_owned()][..]
        )
    );

    let output = fixture.path("refused");
    fs::create_dir(&output)?;
    let repository = fixture.path("repo");
    let dirty = fixture.binary("dirty", FORMATS, 1)?;
    assert_eq!(
        code(archive(&repository, &dirty, None, &output)),
        Some(Code::Identity)
    );
    fs::write(&dirty, "#!/bin/sh\necho ix 1.0.0\n")?;
    assert_eq!(
        code(archive(&repository, &dirty, None, &output)),
        Some(Code::Identity)
    );
    let unknown = fixture.binary("clean", FORMATS, 1)?;
    let body = fs::read_to_string(&unknown)?.replace(&record.revision, &"a".repeat(40));
    fs::write(&unknown, body)?;
    assert_eq!(
        code(archive(&repository, &unknown, None, &output)),
        Some(Code::Inputs)
    );
    assert_eq!(files(&output)?, 0);
    Ok(())
}

#[test]
#[trace("FR-214-AC-2")]
fn records_that_disagree_or_changed_archives_make_no_packages() -> TestResult {
    let fixture = Fixture::new()?;
    let (directory, record) = fixture.archived("candidate", FORMATS, 1)?;
    let repository = fixture.path("repo");
    let other_target = if record.target == "aarch64-apple-darwin" {
        "x86_64-unknown-linux-gnu"
    } else {
        "aarch64-apple-darwin"
    };
    let other = directory.join(format!("ix-1.0.0-{other_target}.json"));
    let edits: [fn(&mut Record); 2] = [
        |record| record.revision = "b".repeat(40),
        |record| record.inputs.cargo_lock_sha256 = "b".repeat(64),
    ];
    for edit in edits {
        let mut changed = record.clone();
        other_target.clone_into(&mut changed.target);
        edit(&mut changed);
        fs::write(&other, serde_json::to_vec(&changed)?)?;
        assert_eq!(
            code(assemble(&repository, &directory, PREVIOUS)),
            Some(Code::Mismatch)
        );
    }
    fs::remove_file(&other)?;
    assert_eq!(
        code(assemble(&repository, &directory, "absent")),
        Some(Code::Inputs)
    );

    let file = directory.join(&record.archive.file);
    let mut bytes = fs::read(&file)?;
    bytes.push(0);
    fs::write(&file, bytes)?;
    assert_eq!(
        code(assemble(&repository, &directory, PREVIOUS)),
        Some(Code::Mismatch)
    );
    assert_eq!(
        code(install(&directory, &fixture.path("root"))),
        Some(Code::Mismatch)
    );
    assert_eq!(files(&directory)?, 2);
    Ok(())
}

#[test]
#[trace("FR-214-AC-4", "FR-214-AC-5", "FR-057-AC-2")]
fn a_switch_follows_the_declared_formats() -> TestResult {
    let fixture = Fixture::new()?;
    let root = fixture.path("root");
    let elsewhere = fixture.path("bin");
    fs::create_dir(&elsewhere)?;
    fs::write(elsewhere.join("ix"), "npm reference")?;
    let (previous, old) = fixture.archived("previous", "", 1)?;
    fixture.commit("candidate")?;
    let (candidate, new) = fixture.archived("candidate", FORMATS, 1)?;
    fixture.commit("later")?;
    let (later, last) = fixture.archived("later", FORMATS, 2)?;
    let active = root.join("bin/ix");
    let selects = |record: &Record| -> TestResult {
        assert_eq!(
            fs::read_link(&active)?,
            Path::new("../revisions").join(&record.revision).join("ix")
        );
        assert_eq!(sha256(&active)?, record.binary_sha256);
        Ok(())
    };
    for (directory, record) in [(&previous, &old), (&candidate, &new), (&later, &last)] {
        install(directory, &root)?;
        selects(record)?;
    }
    rollback(&root, &new.revision)?;
    selects(&new)?;
    rollback(&root, &last.revision)?;
    selects(&last)?;

    // A record without formats gives no evidence that its binary reads the later state.
    let kept = |record: &Record| {
        fs::read(
            root.join("revisions")
                .join(&record.revision)
                .join("record.json"),
        )
    };
    let records = (kept(&old)?, kept(&new)?, kept(&last)?);
    assert_eq!(
        code(rollback(&root, &old.revision)),
        Some(Code::Incompatible)
    );
    selects(&last)?;
    for (name, formats) in [
        ("lower", r#","state_formats":{"module-generations":0}"#),
        ("other", r#","state_formats":{"modules":2}"#),
        ("absent", ""),
    ] {
        fixture.commit(name)?;
        let (refused, record) = fixture.archived(name, formats, 9)?;
        assert_eq!(
            code(install(&refused, &root)),
            Some(Code::Incompatible),
            "{name}"
        );
        assert!(!root.join("revisions").join(&record.revision).exists());
        selects(&last)?;
    }
    // Binaries that fail the same probe do not prove that either one reads the state.
    fs::write(fixture.path("state"), "9")?;
    fixture.commit("both fail")?;
    let (refused, record) = fixture.archived("both-fail", FORMATS, 2)?;
    assert_eq!(code(install(&refused, &root)), Some(Code::Incompatible));
    assert!(!root.join("revisions").join(&record.revision).exists());
    assert_eq!(
        code(rollback(&root, &new.revision)),
        Some(Code::Incompatible)
    );
    selects(&last)?;
    assert_eq!(fs::read(fixture.path("state"))?, b"9");
    assert_eq!((kept(&old)?, kept(&new)?, kept(&last)?), records);

    fs::write(fixture.path("state"), "1")?;
    assert_eq!(code(rollback(&root, "absent")), Some(Code::Storage));
    fs::remove_file(&active)?;
    assert_eq!(
        code(rollback(&root, &last.revision)),
        Some(Code::Incompatible)
    );
    assert!(!active.try_exists()?);
    assert_eq!(fs::read(elsewhere.join("ix"))?, b"npm reference");
    Ok(())
}

const OPERATOR_TEST: &str = "a_switch_validates_catalog_trust_and_withdrawals_of_the_operator";

/// Runs with the operator root of `IX_CONFIG_ROOT`, which only a new process can set.
#[test]
#[trace("FR-214-AC-4", "FR-214-AC-5")]
fn a_switch_validates_catalog_trust_and_withdrawals_of_the_operator() -> TestResult {
    if let Some(operator) = std::env::var_os("IX_DIST_OPERATOR") {
        return switch_with_operator_state(Path::new(&operator));
    }
    let temporary = tempfile::tempdir()?;
    let operator = temporary.path().join("operator");
    fs::create_dir(&operator)?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", OPERATOR_TEST])
        .env("IX_DIST_OPERATOR", &operator)
        .env("IX_CONFIG_ROOT", &operator)
        .env("HOME", temporary.path())
        .output()?;
    assert!(output.status.success(), "{output:?}");
    // The child wrote its state, so it did not finish early.
    assert!(operator.join("marketplace").is_dir());
    Ok(())
}

fn switch_with_operator_state(operator: &Path) -> TestResult {
    let authority = operator.join("module-lifecycle/v1/authority.json");
    let ledger = operator.join(format!("marketplace/withdrawals-{}.json", "ab".repeat(32)));
    for path in [&authority, &ledger] {
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
    }
    let digest = format!("sha256:{}", "a".repeat(64));
    let trust = json!({
        "version": 2, "root": operator, "serial": 1, "grants": [],
        "trust": [{
            "id": 1, "project": null, "origin": {"kind": "catalog"},
            "artifact": {
                "source": "fixture", "module": "fixture/tool", "version": "1.0.0",
                "platform": "linux/x86_64", "digest": digest,
            },
        }],
        "registrations": {"1": {
            "registration": vec![7; 32], "party": "community", "review": null,
            "assignments": [],
        }},
    })
    .to_string();
    let withdrawal = json!([{
        "module": "fixture/tool", "version": "1.0.0", "digests": [digest],
        "status": "blocked", "reason": "Broken", "revision": 1,
    }])
    .to_string();
    fs::write(&authority, &trust)?;
    fs::set_permissions(&authority, fs::Permissions::from_mode(0o600))?;
    fs::write(authority.with_extension("lock"), "")?;
    fs::write(&ledger, &withdrawal)?;

    let fixture = Fixture::new()?;
    let root = fixture.path("root");
    let (first, old) = fixture.archived("first", "", 1)?;
    install(&first, &root)?;
    fixture.commit("second")?;
    let (second, new) = fixture.archived("second", FORMATS, 1)?;
    let selected = |record: &Record| -> TestResult {
        assert_eq!(
            fs::read_link(root.join("bin/ix"))?,
            Path::new("../revisions").join(&record.revision).join("ix")
        );
        Ok(())
    };
    let later = trust.replace(r#""version":2"#, r#""version":9"#);
    assert_ne!(later, trust);
    let scope = operator
        .join("module-lifecycle/v1/scopes")
        .join("cd".repeat(32));
    for (path, valid, malformed) in [
        (&authority, Some(&*trust), r#"{"version":2}"#),
        (&authority, Some(&*trust), &*later),
        (&ledger, Some(&*withdrawal), "{}"),
        (&scope.join("generations/1.json"), None, "{}"),
    ] {
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, malformed)?;
        assert_eq!(
            code(install(&second, &root)),
            Some(Code::Incompatible),
            "{}: {malformed}",
            path.display()
        );
        selected(&old)?;
        assert!(!root.join("revisions").join(&new.revision).exists());
        assert_eq!(fs::read_to_string(path)?, malformed);
        match valid {
            Some(valid) => fs::write(path, valid)?,
            None => fs::remove_dir_all(&scope)?,
        }
    }
    install(&second, &root)?;
    selected(&new)?;
    assert_eq!(fs::read_to_string(&authority)?, trust);
    assert_eq!(fs::read_to_string(&ledger)?, withdrawal);
    Ok(())
}

fn npm_command(fixture: &Fixture, args: &[&str]) -> Command {
    let mut command = Command::new("npm");
    command
        .args(args)
        .args(["--offline", "--no-audit", "--no-fund"])
        .env("HOME", fixture.path("home"))
        .env("npm_config_prefix", fixture.path("prefix"))
        .env("npm_config_cache", fixture.path("cache"))
        .env("npm_config_registry", "http://127.0.0.1:9/")
        .current_dir(fixture.root.path());
    command
}

fn npm(fixture: &Fixture, args: &[&str]) -> std::io::Result<Output> {
    npm_command(fixture, args).output()
}

/// Installs a TypeScript `ix` that prints `earlier`, as an operator has it before the switch.
fn install_earlier(fixture: &Fixture) -> TestResult {
    let earlier = fixture.path("earlier");
    fs::create_dir_all(&earlier)?;
    fs::create_dir(fixture.path("home"))?;
    fs::write(
        earlier.join("package.json"),
        r#"{"name":"@agent-ix/ix","version":"0.10.3","bin":{"ix":"ix.js"}}"#,
    )?;
    fs::write(
        earlier.join("ix.js"),
        "#!/usr/bin/env node\nconsole.log('earlier');\n",
    )?;
    let packed = npm(fixture, &["pack", "./earlier"])?;
    assert!(packed.status.success(), "{packed:?}");
    let installed = npm(fixture, &["install", "-g", "./agent-ix-ix-0.10.3.tgz"])?;
    assert!(installed.status.success(), "{installed:?}");
    Ok(())
}

#[test]
#[trace("FR-214-AC-7", "FR-205-AC-5")]
fn a_platform_without_an_archive_keeps_its_installed_version() -> TestResult {
    let fixture = Fixture::new()?;
    let (directory, record) = fixture.archived("candidate", FORMATS, 1)?;
    let repository = fixture.path("repo");
    // The other operating system and the other processor. Linux arm64 has no such platform.
    let opposite_target = match &*record.target {
        "x86_64-unknown-linux-gnu" => Some("aarch64-apple-darwin"),
        "aarch64-apple-darwin" => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    };
    if let Some(target) = opposite_target {
        let mut opposite = record.clone();
        target.clone_into(&mut opposite.target);
        let other = directory.join(format!("ix-1.0.0-{}.json", opposite.target));
        fs::write(&other, serde_json::to_vec(&opposite)?)?;
        assert_eq!(
            code(assemble(&repository, &directory, PREVIOUS)),
            Some(Code::Platform)
        );
        assert_eq!(files(&directory)?, 3);
        fs::remove_file(&other)?;
    }
    let candidate = assemble(&repository, &directory, PREVIOUS)?;

    install_earlier(&fixture)?;

    let processor = if record.target.starts_with("x86_64") {
        "arm64"
    } else {
        "x64"
    };
    let preload = fixture.path("processor.js");
    fs::write(
        &preload,
        format!("Object.defineProperty(process, 'arch', {{ value: '{processor}' }});"),
    )?;
    let launcher = candidate.npm.last().ok_or("no launcher")?;
    let launcher = directory.join(&launcher.file).display().to_string();
    let refused = npm_command(&fixture, &["install", "-g", &launcher])
        .env("NODE_OPTIONS", format!("--require={}", preload.display()))
        .output()?;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("EBADPLATFORM"),
        "{refused:?}"
    );
    let kept = Command::new(fixture.path("prefix/bin/ix")).output()?;
    assert_eq!(kept.stdout, b"earlier\n");
    Ok(())
}

#[test]
#[trace("FR-214-AC-7", "FR-205-AC-2", "FR-205-AC-5")]
fn three_platforms_assemble_behind_one_launcher() -> TestResult {
    let fixture = Fixture::new()?;
    let directory = fixture.path("candidate");
    fs::create_dir(&directory)?;
    let platforms = [
        ("aarch64-apple-darwin", "darwin", "arm64"),
        ("aarch64-unknown-linux-gnu", "linux", "arm64"),
        ("x86_64-unknown-linux-gnu", "linux", "x64"),
    ];
    let mut binaries = BTreeMap::new();
    for (reads, (target, os, cpu)) in (1..).zip(platforms) {
        // Each platform has another binary, archived here under the name of that platform.
        let (built, mut record) = fixture.archived(target, FORMATS, reads)?;
        let archive = format!("ix-1.0.0-{target}.tar.gz");
        fs::rename(built.join(&record.archive.file), directory.join(&archive))?;
        record.archive.file = archive;
        target.clone_into(&mut record.target);
        fs::write(
            directory.join(format!("ix-1.0.0-{target}.json")),
            serde_json::to_vec(&record)?,
        )?;
        let package = format!("agent-ix-ix-{os}-{cpu}-1.0.0.tgz");
        binaries.insert(record.binary_sha256, (record.archive.file, package));
    }
    assert_eq!(binaries.len(), 3, "every platform has its own binary");
    let candidate = assemble(&fixture.path("repo"), &directory, PREVIOUS)?;
    assert_eq!(candidate.platforms.len(), 3);
    assert_eq!(candidate.npm.len(), 4);

    let member = |file: &str, name: &str| -> Result<Vec<u8>, Box<dyn Error>> {
        let output = Command::new("tar")
            .arg("-xzOf")
            .arg(directory.join(file))
            .arg(name)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(output.stdout)
    };
    for (recorded, (archive, package)) in &binaries {
        for (file, name) in [(archive, "ix"), (package, "package/bin/ix")] {
            let digest = hex::encode(Sha256::digest(member(file, name)?));
            assert_eq!(&digest, recorded, "{file}");
        }
    }
    let manifest = |file: &str| -> Result<Value, Box<dyn Error>> {
        Ok(serde_json::from_slice(&member(
            file,
            "package/package.json",
        )?)?)
    };
    let mut dependencies = Map::new();
    for (_, os, cpu) in platforms {
        let platform = manifest(&format!("agent-ix-ix-{os}-{cpu}-1.0.0.tgz"))?;
        let name = format!("@agent-ix/ix-{os}-{cpu}");
        assert_eq!(platform.get("name"), Some(&json!(name)));
        assert_eq!(platform.get("os"), Some(&json!([os])));
        assert_eq!(platform.get("cpu"), Some(&json!([cpu])));
        dependencies.insert(name, json!("1.0.0"));
    }
    let launcher = manifest("agent-ix-ix-1.0.0.tgz")?;
    assert_eq!(launcher.get("os"), Some(&json!(["darwin", "linux"])));
    assert_eq!(launcher.get("cpu"), Some(&json!(["arm64", "x64"])));
    assert_eq!(
        launcher.get("optionalDependencies"),
        Some(&Value::Object(dependencies))
    );

    // npm admits macOS on Intel from these lists, so the launcher has to refuse it.
    install_earlier(&fixture)?;
    let preload = fixture.path("intel-mac.js");
    fs::write(
        &preload,
        "Object.defineProperty(process, 'platform', { value: 'darwin' });\
         Object.defineProperty(process, 'arch', { value: 'x64' });",
    )?;
    let intel = format!("--require={}", preload.display());
    let launcher = candidate.npm.last().ok_or("no launcher")?;
    let launcher = directory.join(&launcher.file).display().to_string();
    let installed = npm_command(&fixture, &["install", "-g", &launcher])
        .env("NODE_OPTIONS", &intel)
        .output()?;
    assert!(installed.status.success(), "{installed:?}");
    let refused = Command::new(fixture.path("prefix/bin/ix"))
        .env("NODE_OPTIONS", &intel)
        .output()?;
    let text = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(2), "{text}");
    assert_eq!(refused.stdout, b"");
    for expected in [
        "ix cannot start on darwin-x64",
        "npm install -g @agent-ix/ix@0.10.3",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    Ok(())
}

#[test]
#[trace(
    "FR-214-AC-3",
    "FR-214-AC-6",
    "FR-205-AC-2",
    "FR-205-AC-6",
    "FR-057-AC-2",
    "FR-057-AC-4"
)]
fn npm_installs_the_archived_binary_and_the_launcher_starts_only_a_fitting_one() -> TestResult {
    let fixture = Fixture::new()?;
    let (directory, record) = fixture.archived("candidate", FORMATS, 1)?;
    let candidate = assemble(&fixture.path("repo"), &directory, PREVIOUS)?;
    assert_eq!(
        candidate.previous.revision,
        fixture.git(&["rev-parse", PREVIOUS])?
    );
    assert_eq!(candidate.source_availability, SourceAvailability::Pending);
    assert_eq!(candidate.platforms, std::slice::from_ref(&record));
    let staged = install(&directory, &fixture.path("root"))?;
    assert_eq!(staged, record);

    let packages: Vec<_> = candidate
        .npm
        .iter()
        .map(|package| {
            let path = directory.join(&package.file);
            assert_eq!(sha256(&path).ok().as_ref(), Some(&package.sha256));
            path.display().to_string()
        })
        .collect();
    let [platform, launcher] = packages.as_slice() else {
        return Err("a platform package and the launcher".into());
    };
    fs::create_dir(fixture.path("home"))?;
    // npm asks for a login before it looks at the package.
    fs::write(
        fixture.path("home/.npmrc"),
        "//127.0.0.1:9/:_authToken=synthetic\n",
    )?;
    for package in &packages {
        let refused = npm(&fixture, &["publish", package])?;
        assert!(!refused.status.success());
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("EPRIVATE"),
            "{refused:?}"
        );
    }
    let installed = npm(&fixture, &["install", "-g", platform, launcher])?;
    assert!(installed.status.success(), "{installed:?}");

    let modules = fixture.path("prefix/lib/node_modules/@agent-ix");
    let (os, cpu) = match &*record.target {
        "x86_64-unknown-linux-gnu" => ("linux", "x64"),
        "aarch64-unknown-linux-gnu" => ("linux", "arm64"),
        _ => ("darwin", "arm64"),
    };
    let package = modules.join(format!("ix-{os}-{cpu}"));
    assert_eq!(sha256(&package.join("bin/ix"))?, record.binary_sha256);
    assert_eq!(sha256(&fixture.path("root/bin/ix"))?, record.binary_sha256);

    let ix = fixture.path("prefix/bin/ix");
    let echoed = Command::new(&ix).args(["echo", "a b", "--c"]).output()?;
    assert_eq!(echoed.status.code(), Some(7));
    assert_eq!(echoed.stdout, b"a b --c\n");
    let terminated = Command::new(&ix).arg("terminate").status()?;
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&terminated),
        Some(15)
    );

    let refused = |command: &mut Command, reason: &str| -> TestResult {
        let output = command.args(["echo", "started"]).output()?;
        let text = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert_eq!(output.stdout, b"");
        for expected in [reason, "npm install -g @agent-ix/ix@0.10.3"] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        Ok(())
    };
    let preload = fixture.path("platform.js");
    fs::write(
        &preload,
        "Object.defineProperty(process, 'platform', { value: 'sunos' });",
    )?;
    refused(
        Command::new("node").arg("--require").arg(&preload).arg(&ix),
        "cannot start on sunos-",
    )?;
    if os == "linux" {
        let manifest = package.join("package.json");
        let text = fs::read_to_string(&manifest)?;
        fs::write(&manifest, text.replace("2.17", "2.999"))?;
        refused(&mut Command::new(&ix), "needs glibc 2.999")?;
    }
    fs::remove_dir_all(&package)?;
    refused(&mut Command::new(&ix), "is not installed")
}

#[test]
#[trace("FR-214-AC-4", "FR-214-AC-8", "FR-214-AC-16", "FR-214-AC-17")]
fn a_catalog_travels_beside_the_binary_and_the_small_download_has_none() -> TestResult {
    let fixture = Fixture::new()?;
    let catalog = fixture.path("catalog");
    fs::create_dir_all(catalog.join("packages"))?;
    let repository = fixture.path("repo");
    let binary = fixture.binary("clean", FORMATS, 1)?;
    let output = fixture.path("standard");
    fs::create_dir(&output)?;
    let refused = || code(archive(&repository, &binary, Some(&catalog), &output));
    // Without an index `ix` would ignore the directory.
    fs::write(catalog.join("packages/flow.tar"), "package")?;
    assert_eq!(refused(), Some(Code::Inputs));
    fs::write(catalog.join("ix-index.json"), "{}")?;
    std::os::unix::fs::symlink("ix-index.json", catalog.join("alias"))?;
    assert_eq!(refused(), Some(Code::Inputs));
    fs::remove_file(catalog.join("alias"))?;
    assert_eq!(files(&output)?, 0);
    let module = catalog.join("spec-modules/spec-artifacts-iso");
    fs::create_dir_all(&module)?;
    fs::write(module.join(".complete"), "")?;
    fs::write(module.join("manifest.yaml"), "name: iso")?;

    let record = archive(&repository, &binary, Some(&catalog), &output)?;
    let carried = [
        "ix-index.json",
        "packages/flow.tar",
        "spec-modules/spec-artifacts-iso/.complete",
        "spec-modules/spec-artifacts-iso/manifest.yaml",
    ];
    assert!(record.catalog.iter().map(|file| &*file.file).eq(carried));
    let target = &record.target;
    let standard_name = format!("ix-standard-1.0.0-{target}.tar.gz");
    assert_eq!(record.archive.file, standard_name);
    assert!(output.join(&standard_name).is_file());
    install(&output, &fixture.path("root"))?;
    assemble(&repository, &output, PREVIOUS)?;
    let installed = fixture.path("root/bin/ix").canonicalize()?;
    for name in carried {
        let beside = installed.with_file_name("ix-catalog").join(name);
        assert_eq!(fs::read(beside)?, fs::read(catalog.join(name))?);
    }
    let platform = fs::read_dir(&output)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            let name = path.to_string_lossy();
            name.ends_with(".tgz") && (name.contains("-linux-") || name.contains("-darwin-"))
        })
        .ok_or("a platform package")?;
    let listed = Command::new("tar").arg("-tzf").arg(platform).output()?;
    let listed = String::from_utf8(listed.stdout)?;
    for name in carried {
        assert!(listed.contains(&format!("package/bin/ix-catalog/{name}")));
    }

    let (small, small_record) = fixture.archived("small", FORMATS, 1)?;
    assert_eq!(small_record.catalog.len(), 0);
    let small_name = format!("ix-1.0.0-{target}.tar.gz");
    assert_eq!(small_record.archive.file, small_name);
    assert!(small.join(&small_name).is_file());
    let standard_root = fixture.path("root");
    let standard_link = fs::read_link(standard_root.join("bin/ix"))?;
    let Err(mismatch) = install(&small, &standard_root) else {
        return Err("small variant conflicts".into());
    };
    assert_eq!(mismatch.code(), Code::Mismatch);
    assert_eq!(fs::read_link(standard_root.join("bin/ix"))?, standard_link);
    assert_eq!(
        serde_json::from_slice::<Record>(&fs::read(
            standard_root
                .join("revisions")
                .join(&record.revision)
                .join("record.json")
        )?)?,
        record
    );
    assert!(
        fixture
            .path("root/revisions")
            .join(&record.revision)
            .join("ix-catalog/ix-index.json")
            .is_file()
    );

    let small_root = fixture.path("small-root");
    install(&small, &small_root)?;
    let installed = small_root.join("bin/ix").canonicalize()?;
    assert!(!installed.with_file_name("ix-catalog").exists());
    let small_link = fs::read_link(small_root.join("bin/ix"))?;
    let Err(mismatch) = install(&output, &small_root) else {
        return Err("standard variant conflicts".into());
    };
    assert_eq!(mismatch.code(), Code::Mismatch);
    assert_eq!(fs::read_link(small_root.join("bin/ix"))?, small_link);
    assert_eq!(
        serde_json::from_slice::<Record>(&fs::read(
            small_root
                .join("revisions")
                .join(&small_record.revision)
                .join("record.json")
        )?)?,
        small_record
    );
    assert!(!installed.with_file_name("ix-catalog").exists());
    Ok(())
}

#[test]
#[trace("FR-214-AC-8")]
fn an_oversized_catalog_artifact_is_refused_before_output() -> TestResult {
    let fixture = Fixture::new()?;
    let binary = fixture.binary("clean", FORMATS, 1)?;
    let catalog = fixture.path("oversized-catalog");
    fs::create_dir_all(&catalog)?;
    fs::write(catalog.join("ix-index.json"), "{}")?;
    let oversized = catalog.join("large-package.tar");
    fs::File::create(&oversized)?.set_len(512 * 1024 * 1024 + 1)?;
    let output = fixture.path("oversized-output");
    fs::create_dir(&output)?;

    let Err(refused) = archive(&fixture.path("repo"), &binary, Some(&catalog), &output) else {
        return Err("catalog artifact exceeds the unpacked member limit".into());
    };
    assert_eq!(refused.code(), Code::Inputs);
    assert_eq!(files(&output)?, 0);
    Ok(())
}

#[test]
#[trace("FR-214-AC-13", "FR-057-AC-4")]
fn only_an_approved_release_of_this_checkout_may_be_published() -> TestResult {
    const DECISION: &str = "https://tracker.example.test/decision";
    let fixture = Fixture::new()?;
    let repository = fixture.path("repo");
    let (directory, record) = fixture.archived("candidate", FORMATS, 1)?;
    for link in ["", "yes", "http://example.test/", "https://", "https://a b"] {
        assert_eq!(
            code(link.parse::<Decision>()),
            Some(Code::Approval),
            "{link}"
        );
    }
    let approve = || assemble_approved(&repository, &directory, PREVIOUS, DECISION.parse()?);
    let refused = |reason: &str| -> TestResult {
        assert_eq!(code(approve()), Some(Code::Approval), "{reason}");
        assert_eq!(files(&directory)?, 2, "{reason}");
        Ok(())
    };

    let entry = |version: &str| directory.join(format!("ix-{version}-{}.json", record.target));
    let recorded = fs::read(entry(&record.version))?;
    fs::remove_file(entry(&record.version))?;
    for version in ["0.1.1", "0.10.3", "1.0.0-rc.1"] {
        let mut other = record.clone();
        version.clone_into(&mut other.version);
        fs::write(entry(version), serde_json::to_vec(&other)?)?;
        refused(version)?;
        fs::remove_file(entry(version))?;
    }
    fs::write(entry(&record.version), recorded)?;

    fs::write(repository.join("LICENSE"), "changed")?;
    refused("a changed file")?;
    fixture.commit("later")?;
    refused("another commit")?;
    fixture.git(&["checkout", "-q", &record.revision])?;

    let candidate = approve()?;
    assert_eq!(
        serde_json::to_value(&candidate.source_availability)?,
        json!({"approved": DECISION})
    );
    fs::create_dir(fixture.path("home"))?;
    for package in &candidate.npm {
        let package = directory.join(&package.file).display().to_string();
        // npm refuses a private package even in a dry run.
        let output = npm(
            &fixture,
            &["publish", "--dry-run", "--tag", "next", &package],
        )?;
        assert!(output.status.success(), "{output:?}");
    }
    Ok(())
}

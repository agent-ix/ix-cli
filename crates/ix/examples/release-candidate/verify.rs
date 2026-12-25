// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Install a staged candidate into disposable prefixes and check it (FR-191).

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use ix_trace_rs::implements;
use nix::pty::{Winsize, openpty};
use serde::Serialize;
use serde_json::Value;

use crate::candidate::{Record, Refusal, Version, file_digest, output, succeed, write_json};
use crate::restore::{self, restore};

const REPORT: &str = "verification.json";
/// Source directories of the optional modules, by crate, with their packaged executables.
const MODULES: [(&str, &str, &[&str]); 2] = [
    (
        "ix-auth",
        "agent-ix/auth",
        &["ix-auth-login", "ix-auth-logout", "ix-auth-whoami"],
    ),
    ("ix-flow-adapter", "agent-ix/flow", &["ix-flow-adapter"]),
];
/// A setting that no release knows, so it stands for a newer format.
const NEWER_FIELD: &str = "fieldFromANewerRelease";
/// Longest wait for a confirmation prompt.
const PROMPT_LIMIT: Duration = Duration::from_secs(30);

pub(crate) struct Request {
    pub(crate) candidate: PathBuf,
    pub(crate) previous: PathBuf,
    pub(crate) modules: PathBuf,
    pub(crate) source: PathBuf,
    pub(crate) legacy: Option<PathBuf>,
}

#[derive(Serialize)]
struct Report {
    revision: String,
    version: String,
    binary_sha256: String,
    previous_revision: String,
    base_inventory: BTreeSet<String>,
    activated_inventory: BTreeSet<String>,
    rollback: &'static str,
    legacy_sha256: Option<String>,
}

fn check(passed: bool, failure: impl FnOnce() -> String) -> Result<(), Refusal> {
    if passed {
        Ok(())
    } else {
        Err(Refusal::CheckFailed(failure()))
    }
}

/// The disposable roots that every installed binary runs in.
struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Result<Self, Refusal> {
        let root = tempfile::tempdir().map_err(Refusal::io(&std::env::temp_dir()))?;
        let sandbox = Self { root };
        for name in ["home", "work", "bin", "state", "tmp"] {
            sandbox.directory(name)?;
        }
        Ok(sandbox)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn directory(&self, name: &str) -> Result<PathBuf, Refusal> {
        let path = self.path(name);
        fs::create_dir_all(&path).map_err(Refusal::io(&path))?;
        fs::set_permissions(&path, Permissions::from_mode(0o700)).map_err(Refusal::io(&path))?;
        Ok(path)
    }

    /// Keep the operator's settings, credentials and programs out of a child.
    fn isolate(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("NO_COLOR", "1")
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("IX_AGE_STORE", "isolated")
            .current_dir(self.path("work"));
    }

    fn command<S: AsRef<OsStr>>(&self, binary: &Path, args: &[S]) -> Command {
        let mut command = Command::new(binary);
        self.isolate(&mut command);
        command
            .arg("--config-root")
            .arg(self.path("state"))
            .args(args);
        command
    }

    fn run(&self, binary: &Path, args: &[&str]) -> Result<Output, Refusal> {
        succeed(self.command(binary, args))
    }

    /// Root commands and topics that the binary's help lists.
    fn inventory(&self, binary: &Path) -> Result<BTreeSet<String>, Refusal> {
        let help = self.run(binary, &["--help"])?;
        let mut listed = false;
        let mut names = BTreeSet::new();
        for line in String::from_utf8_lossy(&help.stdout).lines() {
            if !line.starts_with(' ') {
                listed = matches!(line.trim(), "TOPICS" | "COMMANDS");
            } else if listed
                && let Some(entry) = line.strip_prefix("  ")
                && !entry.starts_with(' ')
                && let Some(name) = entry.split_whitespace().next()
            {
                names.insert(name.to_owned());
            }
        }
        check(names.contains("version"), || {
            "the help lists no commands".to_owned()
        })?;
        Ok(names)
    }
}

#[implements("FR-191-AC-4")]
pub(crate) fn verify(request: &Request) -> Result<(), Refusal> {
    let report = request.candidate.join(REPORT);
    if report.exists() {
        fs::remove_file(&report).map_err(Refusal::io(&report))?;
    }
    let record = Record::read(&request.candidate)?;
    for (file, sha256) in [
        (&record.native.file, &record.native.sha256),
        (&record.npm.file, &record.npm.sha256),
    ] {
        if file_digest(&request.candidate.join(file))? != *sha256 {
            return Err(Refusal::DigestMismatch(file.clone()));
        }
    }
    let legacy = request.legacy.as_deref().map(file_digest).transpose()?;

    let sandbox = Sandbox::new()?;
    let native = install_native(&sandbox, request, &record)?;
    let npm = install_npm(&sandbox, request, &record)?;
    let roots = optional_roots(&request.source)?;
    let base = check_clean_install(&sandbox, &record, &[&native, &npm], &roots)?;

    activate(&sandbox, request, &native)?;
    let activated = sandbox.inventory(&native)?;
    let expected: BTreeSet<String> = base.iter().chain(roots.keys()).cloned().collect();
    check(
        activated == expected && sandbox.inventory(&npm)? == expected,
        || format!("the activated inventory is {activated:?}, not {expected:?}"),
    )?;

    check_rollback(&sandbox, request, &record, &native)?;

    if let Some(path) = request.legacy.as_deref() {
        check(Some(file_digest(path)?) == legacy, || {
            "the legacy executable changed".to_owned()
        })?;
    }
    write_json(
        &report,
        &Report {
            revision: record.source.revision,
            version: record.version,
            binary_sha256: record.binary_sha256,
            previous_revision: record.previous.revision,
            base_inventory: base,
            activated_inventory: activated,
            rollback: "supported previous binary restored; unreadable state refused",
            legacy_sha256: legacy,
        },
    )
}

fn install_native(
    sandbox: &Sandbox,
    request: &Request,
    record: &Record,
) -> Result<PathBuf, Refusal> {
    let prefix = sandbox.directory("native")?;
    let path = request.candidate.join(&record.native.file);
    let file = File::open(&path).map_err(Refusal::io(&path))?;
    tar::Archive::new(GzDecoder::new(file))
        .unpack(&prefix)
        .map_err(Refusal::io(&path))?;
    let stem = record.native.file.trim_end_matches(".tar.gz");
    Ok(prefix.join(stem).join("ix"))
}

fn install_npm(sandbox: &Sandbox, request: &Request, record: &Record) -> Result<PathBuf, Refusal> {
    let prefix = sandbox.directory("npm")?;
    let home = sandbox.directory("npm-home")?;
    let package = request.candidate.join(&record.npm.file);
    let package = package.canonicalize().map_err(Refusal::io(&package))?;
    let mut command = Command::new("npm");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("npm_config_userconfig", home.join("user-npmrc"))
        .env("npm_config_globalconfig", home.join("global-npmrc"))
        .env("npm_config_cache", home.join("cache"))
        .args(["install", "--offline", "--ignore-scripts", "--no-audit"])
        .args(["--no-fund", "--prefix"])
        .arg(&prefix)
        .arg(package)
        .current_dir(&prefix);
    succeed(command)?;
    let link = prefix.join("node_modules/.bin/ix");
    link.canonicalize().map_err(Refusal::io(&link))
}

/// Roots that each optional module manifest declares, with the module that owns them.
fn optional_roots(
    source: &Path,
) -> Result<std::collections::BTreeMap<String, &'static str>, Refusal> {
    let mut roots = std::collections::BTreeMap::new();
    for (directory, module, _) in MODULES {
        let path = source
            .join("crates")
            .join(directory)
            .join("module/ix-module.toml");
        let text = fs::read_to_string(&path).map_err(Refusal::io(&path))?;
        let manifest: toml::Table =
            toml::from_str(&text).map_err(Refusal::data("ix-module.toml"))?;
        for command in manifest
            .get("commands")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(root) = command.get("root").and_then(toml::Value::as_str) {
                roots.insert(root.to_owned(), module);
            }
        }
    }
    Ok(roots)
}

#[implements("FR-191-AC-1", "FR-057-AC-2")]
fn check_clean_install(
    sandbox: &Sandbox,
    record: &Record,
    binaries: &[&Path],
    roots: &std::collections::BTreeMap<String, &'static str>,
) -> Result<BTreeSet<String>, Refusal> {
    let expected = Version {
        version: record.version.clone(),
        revision: record.source.revision.clone(),
        source_state: "clean".to_owned(),
    };
    let mut base: Option<BTreeSet<String>> = None;
    for &binary in binaries {
        check(file_digest(binary)? == record.binary_sha256, || {
            format!("{} has another binary", binary.display())
        })?;
        check(Version::of(binary)? == expected, || {
            format!("{} reports another version", binary.display())
        })?;
        let inventory = sandbox.inventory(binary)?;
        for (root, module) in roots {
            let refused = output(sandbox.command(binary, &[root]))?;
            let message = String::from_utf8_lossy(&refused.stderr);
            check(
                !inventory.contains(root)
                    && !refused.status.success()
                    && message.contains(&format!("ix install {module}")),
                || format!("`ix {root}` is not an absent optional route: {message}"),
            )?;
        }
        check(base.as_ref().is_none_or(|base| *base == inventory), || {
            "the installed inventories differ".to_owned()
        })?;
        base = Some(inventory);
    }
    base.ok_or_else(|| Refusal::CheckFailed("nothing was installed".to_owned()))
}

/// Package both optional modules from the given executables and install them.
#[implements("FR-191-AC-2")]
fn activate(sandbox: &Sandbox, request: &Request, ix: &Path) -> Result<(), Refusal> {
    let catalog = sandbox.directory("catalog")?;
    // The flow module's package check looks for the program that it adapts.
    let flow = sandbox.path("bin").join("ix-flow");
    std::os::unix::fs::symlink("/usr/bin/true", &flow).map_err(Refusal::io(&flow))?;
    for (directory, _, executables) in MODULES {
        let module = sandbox.directory(directory)?;
        let bin = sandbox.directory(&format!("{directory}/bin"))?;
        let source = request.source.join("crates").join(directory).join("module");
        for file in ["ix-module.toml", "ix-module-test.toml"] {
            fs::copy(source.join(file), module.join(file))
                .map_err(Refusal::io(&source.join(file)))?;
        }
        for name in executables {
            let built = request.modules.join(format!("packaged-{name}"));
            check(built.is_file(), || {
                format!("{} is not built", built.display())
            })?;
            let mut strip = Command::new("strip");
            strip.arg("-o").arg(bin.join(name)).arg(built);
            succeed(strip)?;
        }
        let mut package = sandbox.command(ix, &["module", "package"]);
        package.arg(&module).arg("--output-dir").arg(&catalog);
        succeed(package)?;
    }
    fs::remove_file(&flow).map_err(Refusal::io(&flow))?;
    let mut add = sandbox.command(ix, &["marketplace", "add", "candidate"]);
    add.args(["--kind", "local", "--publisher", "agent-ix", "--location"])
        .arg(catalog.join("ix-index.json"));
    succeed(add)?;
    for (_, module, _) in MODULES {
        approve(sandbox.command(ix, &["install", module]))?;
    }
    Ok(())
}

/// What a binary reads from the state that the candidate committed.
fn views(sandbox: &Sandbox, binary: &Path) -> Result<Vec<(i32, Vec<u8>)>, Refusal> {
    [
        &["config", "get", "theme"][..],
        &["modules", "--json"],
        &["modules", "authority", "--json"],
        &["flow"],
    ]
    .iter()
    .map(|args| {
        let result = output(sandbox.command(binary, args))?;
        // A refusal is read from stderr, a value from stdout.
        let text = if result.status.success() {
            result.stdout
        } else {
            result.stderr
        };
        Ok((result.status.code().unwrap_or(-1), text))
    })
    .collect()
}

#[implements("FR-191-AC-3", "FR-057-AC-2")]
fn check_rollback(
    sandbox: &Sandbox,
    request: &Request,
    record: &Record,
    candidate: &Path,
) -> Result<(), Refusal> {
    sandbox.run(candidate, &["config", "set", "theme", "dark"])?;
    let listed = sandbox.run(candidate, &["modules", "--json"])?;
    let listed: Vec<Value> =
        serde_json::from_slice(&listed.stdout).map_err(Refusal::data("module listing"))?;
    let flow = listed
        .iter()
        .find(|row| row.pointer("/artifact/module").and_then(Value::as_str) == Some(MODULES[1].1))
        .and_then(|row| row.pointer("/artifact/digest")?.as_str())
        .ok_or_else(|| Refusal::CheckFailed("the flow receipt has no digest".to_owned()))?;
    approve(sandbox.command(candidate, &["modules", "revoke", "--artifact", flow]))?;
    let committed = views(sandbox, candidate)?;
    check(
        committed
            .iter()
            .map(|view| view.0 == 0)
            .eq([true, true, true, false]),
        || "the candidate does not show the edit and the revocation".to_owned(),
    )?;

    let installed = sandbox.directory("rollback")?.join("ix");
    fs::copy(candidate, &installed).map_err(Refusal::io(&installed))?;
    let isolate = |command: &mut Command| sandbox.isolate(command);
    restore(
        record,
        &restore::Request {
            install: &installed,
            previous: &request.previous,
            config_root: &sandbox.path("state"),
        },
        &isolate,
    )?;
    check(views(sandbox, &installed)? == committed, || {
        "the previous binary reads other state than the candidate committed".to_owned()
    })?;

    let unreadable = sandbox.directory("unreadable")?;
    let config = unreadable.join("config.yaml");
    let bytes = format!("{NEWER_FIELD}: 1\n");
    fs::write(&config, &bytes).map_err(Refusal::io(&config))?;
    // The host refuses a file that others can read before it parses it.
    fs::set_permissions(&config, Permissions::from_mode(0o600)).map_err(Refusal::io(&config))?;
    fs::copy(candidate, &installed).map_err(Refusal::io(&installed))?;
    let refused = restore(
        record,
        &restore::Request {
            install: &installed,
            previous: &request.previous,
            config_root: &unreadable,
        },
        &isolate,
    );
    check(
        matches!(&refused, Err(Refusal::Incompatible { detail, .. }) if detail.contains(NEWER_FIELD))
            && file_digest(&installed)? == record.binary_sha256
            && fs::read(&config).map_err(Refusal::io(&config))? == bytes.as_bytes(),
        || "an unreadable state did not refuse the rollback".to_owned(),
    )
}

/// Run an interactive command on a pseudoterminal and confirm its one question.
fn approve(mut command: Command) -> Result<(), Refusal> {
    let terminal_error = |error: nix::Error| Refusal::CheckFailed(format!("terminal: {error}"));
    let size = Winsize {
        ws_row: 50,
        ws_col: 1_000,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pair = openpty(Some(&size), None).map_err(terminal_error)?;
    let terminal = File::from(pair.slave);
    let mut master = File::from(pair.master);
    let io = |source| Refusal::Io {
        context: "terminal".to_owned(),
        source,
    };
    let mut child = command
        .env("TERM", "xterm-256color")
        .stdin(terminal.try_clone().map_err(io)?)
        .stdout(Stdio::null())
        .stderr(terminal.try_clone().map_err(io)?)
        .spawn()
        .map_err(io)?;
    drop(command);
    drop(terminal);
    let mut screen = master.try_clone().map_err(io)?;
    let (sender, shown) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(count @ 1..) = screen.read(&mut buffer) {
            if sender
                .send(buffer.get(..count).unwrap_or_default().to_vec())
                .is_err()
            {
                break;
            }
        }
    });
    let mut transcript = Vec::new();
    let mut answered = false;
    loop {
        match shown.recv_timeout(PROMPT_LIMIT) {
            Ok(bytes) => transcript.extend(bytes),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                break;
            }
        }
        if !answered && transcript.contains(&b'?') {
            master.write_all(b"y").map_err(io)?;
            answered = true;
        }
    }
    let status = child.wait().map_err(io)?;
    let _ = reader.join();
    check(status.success(), || {
        String::from_utf8_lossy(&transcript).into_owned()
    })
}

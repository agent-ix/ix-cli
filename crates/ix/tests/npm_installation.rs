// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Updates of a global npm installation in a disposable prefix (FR-205).
//!
//! Most tests use a script as npm. One runs the real npm against a registry on the
//! loopback interface. The ignored one also needs npmjs and packages that
//! `ix-dist assemble` made. No test changes a real installation.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed fixture IO fails the test"
)]
#![allow(
    clippy::indexing_slicing,
    reason = "a missing member of a JSON report reads as null"
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_ix");
const INSTALLED: &str = env!("CARGO_PKG_VERSION");
const NEXT: &str = "9.0.0";
const PACKAGE: &str = "@agent-ix/ix";
const TYPESCRIPT: &str = "0.10.3";
const REGISTRY: &str = "--@agent-ix:registry=https://registry.npmjs.org/";
const VIEW: &str =
    "view @agent-ix/ix@latest version --@agent-ix:registry=https://registry.npmjs.org/";
const LAUNCHER: &str = include_str!("../../ix-dist/npm/ix.js");

fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let cpu = match std::env::consts::ARCH {
        "x86_64" => "x64",
        _ => "arm64",
    };
    format!("{PACKAGE}-{os}-{cpu}")
}

/// A script that answers as the ix of `version`.
fn replacement(version: &str) -> String {
    let report = json!({
        "version": version,
        "revision": "a".repeat(40),
        "source_state": "clean",
    });
    format!("echo '{report}'")
}

fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    ix_programs::find_program(name, &path).expect("Node.js and npm on PATH")
}

/// The path to which npm moves `path` aside, computed with the statements of npm.
fn retired(path: &Path) -> PathBuf {
    const RETIRE: &str = "const { createHash } = require('node:crypto');\
        const { dirname, basename, resolve } = require('node:path');\
        const from = process.argv[1];\
        const hash = createHash('sha1').update(from).digest('base64')\
          .replace(/[^a-zA-Z0-9]+/g, '').slice(0, 8);\
        process.stdout.write(resolve(dirname(from), `.${basename(from)}-${hash}`));";
    let output = Command::new(program("node"))
        .args(["-e", RETIRE])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().into()
}

/// Write an executable from another process, so that no test holds a write handle of it.
fn install(source: &Path, target: &Path) {
    let status = Command::new("/usr/bin/install")
        .args(["-m", "755"])
        .args([source, target])
        .status()
        .unwrap();
    assert!(status.success());
}

struct Fixture(TempDir);

impl Fixture {
    /// The running version as npm installs it globally, and a newer one on npmjs.
    fn new() -> Self {
        let fixture = Self::empty();
        fixture.package("prefix/lib/node_modules/@agent-ix/ix", INSTALLED, None);
        fixture.link();
        fixture.stage(NEXT, &replacement(NEXT));
        fixture.npm(NEXT, &fixture.replace());
        fixture
    }

    fn empty() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        for directory in ["prefix/bin", "work", "home", "tmp", "tools"] {
            fs::create_dir_all(fixture.path(directory)).unwrap();
        }
        // The age store and the settings need a private directory.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(fixture.path("config/ix/secrets.d"))
            .unwrap();
        // The launcher needs Node.js.
        symlink(program("node"), fixture.path("prefix/bin/node")).unwrap();
        fixture
    }

    fn path(&self, location: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(location)
    }

    fn installed(&self) -> PathBuf {
        self.path("prefix/lib/node_modules/@agent-ix/ix")
    }

    fn binary(package: &Path) -> PathBuf {
        package.join("node_modules").join(platform()).join("bin/ix")
    }

    /// Write both packages as npm nests them. Without a `body` the binary is the real one.
    fn package(&self, location: &str, version: &str, body: Option<&str>) {
        let package = self.path(location);
        let binary = Self::binary(&package);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(package.join("bin")).unwrap();
        for (name, directory) in [
            (PACKAGE.to_owned(), package.clone()),
            (platform(), binary.ancestors().nth(2).unwrap().to_owned()),
        ] {
            fs::write(
                directory.join("package.json"),
                json!({
                    "name": name,
                    "version": version,
                    "optionalDependencies": {platform(): version},
                })
                .to_string(),
            )
            .unwrap();
        }
        self.executable(&package.join("bin/ix.js"), LAUNCHER);
        match body {
            Some(body) => self.executable(&binary, &format!("#!/bin/sh\n{body}\n")),
            None => install(Path::new(BIN), &binary),
        }
    }

    fn executable(&self, target: &Path, contents: &str) {
        let source = self.path("tmp/script");
        fs::write(&source, contents).unwrap();
        install(&source, target);
    }

    fn link(&self) {
        let link = self.path("prefix/bin/ix");
        let _ = fs::remove_file(&link);
        symlink("../lib/node_modules/@agent-ix/ix/bin/ix.js", link).unwrap();
    }

    /// Prepare the package that the npm script installs.
    fn stage(&self, version: &str, body: &str) {
        let _ = fs::remove_dir_all(self.path("staged"));
        self.package("staged", version, Some(body));
    }

    /// npm removes the old package directory before the new one is in place.
    fn replace(&self) -> String {
        format!(
            "/bin/rm -rf '{installed}'\n/bin/cp -R '{staged}' '{installed}'",
            installed = self.installed().display(),
            staged = self.path("staged").display(),
        )
    }

    fn npm(&self, latest: &str, body: &str) {
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{calls}'\ncase \"$1\" in\n--version) echo 10.9.0 ;;\n\
             view) [ -n '{latest}' ] || exit 1; echo '{latest}' ;;\ninstall)\n{body}\n;;\nesac\n",
            calls = self.path("calls").display(),
        );
        self.executable(&self.path("prefix/bin/npm"), &script);
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.path("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn installs(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.starts_with("install"))
            .count()
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("PATH", self.path("tools"))
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .current_dir(self.path("work"));
        command
    }

    fn ix(&self, args: &[&str]) -> Output {
        self.ix_at(&self.installed(), args)
    }

    fn ix_at(&self, package: &Path, args: &[&str]) -> Output {
        self.command(&Self::binary(package))
            .arg("--diagnostics-format=json")
            .args(args)
            .output()
            .unwrap()
    }

    /// Every path of the installation, with file contents and link targets.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![self.path("prefix")];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                let contents = match fs::symlink_metadata(&path).unwrap() {
                    metadata if metadata.is_dir() => {
                        pending.push(path.clone());
                        Vec::new()
                    }
                    metadata if metadata.is_symlink() => fs::read_link(&path)
                        .unwrap()
                        .into_os_string()
                        .into_encoded_bytes(),
                    _ => fs::read(&path).unwrap(),
                };
                files.insert(path, contents);
            }
        }
        files
    }

    fn is_unchanged_since(&self, before: &BTreeMap<PathBuf, Vec<u8>>) -> bool {
        self.snapshot() == *before
    }
}

/// Standard output with wrapped lines joined.
fn words(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[track_caller]
fn succeeded(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    words(output)
}

#[track_caller]
fn failure(output: &Output, outcome: Outcome, kind: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(outcome.code().into()),
        "{output:?}"
    );
    let text = std::str::from_utf8(&output.stderr).unwrap();
    let record: Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(record.get("kind"), Some(&json!(kind)), "{record}");
    record
}

#[trace("FR-205-AC-3")]
#[test]
fn an_update_installs_the_exact_newer_version_into_the_same_prefix() {
    let fixture = Fixture::new();
    let prefix = fixture.path("prefix").display().to_string();
    let before = fixture.snapshot();
    let report = succeeded(&fixture.ix(&["update", "--check"]));
    for expected in [INSTALLED, NEXT, "npm, in", "An update is available."] {
        assert!(report.contains(expected), "{expected}: {report}");
    }
    assert_eq!(fixture.calls(), [VIEW]);
    assert!(fixture.is_unchanged_since(&before));

    // A project cannot choose the npm.
    fixture.executable(&fixture.path("work/npm"), "#!/bin/sh\nexit 1\n");
    let output = fixture
        .command(&Fixture::binary(&fixture.installed()))
        .arg("update")
        .env("PATH", ".")
        .output()
        .unwrap();
    let report = succeeded(&output);
    let back = format!("npm install -g --prefix {prefix} {REGISTRY} {PACKAGE}@{INSTALLED}");
    for expected in ["Recovery copy:", "IX is updated.", NEXT, &back] {
        assert!(report.contains(expected), "{expected}: {report}");
    }
    let call = format!(
        "install --global --prefix {prefix} --include=optional --no-audit --no-fund {REGISTRY} {PACKAGE}@{NEXT}"
    );
    assert_eq!(fixture.calls(), [VIEW, VIEW, &call]);
    assert!(words(&fixture.ix(&["version", "--json"])).contains(NEXT));
    let modules = fixture.path("prefix/lib/node_modules");
    assert_eq!(fs::read_dir(modules).unwrap().count(), 1, "only the scope");
}

#[trace("FR-205-AC-3")]
#[test]
fn an_older_tag_and_offline_work_install_nothing() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    for latest in ["0.0.9", INSTALLED] {
        fixture.npm(latest, &fixture.replace());
        let before = fixture.snapshot();
        for args in [&["update"][..], &["update", "--check"]] {
            assert!(succeeded(&fixture.ix(args)).contains("IX is up to date."));
        }
        assert!(fixture.is_unchanged_since(&before));
    }
    assert_eq!(fixture.installs(), 0);

    let calls = fixture.calls().len();
    let output = fixture.ix(&["update", "--offline"]);
    failure(&output, Outcome::Refused, "update_offline");
    assert!(succeeded(&fixture.ix(&["update", "--check", "--offline"])).contains("Offline."));
    assert_eq!(fixture.calls().len(), calls);
    assert_eq!(before.len(), fixture.snapshot().len());
}

#[trace("FR-205-AC-3", "FR-139-AC-1")]
#[test]
fn a_copy_that_npm_did_not_install_globally_starts_no_package_manager() {
    let fixture = Fixture::new();
    let manual = |package: &Path, reason: &str| {
        for args in [&["update"][..], &["update", "--check"]] {
            let report = succeeded(&fixture.ix_at(package, args));
            for expected in [reason, "npm install -g @agent-ix/ix@latest"] {
                assert!(report.contains(expected), "{expected}: {report}");
            }
            assert!(!report.contains("cargo install"), "{report}");
        }
    };
    let local = "work/node_modules/@agent-ix/ix";
    fixture.package(local, INSTALLED, None);
    manual(&fixture.path(local), "not in a global installation");

    let installed = fixture.installed();
    let platform = Fixture::binary(&installed);
    for manifest in [
        installed.join("package.json"),
        platform.ancestors().nth(2).unwrap().join("package.json"),
    ] {
        let former = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, former.replace(INSTALLED, NEXT)).unwrap();
        manual(&installed, "does not carry the version of this binary");
        fs::write(&manifest, former).unwrap();
    }
    fs::remove_file(fixture.path("prefix/bin/ix")).unwrap();
    manual(&installed, "does not start this npm installation");
    assert_eq!(fixture.calls(), [""; 0]);
}

#[trace("FR-205-AC-8")]
#[test]
fn a_failed_update_keeps_the_former_version_complete() {
    let fixture = Fixture::new();
    fixture.npm("", "");
    let before = fixture.snapshot();
    failure(
        &fixture.ix(&["update", "--check"]),
        Outcome::Partial,
        "update_check_failed",
    );
    let output = fixture.ix(&["update"]);
    failure(&output, Outcome::Internal, "update_failed");
    assert_eq!(fixture.installs(), 0);
    assert!(fixture.is_unchanged_since(&before));

    let replace = fixture.replace();
    let remove = format!("/bin/rm -rf '{}'", fixture.installed().display());
    let unlink = format!("/bin/rm '{}'", fixture.path("prefix/bin/ix").display());
    let without_platform = format!(
        "{replace}\n/bin/rm -rf '{}/node_modules'",
        fixture.installed().display()
    );
    let broken_launcher = format!(
        "{replace}\necho 'process.exit(2)' > '{}/bin/ix.js'",
        fixture.installed().display()
    );
    let retire = format!(
        "/bin/mv '{}' '{}'\n/bin/mv '{}' '{}'\nexit 1",
        fixture.installed().display(),
        retired(&fixture.installed()).display(),
        fixture.path("prefix/bin/ix").display(),
        retired(&fixture.path("prefix/bin/ix")).display(),
    );
    for (name, body, npm, kind) in [
        (
            "the launcher cannot run",
            replacement(NEXT),
            broken_launcher,
            "update_rolled_back",
        ),
        (
            "npm stops after it moved the package aside",
            replacement(NEXT),
            retire,
            "update_rolled_back",
        ),
        (
            "npm fails",
            replacement(NEXT),
            "exit 1".to_owned(),
            "update_failed",
        ),
        (
            "npm fails after it removed the package",
            replacement(NEXT),
            format!("{remove}\n{unlink}\nexit 1"),
            "update_rolled_back",
        ),
        (
            "the binary cannot run",
            "exit 1".to_owned(),
            replace.clone(),
            "update_rolled_back",
        ),
        (
            "the binary has another version",
            replacement("8.0.0"),
            replace.clone(),
            "update_rolled_back",
        ),
        (
            "the package has no binary",
            replacement(NEXT),
            without_platform,
            "update_rolled_back",
        ),
    ] {
        fixture.stage(NEXT, &body);
        fixture.npm(NEXT, &npm);
        let before = fixture.snapshot();
        let output = fixture.ix(&["update"]);
        let record = failure(&output, Outcome::Internal, kind);
        if kind == "update_rolled_back" {
            let remedy = record.get("remedy").and_then(Value::as_str).unwrap();
            assert!(
                remedy.ends_with(&format!("{PACKAGE}@{INSTALLED}")),
                "{remedy}"
            );
        }
        assert!(fixture.is_unchanged_since(&before), "{name}");
        assert!(succeeded(&fixture.ix(&["update", "--check"])).contains("npm, in"));
    }
    fixture.stage(NEXT, &replacement(NEXT));
    fixture.npm(NEXT, &fixture.replace());
    assert!(succeeded(&fixture.ix(&["update"])).contains("IX is updated."));
}

#[trace("FR-205-AC-8")]
#[test]
fn an_update_keeps_entries_that_only_look_like_those_of_npm() {
    let fixture = Fixture::new();
    let scope = "prefix/lib/node_modules/@agent-ix";
    fs::write(fixture.path("home/notes"), "notes").unwrap();
    let mut kept = Vec::new();
    for directory in [scope, "prefix/lib/node_modules", "prefix/bin"] {
        let entry = |name: &str| fixture.path(directory).join(name);
        fs::write(entry(".ix-20261227"), "notes").unwrap();
        fs::write(entry(".ix-previous"), "notes").unwrap();
        for name in [".ix-original", ".ix-restore-notes", ".ix-local-16ZfOgpT"] {
            fs::create_dir(entry(name)).unwrap();
            fs::write(entry(name).join("notes"), "notes").unwrap();
        }
        symlink(fixture.path("home"), entry(".ix-homelink")).unwrap();
        kept.extend([".ix-20261227", ".ix-previous", ".ix-original/notes"].map(entry));
        kept.extend([".ix-restore-notes/notes", ".ix-homelink/notes"].map(entry));
    }
    // Even the exact name of npm is kept in `bin` if it is not a link to this launcher.
    let link = retired(&fixture.path("prefix/bin/ix"));
    symlink(fixture.path("home/notes"), &link).unwrap();
    kept.push(link);

    let before = fixture.snapshot();
    let remove = format!("/bin/rm -rf '{}'\nexit 1", fixture.installed().display());
    for (npm, kind) in [("exit 1", "update_failed"), (&remove, "update_rolled_back")] {
        fixture.npm(NEXT, npm);
        let npm = fixture.path("prefix/bin/npm");
        let mut expected = before.clone();
        expected.insert(npm.clone(), fs::read(npm).unwrap());
        failure(&fixture.ix(&["update"]), Outcome::Internal, kind);
        assert!(fixture.is_unchanged_since(&expected), "{kind}");
    }
    fixture.npm(NEXT, &fixture.replace());
    assert!(succeeded(&fixture.ix(&["update"])).contains("IX is updated."));
    for path in kept {
        assert_eq!(fs::read(&path).unwrap(), b"notes", "{path:?}");
    }
}

#[trace("FR-205-AC-8", "FR-213-AC-2")]
#[test]
fn an_interrupted_cleanup_never_replaces_the_package_with_a_partial_copy() {
    let fixture = Fixture::new();
    // The removal of the copy had already deleted its platform package.
    let modules = fixture.path("prefix/lib/node_modules");
    let copy = modules.join(".ix-previous-partial");
    fs::create_dir(&copy).unwrap();
    fs::write(copy.join("package.json"), "{}").unwrap();
    let journal = modules.join(".ix-update-journal.json");
    let record = json!({
        "format": 1,
        "phase": "cleaning",
        "executable": Fixture::binary(&fixture.installed()),
        "copy": &copy,
        "former_revision": "1".repeat(40),
    });
    fs::write(&journal, record.to_string()).unwrap();
    fs::remove_file(fixture.path("prefix/bin/ix")).unwrap();
    let mut expected = fixture.snapshot();
    expected.retain(|path, _| !path.starts_with(&copy) && *path != journal);

    let report = succeeded(&fixture.ix(&["update"]));

    assert!(report.contains("The update had already ended"), "{report}");
    assert!(fixture.is_unchanged_since(&expected));
    assert_eq!(fixture.calls(), [""; 0]);
}

#[trace("FR-205-AC-8", "FR-213-AC-1", "FR-213-AC-2")]
#[test]
fn the_next_update_restores_a_package_that_npm_left_incomplete() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    let installed = fixture.installed();
    // The binary is still the former one, but its package already has the next version.
    let ready = fixture.path("ready");
    fixture.npm(
        NEXT,
        &format!(
            "echo '{{\"name\":\"{PACKAGE}\",\"version\":\"{NEXT}\"}}' > '{}/package.json'\n\
             /bin/mkdir '{}'\n: > '{}'\nexec /bin/sleep 60",
            installed.display(),
            retired(&installed).display(),
            ready.display()
        ),
    );
    let mut updater = fixture
        .command(&Fixture::binary(&installed))
        .arg("update")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "npm did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    updater.kill().unwrap();
    updater.wait().unwrap();

    let output = fixture.ix(&["doctor", "update"]);
    assert_eq!(output.status.code(), Some(Outcome::Partial.code().into()));
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    for expected in ["update_interrupted", "installing", ".ix-previous-"] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
    let installs = fixture.installs();
    let record = failure(
        &fixture.ix(&["update"]),
        Outcome::Internal,
        "update_rolled_back",
    );
    assert!(
        record
            .to_string()
            .contains(&format!("{PACKAGE}@{INSTALLED}"))
    );
    assert_eq!(fixture.installs(), installs);
    let mut after = fixture.snapshot();
    let npm = fixture.path("prefix/bin/npm");
    after.insert(npm.clone(), before.get(&npm).unwrap().clone());
    let changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|path| after.get(*path) != before.get(*path))
        .collect();
    assert!(changed.is_empty(), "{changed:?}");
}

#[trace("FR-143-AC-1", "FR-143-AC-3")]
#[test]
fn the_doctor_names_the_npm_owner_and_checks_npm() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.path("prefix/bin/npm")).unwrap();
    let output = fixture.ix(&["doctor", "update"]);
    assert_eq!(output.status.code(), Some(Outcome::Partial.code().into()));
    let report = words(&output);
    for expected in ["npm, in", "inactive for an npm installation"] {
        assert!(report.contains(expected), "{expected}: {report}");
    }
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostics.contains("`npm` is not in an absolute PATH directory."));
    assert!(!diagnostics.contains("`cargo`"), "{diagnostics}");
}

/// One package of a registry.
struct Served {
    manifest: Value,
    tarball: Vec<u8>,
}

/// Serve `packages` on the loopback interface and redirect everything else to npmjs.
///
/// `others` are manifests whose archives are elsewhere. The last package is `latest`.
fn registry(packages: Vec<Served>, others: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let member = |manifest: &Value, name: &str| {
        manifest
            .get(name)
            .and_then(Value::as_str)
            .unwrap()
            .to_owned()
    };
    let mut documents: BTreeMap<String, Value> = BTreeMap::new();
    let mut files = BTreeMap::new();
    let served = packages.into_iter().enumerate().map(|(index, package)| {
        let path = format!("archives/{index}.tgz");
        let mut manifest = package.manifest;
        manifest
            .as_object_mut()
            .unwrap()
            .insert("dist".into(), json!({"tarball": format!("{origin}{path}")}));
        files.insert(format!("/{path}"), package.tarball);
        manifest
    });
    for manifest in others.into_iter().chain(served) {
        let (name, version) = (member(&manifest, "name"), member(&manifest, "version"));
        let document = documents
            .entry(name.clone())
            .or_insert_with(|| json!({"name": name, "dist-tags": {}, "versions": {}}));
        document["dist-tags"]["latest"] = json!(version);
        document["versions"][&version] = manifest;
    }
    for (name, document) in documents {
        files.insert(
            format!("/{}", name.replace('/', "%2f")),
            document.to_string().into_bytes(),
        );
    }
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut lines = BufReader::new(&stream).lines();
            let Some(Ok(request)) = lines.next() else {
                continue;
            };
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let path = request.split(' ').nth(1).unwrap_or_default();
            let answer = files.get(path).map_or_else(
                || {
                    format!(
                        "302 Found\r\nLocation: https://registry.npmjs.org{path}\r\nContent-Length: 0"
                    )
                },
                |body| format!("200 OK\r\nContent-Length: {}", body.len()),
            );
            let _ = write!(stream, "HTTP/1.1 {answer}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(files.get(path).map_or(&[], Vec::as_slice));
        }
    });
    origin
}

/// Pack one package. The archive is not compressed, because the binary is large.
fn pack(manifest: Value, files: &[(&str, &[u8])]) -> Served {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    let mut archive = tar::Builder::new(encoder);
    let text = manifest.to_string();
    for (path, contents) in files.iter().chain([&("package.json", text.as_bytes())]) {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len().try_into().unwrap());
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, format!("package/{path}"), *contents)
            .unwrap();
    }
    let tarball = archive.into_inner().unwrap().finish().unwrap();
    Served { manifest, tarball }
}

fn release(version: &str, binary: &[u8]) -> [Served; 2] {
    let platform = platform();
    let launcher = json!({
        "name": PACKAGE,
        "version": version,
        "bin": {"ix": "bin/ix.js"},
        "optionalDependencies": {&platform: version},
    });
    [
        pack(
            json!({"name": platform, "version": version}),
            &[("bin/ix", binary)],
        ),
        pack(launcher, &[("bin/ix.js", LAUNCHER.as_bytes())]),
    ]
}

impl Fixture {
    /// Let the installed ix start the real npm, with `registry` in the place of npmjs.
    fn real_npm(&self, registry: &str) {
        for name in ["node", "sh", "env", "tar"] {
            let link = self.path("tools").join(name);
            if !link.exists() {
                symlink(program(name), link).unwrap();
            }
        }
        let script = format!(
            "#!/bin/sh\nfor argument; do\n shift\n [ \"$argument\" = '{REGISTRY}' ] && \
             argument='--@agent-ix:registry={registry}'\n set -- \"$@\" \"$argument\"\ndone\n\
             exec '{}' \"$@\"\n",
            program("npm").display()
        );
        self.executable(&self.path("tools/npm"), &script);
    }

    fn launched(&self, program: &str, args: &[&str]) -> Output {
        let mut command = self.command(&self.path(program));
        command
            .args(args)
            .env("npm_config_prefix", self.path("prefix"))
            .env("npm_config_cache", self.path("npm-cache"))
            .env("npm_config_update_notifier", "false")
            .env("IX_SECRETS_BACKEND", "age-file")
            .env(
                "PATH",
                std::env::join_paths([self.path("prefix/bin"), self.path("tools")]).unwrap(),
            )
            .output()
            .unwrap()
    }

    fn version(&self) -> String {
        let report = succeeded(&self.launched("prefix/bin/ix", &["version", "--json"]));
        let report: Value = serde_json::from_str(&report).unwrap();
        report["version"].as_str().unwrap().to_owned()
    }
}

#[trace("FR-205-AC-3", "FR-205-AC-8")]
#[test]
fn the_real_npm_updates_and_a_rejected_version_is_restored() {
    let fixture = Fixture::empty();
    let binary = fs::read(BIN).unwrap();
    for (body, accepted) in [(replacement(NEXT), true), ("exit 1".to_owned(), false)] {
        let next = format!("#!/bin/sh\n{body}\n");
        let origin = registry(
            release(INSTALLED, &binary)
                .into_iter()
                .chain(release(NEXT, next.as_bytes()))
                .collect(),
            Vec::new(),
        );
        fixture.real_npm(&origin);
        let _ = fs::remove_dir_all(fixture.path("npm-cache"));
        let exact = format!("{PACKAGE}@{INSTALLED}");
        succeeded(&fixture.launched("tools/npm", &["install", "-g", REGISTRY, &exact]));
        assert_eq!(fixture.version(), INSTALLED);

        let output = fixture.launched("prefix/bin/ix", &["update"]);
        if accepted {
            assert!(succeeded(&output).contains("IX is updated."), "{output:?}");
            assert_eq!(fixture.version(), NEXT);
        } else {
            assert!(!output.status.success(), "{output:?}");
            assert_eq!(fixture.version(), INSTALLED);
            let report = succeeded(&fixture.launched("prefix/bin/ix", &["update", "--check"]));
            assert!(report.contains("npm, in"), "{report}");
        }
        let modules = fixture.path("prefix/lib/node_modules");
        assert_eq!(fs::read_dir(modules).unwrap().count(), 1, "only the scope");
    }
}

/// npm 11.6 fails if the directory that it moved aside is still there. This proves
/// that the host derives the same name. npm 11.20 removes the directory itself.
#[trace("FR-205-AC-8")]
#[test]
fn the_real_npm_updates_after_a_stopped_npm_left_its_directory() {
    let fixture = Fixture::empty();
    let next = format!("#!/bin/sh\n{}\n", replacement(NEXT));
    let packages = release(INSTALLED, &fs::read(BIN).unwrap())
        .into_iter()
        .chain(release(NEXT, next.as_bytes()))
        .collect();
    fixture.real_npm(&registry(packages, Vec::new()));
    let exact = format!("{PACKAGE}@{INSTALLED}");
    succeeded(&fixture.launched("tools/npm", &["install", "-g", REGISTRY, &exact]));

    let left = retired(&fixture.installed());
    fs::create_dir(&left).unwrap();
    fs::write(left.join("package.json"), "{}").unwrap();
    let mut output = fixture.launched("prefix/bin/ix", &["update"]);
    assert!(!left.exists(), "{output:?}");
    if !output.status.success() {
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostics.contains("ENOTEMPTY"), "{diagnostics}");
        assert_eq!(fixture.version(), INSTALLED);
        output = fixture.launched("prefix/bin/ix", &["update"]);
    }
    assert!(succeeded(&output).contains("IX is updated."), "{output:?}");
    assert_eq!(fixture.version(), NEXT);
}

/// Read the manifest in a package that `ix-dist assemble` made.
fn assembled(path: &Path) -> Served {
    let tarball = fs::read(path).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tarball.as_slice()));
    let mut text = String::new();
    archive
        .entries()
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.path().unwrap() == Path::new("package/package.json"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    Served {
        manifest: serde_json::from_str(&text).unwrap(),
        tarball,
    }
}

/// `IX_NPM_PACKAGES` names the directory of `ix-dist assemble` for this platform.
#[trace("FR-205-AC-1", "FR-205-AC-4", "FR-204-AC-1", "FR-204-AC-6")]
#[ignore = "requires npmjs and IX_NPM_PACKAGES, a directory of ix-dist assemble"]
#[test]
fn the_published_typescript_release_switches_to_the_rust_package_and_back() {
    let packages = PathBuf::from(std::env::var_os("IX_NPM_PACKAGES").unwrap());
    let fixture = Fixture::empty();
    fixture.real_npm("https://registry.npmjs.org/");
    let typescript = format!("{PACKAGE}@{TYPESCRIPT}");
    let manifest = succeeded(&fixture.launched("tools/npm", &["view", &typescript, "--json"]));
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    let mut archives: Vec<_> = fs::read_dir(packages)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "tgz"))
        .collect();
    archives.sort();
    let archives: Vec<_> = archives.iter().map(|path| assembled(path)).collect();
    let rust = &archives.first().unwrap().manifest["version"];
    let rust = rust.as_str().unwrap().to_owned();
    let origin = registry(archives, vec![manifest]);
    fixture.real_npm(&origin);

    let root = fixture.path("config/ix");
    for (name, contents) in [
        (
            "secrets.key",
            &include_bytes!("../../../tests/compatibility/age-fixture/secrets.key")[..],
        ),
        (
            "secrets.d/core.age",
            &include_bytes!("../../../tests/compatibility/age-fixture/core.age")[..],
        ),
    ] {
        fs::write(root.join(name), contents).unwrap();
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let ix = |args: &[&str]| succeeded(&fixture.launched("prefix/bin/ix", args));
    let npm = |package: &str| {
        succeeded(&fixture.launched("tools/npm", &["install", "-g", REGISTRY, package]));
    };
    let which = ["secrets", "which", "core.github-token"];
    let latest = format!("{PACKAGE}@latest");
    for route in ["npm", "ix update"] {
        npm(&typescript);
        assert!(ix(&["--version"]).contains(TYPESCRIPT));
        ix(&["config", "set", "theme", "dark"]);
        assert!(ix(&which).contains("age-file"));
        if route == "npm" {
            npm(&latest);
        } else {
            ix(&["update", "--registry", &origin]);
        }
        assert_eq!(fixture.version(), rust, "{route}");
        assert!(ix(&["config", "get", "theme"]).contains("dark"));
        assert!(ix(&which).contains("age-file"));
        ix(&["config", "takeover", "--yes"]);
        ix(&["config", "set", "theme", "light"]);
        ix(&["config", "takeover", "--undo"]);
    }

    npm(&typescript);
    assert!(ix(&["--version"]).contains(TYPESCRIPT));
    assert!(ix(&["config", "get", "theme"]).contains("light"));
    assert!(ix(&which).contains("age-file"));
    ix(&["secrets", "rm", "core.github-token"]);
    assert!(!ix(&which).contains("age-file"));
}

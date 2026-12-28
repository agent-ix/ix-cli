// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise updates and the environment doctor against an isolated Cargo installation.
//!
//! Every manager and source is a script that logs its calls. No test reads or
//! changes a real installation, and none uses the network.

#![cfg(unix)]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed fixture IO fails the test"
)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ix_cli_kit::Outcome;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_ix");
const INSTALLED: &str = env!("IX_SOURCE_REVISION");
const NEXT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REPOSITORY: &str = "https://github.com/agent-ix/ix-cli";
const CARGO_CALL: &str = "install --git https://github.com/agent-ix/ix-cli --locked --force";
const ELIGIBLE: &[&str] = &["marketplace", "list"];
const TOOLS: [&str; 6] = ["git", "cargo", "docker", "kind", "kubectl", "helm"];

struct Fixture(TempDir);

impl Fixture {
    /// An installed `ix` with its Cargo receipt, a newer head and a working Cargo.
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        for directory in [
            "cargo/bin",
            "tools",
            "npm",
            "calls",
            "staged",
            "work",
            "home",
            "tmp",
        ] {
            fs::create_dir_all(fixture.path(directory)).unwrap();
        }
        install(Path::new(BIN), &fixture.installed());
        fixture.receipt("cargo", "", INSTALLED);
        fixture.head(NEXT);
        fixture.stage(&replacement(NEXT), NEXT);
        fixture.cargo(&fixture.replace());
        fixture.tool("npm", "");
        fixture.script("npm/ix", "npm-ix", "");
        fixture
    }

    fn path(&self, location: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(location)
    }

    fn installed(&self) -> PathBuf {
        self.path("cargo/bin/ix")
    }

    fn receipt(&self, directory: &str, selector: &str, revision: &str) {
        fs::write(
            self.path(directory).join(".crates.toml"),
            format!("[v1]\n\"ix 0.1.0 (git+{REPOSITORY}{selector}#{revision})\" = [\"ix\"]\n"),
        )
        .unwrap();
    }

    /// Write an executable that logs its arguments and then runs `body`.
    fn script(&self, location: &str, log: &str, body: &str) {
        let source = self.path("tmp/script");
        let log = self.path("calls").join(log);
        fs::write(
            &source,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display()),
        )
        .unwrap();
        install(&source, &self.path(location));
    }

    fn tool(&self, name: &str, body: &str) {
        self.script(&format!("tools/{name}"), name, body);
    }

    fn git(&self, version: &str, lookup: &str) {
        fs::write(self.path("tools/git-remote-https"), "").unwrap();
        self.tool(
            "git",
            &format!(
                "case \"$*\" in\n*--version) echo 'git version {version}' ;;\n\
                 *--exec-path) echo '{}' ;;\n*ls-remote*) {lookup} ;;\nesac",
                self.path("tools").display()
            ),
        );
    }

    fn head(&self, revision: &str) {
        self.git("2.43.0", &format!("printf '{revision}\\tHEAD\\n'"));
    }

    /// Prepare what the fake Cargo installs.
    fn stage(&self, body: &str, receipt: &str) {
        let source = self.path("tmp/script");
        fs::write(&source, format!("#!/bin/sh\n{body}\n")).unwrap();
        install(&source, &self.path("staged/ix"));
        self.receipt("staged", "", receipt);
    }

    /// Shell commands that replace the binary and its receipt.
    fn replace(&self) -> String {
        format!(
            "/bin/mv '{staged}/ix' '{root}/bin/ix'\n/bin/mv '{staged}/.crates.toml' '{root}/.crates.toml'",
            staged = self.path("staged").display(),
            root = self.path("cargo").display(),
        )
    }

    fn cargo(&self, body: &str) {
        self.tool(
            "cargo",
            &format!("[ \"$1\" = --version ] && echo 'cargo 9.0.0' && exit\n{body}"),
        );
    }

    fn calls(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.path("calls").join(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn lookups(&self) -> usize {
        self.calls("git")
            .iter()
            .filter(|call| call.contains("ls-remote"))
            .count()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.installed());
        command
            .env_clear()
            .env("IX_OFFICIAL_CATALOG", "off")
            .current_dir(self.path("work"))
            .env(
                "PATH",
                std::env::join_paths([self.path("npm"), self.path("tools")]).unwrap(),
            )
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("CARGO_HOME", self.path("cargo"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"));
        command
    }

    fn ix(&self, args: &[&str]) -> Output {
        self.command()
            .arg("--diagnostics-format=json")
            .args(args)
            .output()
            .unwrap()
    }

    /// Run with stderr on a terminal and return the captured terminal text.
    fn terminal(&self, args: &[&str], env: &[(&str, &str)]) -> (Output, String) {
        use nix::pty::{Winsize, openpty};

        let pty = openpty(
            Some(&Winsize {
                ws_row: 24,
                ws_col: 400,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        let mut command = self.command();
        command
            .args(args)
            .env("TERM", "xterm-256color")
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(File::from(pty.slave)));
        let child = command.spawn().unwrap();
        drop(command);
        let reader = std::thread::spawn(move || {
            let mut terminal = Vec::new();
            match File::from(pty.master).read_to_end(&mut terminal) {
                Ok(_) => {}
                Err(error) => assert_eq!(error.raw_os_error(), Some(nix::errno::Errno::EIO as i32)),
            }
            String::from_utf8(terminal).unwrap()
        });
        let output = child.wait_with_output().unwrap();
        (output, reader.join().unwrap())
    }

    fn write(&self, location: &str, contents: &str) {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

        let path = self.path(location);
        // IX refuses settings in a directory that the umask left writable to others.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().unwrap())
            .unwrap();
        let mut file = File::options()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        std::io::Write::write_all(&mut file, contents.as_bytes()).unwrap();
    }

    fn cache(&self, candidate: &str, checked_at: u64) {
        self.record(&json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "installed": INSTALLED,
            "candidate": candidate,
            "checked_at": checked_at,
        }));
    }

    fn record(&self, record: &Value) {
        self.write("cache/ix/update-check.json", &record.to_string());
    }

    /// Contents of every file that a read-only command must keep.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for directory in ["cargo", "npm", "work", "home", "config", "cache"] {
            collect(&self.path(directory), &mut files);
        }
        files
    }

    /// Files that were added, removed or modified.
    fn changed_since(&self, before: &BTreeMap<PathBuf, Vec<u8>>) -> Vec<PathBuf> {
        let after = self.snapshot();
        before
            .keys()
            .chain(after.keys())
            .filter(|path| before.get(*path) != after.get(*path))
            .cloned()
            .collect()
    }

    fn keeps_installed_binary(&self) -> bool {
        is_previous(&self.installed())
            && fs::metadata(self.installed()).unwrap().permissions().mode() & 0o111 != 0
            && self.private_copies() == 0
    }

    fn private_copies(&self) -> usize {
        fs::read_dir(self.path("cargo/bin"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != "ix")
            .count()
    }

    fn npm_is_untouched(&self) -> bool {
        self.calls("npm").is_empty() && self.calls("npm-ix").is_empty()
    }
}

fn is_previous(binary: &Path) -> bool {
    fs::read(binary).unwrap() == fs::read(BIN).unwrap()
}

fn collect(directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.insert(path.clone(), fs::read(path).unwrap());
        }
    }
}

/// Copy an executable in another process.
///
/// A write handle in this process could leak into a concurrent child and make
/// the new file busy for execution.
fn install(source: &Path, target: &Path) {
    let status = Command::new("/usr/bin/install")
        .args(["-m", "755"])
        .args([source, target])
        .status()
        .unwrap();
    assert!(status.success());
}

fn replacement(revision: &str) -> String {
    format!(
        "echo '{}'",
        json!({"version": "9.0.0", "revision": revision, "source_state": "clean", "later": 1})
    )
}

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

/// Standard output with wrapped lines joined.
fn words(output: &Output) -> String {
    stdout(output)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[track_caller]
fn succeeded(output: &Output) -> &str {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    stdout(output)
}

#[track_caller]
fn diagnostics(output: &Output, outcome: Outcome) -> Vec<Value> {
    assert_eq!(
        output.status.code(),
        Some(outcome.code().into()),
        "{output:?}"
    );
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[track_caller]
fn failure(output: &Output, outcome: Outcome, kind: &str) -> Value {
    let mut records = diagnostics(output, outcome);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = records.remove(0);
    assert_eq!(text(&record, "kind"), kind);
    record
}

fn text<'a>(record: &'a Value, member: &str) -> &'a str {
    record
        .get(member)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[trace("FR-140-AC-1", "FR-139-AC-1", "FR-139-AC-3")]
#[test]
fn pinned_and_unconfirmed_installations_only_report_the_manual_command() {
    let fixture = Fixture::new();
    for (selector, revision, reason) in [
        ("?tag=v1", INSTALLED, "pinned to tag v1"),
        ("", OTHER, "records another commit than this binary"),
    ] {
        fixture.receipt("cargo", selector, revision);
        let before = fixture.snapshot();
        for args in [&["update"][..], &["update", "--check"]] {
            let output = fixture.ix(args);
            succeeded(&output);
            assert!(words(&output).contains(reason), "{output:?}");
            assert!(stdout(&output).contains(&format!(
                "cargo install --git {REPOSITORY} --locked --force ix"
            )));
        }
        assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());
    }
    assert_eq!(fixture.calls("cargo"), [""; 0]);
    assert_eq!(fixture.calls("git"), [""; 0]);
    assert!(fixture.npm_is_untouched());
}

#[trace("FR-140-AC-2")]
#[test]
fn a_check_reports_the_head_without_changing_anything() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    let output = fixture.ix(&["update", "--check"]);
    succeeded(&output);
    let report = words(&output);
    for expected in [
        INSTALLED,
        NEXT,
        "track the git default branch",
        "An update is available.",
    ] {
        assert!(report.contains(expected), "{expected}: {report}");
    }

    fixture.head(INSTALLED);
    assert!(words(&fixture.ix(&["update", "--check"])).contains("IX is up to date."));

    fixture.git("2.43.0", "exit 2");
    let output = fixture.ix(&["update", "--check"]);
    failure(&output, Outcome::Partial, "update_check_failed");
    assert!(words(&output).contains(INSTALLED));

    assert_eq!(fixture.calls("cargo"), [""; 0]);
    assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());
}

#[trace("FR-140-AC-3", "FR-141-AC-3", "FR-047-AC-13", "FR-057-AC-1")]
#[test]
fn an_update_calls_cargo_once_and_reports_the_return_command() {
    for lookup in [format!("printf '{NEXT}\\tHEAD\\n'"), "exit 2".to_owned()] {
        let fixture = Fixture::new();
        fixture.git("2.43.0", &lookup);
        let output = fixture
            .command()
            .args(["--diagnostics-format=json", "update"])
            .env("CI", "true")
            .output()
            .unwrap();
        succeeded(&output);
        let report = words(&output);
        assert!(
            report.contains(INSTALLED) && report.contains(NEXT),
            "{report}"
        );
        assert!(stdout(&output).contains(&format!(
            "cargo install --git {REPOSITORY} --rev {INSTALLED} --locked --force ix"
        )));
        assert_eq!(fixture.calls("cargo"), [CARGO_CALL]);
        assert_eq!(fixture.private_copies(), 0);
        assert!(!fixture.path("staged/ix").exists());
        assert!(fixture.npm_is_untouched());
    }
}

#[trace("FR-140-AC-7", "FR-139-AC-4")]
#[test]
fn a_project_directory_does_not_influence_an_update() {
    for configuration in [
        "[install]\nroot = \"elsewhere\"\n",
        "include = [\"more.toml\"]\n",
        "[install\n",
    ] {
        let fixture = Fixture::new();
        fixture.write("work/.cargo/config.toml", configuration);
        fixture.script("work/cargo", "project-cargo", "exit 1");
        let directory = fixture.path("calls/directory");
        fixture.cargo(&format!(
            "pwd -P > '{}'\n{}",
            directory.display(),
            fixture.replace()
        ));
        let output = fixture
            .command()
            .args(["--diagnostics-format=json", "update"])
            .env(
                "PATH",
                std::env::join_paths([PathBuf::from("."), fixture.path("tools")]).unwrap(),
            )
            .output()
            .unwrap();
        assert!(succeeded(&output).contains("IX is updated."));
        assert_eq!(fixture.calls("cargo"), [CARGO_CALL], "{configuration}");
        assert_eq!(fixture.calls("project-cargo"), [""; 0]);
        assert_eq!(
            fs::read_to_string(directory).unwrap().trim_end(),
            fixture.path("cargo/bin").to_str().unwrap()
        );
    }
}

#[trace("FR-140-AC-3")]
#[test]
fn an_update_at_the_head_starts_no_manager() {
    let fixture = Fixture::new();
    fixture.head(INSTALLED);
    let output = fixture.ix(&["update"]);
    assert!(succeeded(&output).contains("IX is up to date."));
    assert_eq!(fixture.calls("cargo"), [""; 0]);
}

#[trace("FR-140-AC-4")]
#[test]
fn offline_modes_use_only_the_cached_check() {
    let fixture = Fixture::new();
    let output = fixture.ix(&["update", "--check", "--offline"]);
    succeeded(&output);
    assert!(words(&output).contains("no cached check for this commit"));

    fixture.cache(NEXT, now() - 600);
    let output = fixture.ix(&["update", "--check", "--offline"]);
    succeeded(&output);
    let report = words(&output);
    assert!(
        report.contains(NEXT) && report.contains("checked 10 minutes ago"),
        "{report}"
    );

    let output = fixture.ix(&["update", "--offline"]);
    failure(&output, Outcome::Refused, "update_offline");
    assert_eq!(fixture.calls("git"), [""; 0]);
    assert_eq!(fixture.calls("cargo"), [""; 0]);
}

#[trace("FR-140-AC-5")]
#[test]
fn a_failing_or_missing_cargo_keeps_the_installation() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    fixture.cargo("exit 101");
    let output = fixture.ix(&["update"]);
    failure(&output, Outcome::Internal, "update_failed");
    assert_eq!(fixture.calls("cargo"), [CARGO_CALL]);
    assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());

    fs::remove_file(fixture.path("tools/cargo")).unwrap();
    let output = fixture.ix(&["update"]);
    failure(&output, Outcome::Internal, "update_failed");
    assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());
}

#[trace("FR-141-AC-1", "FR-141-AC-2", "FR-141-AC-4")]
#[test]
fn a_rejected_replacement_restores_the_previous_binary() {
    for (name, binary, receipt, cargo_status) in [
        ("cannot run", "exit 1".to_owned(), NEXT, 0),
        ("hangs", "exec /bin/sleep 60".to_owned(), NEXT, 0),
        ("gives no report", "echo ix 9.0.0".to_owned(), NEXT, 0),
        ("reports another revision", replacement(OTHER), NEXT, 0),
        ("follows a manager failure", replacement(NEXT), NEXT, 101),
    ] {
        let fixture = Fixture::new();
        fixture.stage(&binary, receipt);
        fixture.cargo(&format!("{}\nexit {cargo_status}", fixture.replace()));
        let record = failure(
            &fixture.ix(&["update"]),
            Outcome::Internal,
            "update_rolled_back",
        );
        assert_eq!(
            text(&record, "remedy"),
            format!("cargo install --git {REPOSITORY} --rev {INSTALLED} --locked --force ix"),
            "{name}"
        );
        assert!(fixture.keeps_installed_binary(), "{name}");

        // The receipt now names the rejected commit.
        let output = fixture.ix(&["update"]);
        succeeded(&output);
        assert!(words(&output).contains("records another commit"), "{name}");
        assert_eq!(fixture.calls("cargo").len(), 1, "{name}");
    }
}

#[trace("FR-141-AC-1")]
#[test]
fn a_replacement_without_a_matching_receipt_is_rejected() {
    for receipt in [None, Some(("?branch=next", NEXT)), Some(("", OTHER))] {
        let fixture = Fixture::new();
        match receipt {
            Some((selector, revision)) => fixture.receipt("staged", selector, revision),
            None => fs::write(fixture.path("staged/.crates.toml"), "[v1]\n").unwrap(),
        }
        let record = failure(
            &fixture.ix(&["update"]),
            Outcome::Internal,
            "update_rolled_back",
        );
        assert!(text(&record, "remedy").contains(INSTALLED));
        assert!(fixture.keeps_installed_binary(), "{receipt:?}");
    }
}

#[trace("FR-141-AC-5")]
#[test]
fn an_update_without_room_for_the_private_copy_starts_no_manager() {
    let fixture = Fixture::new();
    let directory = fixture.path("cargo/bin");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).unwrap();
    let writable = File::create(directory.join("probe")).is_ok();
    let output = fixture.ix(&["update"]);
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!writable, "this test needs a user without root privileges");
    failure(&output, Outcome::Internal, "update_failed");
    assert_eq!(fixture.calls("cargo"), [""; 0]);
    assert!(fixture.keeps_installed_binary());
}

#[trace("FR-141-AC-6")]
#[test]
fn a_failed_restore_keeps_the_previous_binary_and_names_it() {
    let fixture = Fixture::new();
    let directory = fixture.path("cargo/bin");
    fixture.stage(&replacement(OTHER), NEXT);
    fixture.cargo(&format!(
        "{}\n/bin/chmod 555 '{}'",
        fixture.replace(),
        directory.display()
    ));
    let output = fixture.ix(&["update"]);
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    let record = failure(&output, Outcome::Internal, "update_restore_failed");
    let copy = Path::new(text(&record, "path"));
    assert_eq!(copy.parent(), Some(directory.as_path()));
    assert!(is_previous(copy));
}

#[trace("FR-141-AC-7")]
#[test]
fn an_interrupted_update_keeps_or_restores_the_previous_binary() {
    for signal in ["INT", "TERM"] {
        for (replaces, kind) in [(false, "update_failed"), (true, "update_rolled_back")] {
            let fixture = Fixture::new();
            let replace = if replaces {
                fixture.replace()
            } else {
                String::new()
            };
            fixture.cargo(&format!("{replace}\nkill -{signal} \"$PPID\"\nexit 130"));
            failure(&fixture.ix(&["update"]), Outcome::Internal, kind);
            assert!(fixture.keeps_installed_binary(), "{signal} {kind}");
        }
    }
}

#[trace("FR-213-AC-2", "FR-213-AC-7")]
#[test]
fn a_killed_update_printed_its_copy_and_its_recovery_reports_the_rollback() {
    let fixture = Fixture::new();
    fixture.cargo("kill -KILL \"$PPID\"");
    let output = fixture.ix(&["update"]);
    assert!(!output.status.success() && output.stderr.is_empty());
    let copy = Path::new(stdout(&output).lines().last().unwrap().trim());
    assert!(is_previous(copy), "{output:?}");

    // Name another former commit, as if the present binary were a rejected candidate.
    let journal = fixture.path("cargo/bin/.ix-update-journal.json");
    let text_before = fs::read_to_string(&journal).unwrap();
    fs::write(&journal, text_before.replace(INSTALLED, OTHER)).unwrap();
    fixture.receipt("cargo", "", NEXT);
    let record = failure(
        &fixture.ix(&["update"]),
        Outcome::Internal,
        "update_rolled_back",
    );
    assert_eq!(
        text(&record, "remedy"),
        format!("cargo install --git {REPOSITORY} --rev {OTHER} --locked --force ix")
    );
    assert!(fixture.keeps_installed_binary());
    assert!(!journal.exists());
    assert_eq!(fixture.calls("cargo"), [CARGO_CALL]);
}

#[trace("FR-213-AC-8")]
#[test]
fn an_update_that_cannot_print_its_copy_starts_no_manager() {
    let fixture = Fixture::new();
    let before = fixture.snapshot();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = fixture
        .command()
        .args(["--diagnostics-format=json", "update"])
        .stdout(writer)
        .output()
        .unwrap();
    let record = failure(&output, Outcome::Internal, "update_failed");
    assert!(
        text(&record, "remedy").contains("standard output"),
        "{record}"
    );
    assert_eq!(fixture.calls("cargo"), [""; 0]);
    assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());
    assert!(fixture.keeps_installed_binary());
}

#[trace("FR-142-AC-1")]
#[test]
fn a_notice_reads_the_source_once_per_interval() {
    let fixture = Fixture::new();
    for _ in 0..2 {
        let (output, terminal) = fixture.terminal(ELIGIBLE, &[]);
        assert!(output.status.success(), "{terminal}");
        for expected in [NEXT, INSTALLED, "ix update"] {
            assert!(terminal.contains(expected), "{expected}: {terminal}");
        }
        assert_eq!(fixture.lookups(), 1);
    }
    fixture.cache(OTHER, now() - 25 * 3600);
    let (_, terminal) = fixture.terminal(ELIGIBLE, &[]);
    assert!(terminal.contains(NEXT), "{terminal}");
    assert_eq!(fixture.lookups(), 2);
    assert_eq!(fixture.calls("cargo"), [""; 0]);

    fixture.head(INSTALLED);
    fixture.cache(OTHER, now() - 25 * 3600);
    let (_, terminal) = fixture.terminal(ELIGIBLE, &[]);
    assert!(!terminal.contains("is available"), "{terminal}");
    assert_eq!(fixture.lookups(), 3);
}

#[trace("FR-142-AC-2", "FR-075-AC-6")]
#[test]
fn ineligible_commands_and_inactive_policies_make_no_source_call() {
    let fixture = Fixture::new();
    let quiet = |args: &[&str], env: &[(&str, &str)]| {
        let (_, terminal) = fixture.terminal(args, env);
        assert!(!terminal.contains("is available"), "{args:?} {env:?}");
        assert_eq!(fixture.lookups(), 0, "{args:?} {env:?}");
    };
    for args in [
        &["--help"][..],
        &["version"],
        &["completion", "bash"],
        &["config", "get", "absent-namespace", "absent"],
        &["marketplace", "list", "--json"],
        &["--diagnostics-format=json", "marketplace", "list"],
        &["marketplace", "search", "anything", "--offline"],
    ] {
        quiet(args, &[]);
    }
    for env in [
        ("CARGO_NET_OFFLINE", "true"),
        ("CI", "true"),
        ("CI", "1"),
        ("IX_UPDATE_CHECK", "false"),
        ("IX_UPDATE_CHECK", "0"),
        ("IX_UPDATE_CHECK", "1"),
    ] {
        quiet(ELIGIBLE, &[env]);
    }
    assert!(fixture.ix(ELIGIBLE).status.success());
    assert_eq!(fixture.lookups(), 0, "piped stderr");

    let disabled = fixture.ix(&["config", "set", "updateCheck.enabled", "false"]);
    assert!(disabled.status.success(), "{disabled:?}");
    quiet(ELIGIBLE, &[]);
    fixture.write("config/ix/config.yaml", "unknown: true\n");
    quiet(ELIGIBLE, &[("IX_UPDATE_CHECK", "false")]);
    fs::remove_file(fixture.path("config/ix/config.yaml")).unwrap();
    for (selector, revision) in [("?rev=abc", INSTALLED), ("", OTHER)] {
        fixture.receipt("cargo", selector, revision);
        quiet(ELIGIBLE, &[]);
    }

    fixture.receipt("cargo", "", INSTALLED);
    let (_, terminal) = fixture.terminal(ELIGIBLE, &[("CI", "false")]);
    assert!(terminal.contains("is available"), "{terminal}");
}

#[trace("FR-142-AC-3")]
#[test]
fn a_failed_lookup_is_silent_until_the_next_interval() {
    let fixture = Fixture::new();
    let expected = fixture.ix(ELIGIBLE).stdout;
    fixture.git("2.43.0", "exit 2");
    for _ in 0..2 {
        let (output, terminal) = fixture.terminal(ELIGIBLE, &[]);
        assert!(output.status.success());
        assert_eq!(output.stdout, expected);
        assert_eq!(terminal, "");
        assert_eq!(fixture.lookups(), 1);
    }

    let fixture = Fixture::new();
    fixture.write("cache/ix", "a file where the cache directory belongs");
    let (output, terminal) = fixture.terminal(ELIGIBLE, &[]);
    assert!(output.status.success());
    assert_eq!(terminal, "");
    assert_eq!(fixture.lookups(), 0);
}

#[trace("FR-142-AC-4")]
#[test]
fn an_inapplicable_record_supplies_no_notice() {
    let record = |repository: &str, installed: &str, checked_at: u64| {
        json!({
            "schema_version": 1,
            "repository": repository,
            "installed": installed,
            "candidate": OTHER,
            "checked_at": checked_at,
        })
    };
    for record in [
        json!("not a record"),
        record(REPOSITORY, INSTALLED, now() + 3600),
        record(REPOSITORY, NEXT, now()),
        record("https://example.test/ix", INSTALLED, now()),
    ] {
        let fixture = Fixture::new();
        fixture.head(INSTALLED);
        fixture.record(&record);
        let (_, terminal) = fixture.terminal(ELIGIBLE, &[]);
        assert_eq!(terminal, "", "{record}");
        assert_eq!(fixture.lookups(), 1, "{record}");
    }
}

#[trace("FR-142-AC-5")]
#[test]
fn only_the_operator_enables_automatic_installation() {
    const DEFAULT_UPDATE: &str = "config/ix/config.d/update.yaml";
    const DEFAULT_CORE: &str = "config/ix/config.yaml";
    let opt_in = "autoInstall: true\n";
    let enabled = "updateCheck:\n  enabled: true\n";
    let disabled = "updateCheck:\n  enabled: false\n";
    for (operator, project, other) in [
        // Only the project or the overridden root opts in.
        (
            &[][..],
            ("work/.ix/config.d/update.yaml", opt_in),
            ("other/config.d/update.yaml", opt_in),
        ),
        // The operator opts in and disables checks.
        (
            &[(DEFAULT_UPDATE, opt_in), (DEFAULT_CORE, disabled)],
            ("work/.ix/config.yaml", enabled),
            ("other/config.yaml", enabled),
        ),
    ] {
        for (source, (location, contents)) in
            [("project", project), ("flag", other), ("env", other)]
        {
            // A separate fixture makes each lookup live.
            let fixture = Fixture::new();
            for (location, contents) in operator {
                fixture.write(location, contents);
            }
            fixture.write(location, contents);
            let root = fixture.path("other");
            let root = root.to_str().unwrap();
            let flag = format!("--config-root={root}");
            let (_, terminal) = match source {
                "flag" => fixture.terminal(&[&[flag.as_str()], ELIGIBLE].concat(), &[]),
                "env" => fixture.terminal(ELIGIBLE, &[("IX_CONFIG_ROOT", root)]),
                _ => fixture.terminal(ELIGIBLE, &[]),
            };
            assert!(terminal.contains("is available"), "{source}: {terminal}");
            assert_eq!(fixture.lookups(), 1, "{source} {operator:?}");
            assert!(fixture.calls("cargo").is_empty(), "{source} {operator:?}");
        }
    }

    let fixture = Fixture::new();
    fixture.cache(NEXT, now());
    // A cached candidate authorizes nothing.
    fixture.write(DEFAULT_UPDATE, opt_in);
    let (_, terminal) = fixture.terminal(ELIGIBLE, &[]);
    assert!(terminal.contains("is available"), "{terminal}");
    assert_eq!(fixture.calls("cargo"), [""; 0]);

    fs::remove_file(fixture.path("cache/ix/update-check.json")).unwrap();
    let expected = fixture.ix(ELIGIBLE).stdout;
    let (output, terminal) = fixture.terminal(ELIGIBLE, &[]);
    assert!(output.status.success());
    assert_eq!(output.stdout, expected);
    assert!(terminal.contains("IX is updated to commit"), "{terminal}");
    assert_eq!(fixture.calls("cargo"), [CARGO_CALL]);

    let fixture = Fixture::new();
    fixture.terminal(ELIGIBLE, &[("IX_UPDATE_AUTO_INSTALL", "true")]);
    assert_eq!(fixture.calls("cargo"), [CARGO_CALL]);
}

#[trace("FR-142-AC-6", "FR-213-AC-8")]
#[test]
fn a_failed_automatic_installation_is_one_warning() {
    let fixture = Fixture::new();
    let expected = fixture.ix(ELIGIBLE).stdout;
    fixture.stage(&replacement(OTHER), NEXT);
    let (output, terminal) = fixture.terminal(ELIGIBLE, &[("IX_UPDATE_AUTO_INSTALL", "true")]);
    assert!(output.status.success());
    assert_eq!(output.stdout, expected);
    assert_eq!(
        terminal.matches("The update was rejected").count(),
        1,
        "{terminal}"
    );
    let unwrapped = terminal.split_whitespace().collect::<String>();
    let copy = fixture.path("cargo/bin/.ix-previous-");
    let printed = unwrapped.find(&format!("Therecoverycopyis{}", copy.display()));
    let rejected = unwrapped.find("Theupdatewasrejected");
    assert!(printed.is_some() && printed < rejected, "{terminal}");
    assert!(fixture.keeps_installed_binary());
}

#[trace("FR-140-AC-6")]
#[test]
fn cargo_can_select_only_the_host_package_from_this_repository() {
    fn packages(directory: &Path, found: &mut Vec<String>) {
        let manifest = directory.join("Cargo.toml");
        if let Ok(manifest) = fs::read_to_string(manifest) {
            let manifest: toml::Table = toml::from_str(&manifest).unwrap();
            let executable = manifest.contains_key("bin")
                || directory.join("src/main.rs").exists()
                || directory.join("src/bin").exists();
            if let Some(package) = manifest.get("package").filter(|_| executable) {
                found.push(package.get("name").unwrap().as_str().unwrap().to_owned());
            }
        }
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type().unwrap().is_dir()
                && !name.starts_with('.')
                && name != "target"
                && name != "node_modules"
            {
                packages(&entry.path(), found);
            }
        }
    }
    let mut found = Vec::new();
    packages(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        &mut found,
    );
    assert_eq!(found, ["ix"]);
}

fn with_tools() -> Fixture {
    let fixture = Fixture::new();
    for name in ["docker", "kind", "kubectl", "helm"] {
        fixture.tool(name, &format!("echo '{name} v1.2.3'"));
    }
    fixture
}

#[trace("FR-143-AC-1", "FR-143-AC-4")]
#[test]
fn the_doctor_runs_only_local_version_commands_for_the_selected_surfaces() {
    let fixture = with_tools();
    let before = fixture.snapshot();
    let output = fixture.ix(&["doctor"]);
    let report = succeeded(&output).split_whitespace().collect::<String>();
    for name in TOOLS {
        let path = fixture.path("tools").join(name).display().to_string();
        assert!(report.contains(&format!("({path})")), "{name}: {report}");
    }
    for (name, call) in [
        ("git", "--version"),
        ("cargo", "--version"),
        ("docker", "--version"),
        ("kind", "version"),
        ("kubectl", "version --client"),
        ("helm", "version --short"),
    ] {
        assert_eq!(fixture.calls(name), [call]);
    }
    assert!(fixture.npm_is_untouched());

    succeeded(&fixture.ix(&["doctor", "tunnel"]));
    for (name, count) in TOOLS.into_iter().zip([1, 1, 1, 1, 2, 2]) {
        assert_eq!(fixture.calls(name).len(), count, "{name}");
    }
    assert_eq!(fixture.changed_since(&before), Vec::<PathBuf>::new());
    diagnostics(&fixture.ix(&["doctor", "unknown"]), Outcome::Invalid);
}

#[trace("FR-143-AC-2")]
#[test]
fn the_doctor_names_each_unusable_tool_with_its_surfaces_and_remedy() {
    let fixture = with_tools();
    fixture.git("2.37.9", "exit 2");
    fixture.tool("kind", "exec /bin/sleep 60");
    fixture.tool("kubectl", "exit 1");
    fs::create_dir(fixture.path("work/relative")).unwrap();
    for name in ["docker", "helm"] {
        fs::rename(
            fixture.path("tools").join(name),
            fixture.path("work/relative").join(name),
        )
        .unwrap();
    }
    let output = fixture
        .command()
        .args(["--diagnostics-format=json", "doctor"])
        .env(
            "PATH",
            std::env::join_paths([PathBuf::from("relative"), fixture.path("tools")]).unwrap(),
        )
        .output()
        .unwrap();
    let records = diagnostics(&output, Outcome::Partial);
    let found = records
        .iter()
        .map(|record| (text(record, "subject"), text(record, "kind")))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            ("git", "dependency_incompatible"),
            ("docker", "dependency_missing"),
            ("kind", "dependency_failed"),
            ("kubectl", "dependency_failed"),
        ]
    );
    for (record, surfaces) in records.iter().zip([
        "update, elements, marketplace",
        "local",
        "local",
        "local, tunnel",
    ]) {
        let message = text(record, "message");
        assert!(
            message.contains(&format!("Needed by {surfaces}.")),
            "{message}"
        );
        assert!(text(record, "remedy").starts_with("Install "));
    }
    assert_eq!(fixture.calls("docker"), [""; 0]);
    // The host can supply Helm, so its absence is stated and is not a problem.
    assert_eq!(fixture.calls("helm"), [""; 0]);
    assert!(
        words(&output).contains("not installed; ix downloads v3."),
        "{}",
        words(&output)
    );
    assert!(!fixture.path("home/.cache/ix/tools").exists());
}

#[trace("FR-143-AC-3", "FR-142-AC-5")]
#[test]
fn the_doctor_reports_the_owner_and_the_update_policy() {
    let fixture = with_tools();
    fixture.write("config/ix/config.d/update.yaml", "autoInstall: true\n");
    fixture.cache(NEXT, now());
    for (selector, revision, owner, policy) in [
        ("", INSTALLED, "Cargo, in", "every 24 hours"),
        (
            "?branch=next",
            INSTALLED,
            "pinned to branch next",
            "on, but inactive for a pinned installation",
        ),
        (
            "",
            OTHER,
            "unconfirmed, because",
            "on, but inactive without a confirmed owner",
        ),
    ] {
        fixture.receipt("cargo", selector, revision);
        let output = fixture.ix(&["doctor", "update"]);
        succeeded(&output);
        let report = words(&output);
        assert!(
            report.contains(owner) && report.contains(policy),
            "{report}"
        );
        assert_eq!(report.contains(NEXT), owner == "Cargo, in", "{report}");
    }
    assert_eq!(
        fixture.calls("cargo").len(),
        1,
        "only a confirmed owner needs Cargo"
    );

    fixture.receipt("cargo", "", INSTALLED);
    fixture.write("config/ix/config.d/update.yaml", "autoInstall: sometimes\n");
    let output = fixture.ix(&["doctor", "update"]);
    let record = failure(&output, Outcome::Partial, "config_invalid");
    assert_eq!(text(&record, "subject"), "update");
    assert!(words(&output).contains("Automatic installation — off"));
}

// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

use ix_trace_rs::trace;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const ARGV: &str = include_str!("argv.tsv");
const MISMATCHES: &str = include_str!("mismatches.tsv");
const MATRIX: &str = include_str!("../../docs/compatibility.md");
const SENTINEL: &str = "fixture-secret-do-not-print";
static NEXT_SANDBOX: AtomicUsize = AtomicUsize::new(0);

struct Sandbox {
    directory: PathBuf,
    launcher: PathBuf,
    node: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let launcher = env::var_os("IX_BASELINE_LAUNCHER").expect("set IX_BASELINE_LAUNCHER");
        let launcher = fs::canonicalize(launcher).expect("resolve the pinned npm launcher");
        let node = PathBuf::from(env::var_os("IX_BASELINE_NODE").expect("set IX_BASELINE_NODE"));
        assert!(node.is_absolute(), "IX_BASELINE_NODE must be absolute");
        let directory = env::temp_dir().join(format!(
            "ix-compatibility-{}-{}",
            std::process::id(),
            NEXT_SANDBOX.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).expect("create isolated fixture directory");
        let sandbox = Self {
            directory,
            launcher,
            node,
        };
        fs::create_dir(sandbox.directory.join("home")).expect("create fixture home");
        fs::create_dir(sandbox.directory.join("bin")).expect("create empty PATH");
        sandbox
    }

    fn config(&self, file: &str) -> PathBuf {
        self.directory.join("config/ix").join(file)
    }

    fn write(&self, path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("create fixture parent");
        fs::write(path, contents).expect("seed fixture file");
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    /// Run the Rust host under test against the same isolated roots.
    fn rust(&self, args: &[&str]) -> Output {
        let candidate = env::var_os("IX_CANDIDATE").expect("set IX_CANDIDATE to the built ix");
        let candidate = fs::canonicalize(candidate).expect("resolve the Rust candidate");
        self.command(&candidate)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("rust ix {args:?}: {error}"))
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.directory)
            .env_clear()
            .env("HOME", self.directory.join("home"))
            .env("XDG_CONFIG_HOME", self.directory.join("config"))
            .env("XDG_CACHE_HOME", self.directory.join("cache"))
            .env("XDG_DATA_HOME", self.directory.join("data"))
            .env("XDG_STATE_HOME", self.directory.join("state"))
            .env("KUBECONFIG", self.directory.join("no-kubeconfig"))
            .env("PATH", self.directory.join("bin"))
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C.UTF-8");
        command
    }

    fn run_with(&self, args: &[&str], environment: &[(&str, &str)]) -> Output {
        self.command(&self.node)
            .arg(&self.launcher)
            .args(args)
            .envs(environment.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("ix {args:?}: {error}"))
    }
}

fn wait_for_prompt(lines: &Receiver<String>, transcript: &mut String, prompt: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !transcript.contains(prompt) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = lines.recv_timeout(remaining).unwrap_or_else(|error| {
            panic!("prompt {prompt:?} missing from terminal transcript {transcript:?}: {error}")
        });
        transcript.push_str(&line);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn verify(args: &[&str], output: &Output, code: i32, stdout: &str, stderr: &str) {
    let actual_stdout = std::str::from_utf8(&output.stdout).expect("UTF-8 stdout");
    let actual_stderr = std::str::from_utf8(&output.stderr).expect("UTF-8 stderr");
    assert_eq!(
        output.status.code(),
        Some(code),
        "ix {args:?}: stdout={actual_stdout:?}, stderr={actual_stderr:?}"
    );
    for (stream, actual, expected) in [
        ("stdout", actual_stdout, stdout),
        ("stderr", actual_stderr, stderr),
    ] {
        assert!(
            !actual.contains(SENTINEL),
            "ix {args:?} disclosed a secret on {stream}"
        );
        if expected.is_empty() {
            assert!(
                actual.is_empty(),
                "ix {args:?}: unexpected {stream} {actual:?}"
            );
        } else {
            assert!(
                actual.contains(expected),
                "ix {args:?}: {stream} lacks {expected:?}: {actual:?}"
            );
        }
    }
}

fn check(sandbox: &Sandbox, args: &[&str], code: i32, stdout: &str, stderr: &str) {
    verify(args, &sandbox.run(args), code, stdout, stderr);
}

#[trace("FR-004-AC-3", "FR-038-AC-19")]
#[test]
fn command_usage_and_flag_spellings() {
    let sandbox = Sandbox::new();
    let rows: Vec<_> = ARGV.lines().collect();
    assert_eq!(rows.len(), 63);
    let documented: Vec<_> = MATRIX
        .lines()
        .filter_map(|line| {
            line.strip_prefix("| ix ")?
                .split_once('|')
                .map(|(route, _)| route.trim_end())
        })
        .collect();
    assert_eq!(
        documented.len(),
        rows.len(),
        "one matrix row per captured command"
    );
    for (row, documented_route) in rows.into_iter().zip(documented) {
        let [route, syntax, flags] = row.split('\t').collect::<Vec<_>>()[..] else {
            panic!("bad argv fixture row: {row}");
        };
        assert_eq!(route, documented_route);
        let mut args: Vec<_> = route.split_whitespace().collect();
        args.push("--help");
        let output = sandbox.run(&args);
        verify(&args, &output, 0, "USAGE\n", "");
        let stdout = std::str::from_utf8(&output.stdout).expect("UTF-8 help");
        let usage = stdout.split_once("\nUSAGE\n").expect("usage block").1;
        let usage = usage.split("\n\n").next().expect("usage text");
        assert_eq!(
            usage.split_whitespace().collect::<Vec<_>>().join(" "),
            format!("$ ix {route} {syntax}")
        );
        let actual_flags: Vec<_> = stdout
            .split("\n\n")
            .filter(|section| {
                section.starts_with("FLAGS\n") || section.starts_with("GLOBAL FLAGS\n")
            })
            .flat_map(str::lines)
            .map(str::trim)
            .filter(|line| line.starts_with('-'))
            .map(|line| line.split("  ").next().expect("flag spelling"))
            .collect();
        assert_eq!(actual_flags.join("; "), flags, "ix {route} flag spellings");
    }
}

#[trace("FR-035-AC-6", "FR-035-AC-8")]
#[test]
fn top_level_aliases_share_their_local_handlers() {
    let sandbox = Sandbox::new();
    for args in [
        ["down", "all", "fixture"].as_slice(),
        &["local", "halt", "all", "fixture"],
    ] {
        check(
            &sandbox,
            args,
            1,
            "",
            "Cannot mix \"all\" with named services",
        );
    }
    for args in [
        ["up", "all", "fixture"].as_slice(),
        &["local", "up", "all", "fixture"],
    ] {
        check(&sandbox, args, 1, "requires --from-source", "");
    }
    for args in [
        ["list", "--role", "invalid"].as_slice(),
        &["local", "list", "--role", "invalid"],
    ] {
        check(
            &sandbox,
            args,
            2,
            "",
            "Expected --role=invalid to be one of: app, service",
        );
    }
}

#[test]
fn spec_and_documentation_only_paths_are_absent() {
    let sandbox = Sandbox::new();
    for args in [
        ["local", "cluster", "up", "--help"].as_slice(),
        &["local", "auth", "kubeconfig", "rotate", "--help"],
        &["flow", "--help"],
        &["workflow", "--help"],
    ] {
        check(&sandbox, args, 2, "", "not found.");
    }
}

#[trace("FR-020-AC-2")]
#[test]
fn config_values_precedence_and_diagnostics() {
    let sandbox = Sandbox::new();
    check(&sandbox, &["config", "set", "theme", "dark"], 0, "Set", "");
    let core = sandbox.config("config.yaml");
    assert!(
        fs::read_to_string(&core)
            .expect("core config")
            .contains("theme: dark")
    );
    check(&sandbox, &["config", "get", "theme"], 0, "dark", "");
    let get = ["config", "get", "theme"];
    verify(
        &get,
        &sandbox.run_with(&get, &[("IX_THEME", "light")]),
        0,
        "light",
        "",
    );
    check(
        &sandbox,
        &["config", "get", "unset-fixture"],
        0,
        "core.unset-fixture is unset",
        "",
    );
    check(
        &sandbox,
        &["config", "get", "unknown-fixture", "theme"],
        1,
        "unknown-fixture",
        "",
    );
    check(
        &sandbox,
        &["config", "set", "cluster.context", "fixture"],
        1,
        "Unrecognized key: \"cluster\"",
        "",
    );
    assert!(
        !fs::read_to_string(&core)
            .expect("core config")
            .contains("cluster:")
    );
    sandbox.write(&core, "theme: unknown-fixture\n");
    check(&sandbox, &["config", "doctor"], 1, "failed validation", "");
}

#[trace("FR-046-AC-1", "FR-046-AC-6")]
#[test]
fn invalid_site_values_name_the_file() {
    let sandbox = Sandbox::new();
    let path = sandbox.config("values.d/fixture.yaml");
    sandbox.write(&path, "- not-a-mapping\n");
    let args = ["local", "up", "fixture"];
    let diagnostic = format!("Site values file {} is not a YAML mapping", path.display());
    check(&sandbox, &args, 1, &diagnostic, "");
    assert_eq!(
        fs::read_to_string(path).expect("site values"),
        "- not-a-mapping\n"
    );
}

#[trace("FR-006-AC-3")]
#[test]
fn absent_cluster_and_unavailable_status() {
    let sandbox = Sandbox::new();
    let down = ["local", "cluster", "down", "-y"];
    verify(
        &down,
        &sandbox.run_with(&down, &[("IX_KIND_CLUSTER_NAME", "fixture")]),
        0,
        "Cluster 'fixture' does not exist. Nothing to delete.",
        "",
    );
    check(
        &sandbox,
        &["local", "status"],
        1,
        "Cannot reach cluster",
        "",
    );
    check(
        &sandbox,
        &["local", "cluster", "status"],
        1,
        "Cannot reach cluster",
        "kubectl",
    );
}

#[trace("FR-006-AC-1", "FR-006-AC-6", "NFR-002-AC-1")]
#[test]
fn terminal_teardown_rejects_a_mismatched_name() {
    let sandbox = Sandbox::new();
    // `kind get clusters` would create these files if confirmation leaked through.
    symlink("/usr/bin/touch", sandbox.directory.join("bin/kind"))
        .expect("install inert kind double");

    let mut child = sandbox
        .command(Path::new("/usr/bin/timeout"))
        .args([
            "--kill-after=2s",
            "10s",
            "/usr/bin/script",
            "--quiet",
            "--return",
            "--echo=never",
            "--command",
            "exec \"$IX_BASELINE_NODE\" \"$IX_BASELINE_LAUNCHER\" local cluster down",
            "/dev/null",
        ])
        .env("IX_BASELINE_NODE", &sandbox.node)
        .env("IX_BASELINE_LAUNCHER", &sandbox.launcher)
        .env("IX_KIND_CLUSTER_NAME", "fixture-cluster")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start bounded pseudo-terminal");
    let mut input = child.stdin.take().expect("terminal input");
    let output = child.stdout.take().expect("terminal output");

    thread::scope(|scope| {
        let (send, lines) = mpsc::channel();
        scope.spawn(move || {
            for line in BufReader::new(output.take(64 * 1024)).lines() {
                if send.send(line.expect("UTF-8 terminal output")).is_err() {
                    break;
                }
            }
        });
        let mut transcript = String::new();
        wait_for_prompt(
            &lines,
            &mut transcript,
            "Delete kind cluster 'fixture-cluster'?",
        );
        input.write_all(b"y").expect("confirm first prompt");
        wait_for_prompt(
            &lines,
            &mut transcript,
            "Type the cluster name 'fixture-cluster' to confirm deletion:",
        );
        input
            .write_all(b"wrong-name")
            .expect("type a different cluster name");
        wait_for_prompt(&lines, &mut transcript, "wrong-name");
        input.write_all(b"\r").expect("submit the mismatched name");
        wait_for_prompt(
            &lines,
            &mut transcript,
            "Name did not match 'fixture-cluster'. Aborting",
        );
        assert_eq!(
            child.wait().expect("wait for terminal exit").code(),
            Some(0)
        );
    });
    assert!(
        !sandbox.directory.join("get").exists(),
        "teardown reached kind after the mismatch"
    );
    assert!(
        !sandbox.directory.join("clusters").exists(),
        "teardown reached kind after the mismatch"
    );
}

#[trace("FR-020-AC-6")]
#[test]
fn secret_source_and_errors_hide_values() {
    let sandbox = Sandbox::new();
    let environment = [("IX_GITHUB_TOKEN", SENTINEL)];
    let which = ["secrets", "which", "core.github-token"];
    verify(&which, &sandbox.run(&which), 0, "unset", "");
    let identity = sandbox.config("secrets.key");
    let blob = sandbox.config("secrets.d/core.age");
    let identity_bytes = include_str!("age-fixture/secrets.key");
    sandbox.write(&identity, identity_bytes);
    fs::set_permissions(&identity, fs::Permissions::from_mode(0o600))
        .expect("protect fixture identity");
    fs::create_dir_all(blob.parent().expect("secrets directory"))
        .expect("create fixture secrets directory");
    fs::write(&blob, include_bytes!("age-fixture/core.age")).expect("seed legacy age blob");
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o600)).expect("protect fixture blob");
    verify(&which, &sandbox.run(&which), 0, "age-file", "");
    verify(
        &which,
        &sandbox.run_with(&which, &environment),
        0,
        "env",
        "",
    );
    let list = ["secrets", "list"];
    verify(
        &list,
        &sandbox.run_with(&list, &environment),
        0,
        "env (backend=age-file)",
        "",
    );
    let remove = ["secrets", "rm", "core.github-token", "--strict"];
    verify(
        &remove,
        &sandbox.run_with(&remove, &environment),
        1,
        "which=env",
        "",
    );
    assert!(
        !blob.exists(),
        "remove deletes the persisted entry despite the environment override"
    );
    assert_eq!(
        fs::read_to_string(identity).expect("legacy identity"),
        identity_bytes
    );
    check(&sandbox, &which, 0, "unset", "");
    check(
        &sandbox,
        &["secrets", "which", "bad-id"],
        1,
        "invalid secret id",
        "",
    );
}

#[trace("FR-038-AC-1", "FR-038-AC-24", "FR-038-AC-25")]
#[test]
fn tunnel_domain_round_trips_local_config() {
    let sandbox = Sandbox::new();
    check(&sandbox, &["tunnel", "domain"], 0, "agent-ix.dev", "");
    let path = sandbox.config("config.d/local.yaml");
    assert!(!path.exists());
    check(
        &sandbox,
        &["tunnel", "domain", "site.example.test"],
        0,
        "CNAME",
        "",
    );
    let before = fs::read_to_string(&path).expect("local config");
    assert!(before.contains("baseDomain: site.example.test"));
    check(&sandbox, &["tunnel", "domain"], 0, "site.example.test", "");
    let bad = ["tunnel", "domain", "single-label"];
    verify(
        &bad,
        &sandbox.run(&bad),
        1,
        "Invalid base domain",
        "Invalid base domain",
    );
    assert_eq!(fs::read_to_string(&path).expect("local config"), before);
}

#[trace(
    "FR-012-AC-1",
    "FR-012-AC-2",
    "FR-012-AC-4",
    "FR-012-AC-5",
    "FR-012-AC-6",
    "FR-012-AC-7"
)]
#[test]
fn legacy_tap_state_and_listing() {
    let sandbox = Sandbox::new();
    let list = ["elements", "tap", "list"];
    let output = sandbox.run(&list);
    verify(&list, &output, 0, "(root)", "");
    assert_eq!(
        output.stdout,
        "  \x1b[90m⊙\x1b[39m  \x1b[90m[\x1b[39m ix elements tap list \x1b[90m]\x1b[39m\n\x1b[2m┌─┘\x1b[22m\n\x1b[36m•\x1b[39m github.com/agent-ix\x1b[2m  — \x1b[22m(root)\n\n\x1b[36m✧\x1b[39m 1 tap(s) configured.\n".as_bytes()
    );
    let file = sandbox.config("elements-taps.yaml");
    let cache = sandbox
        .directory
        .join("cache/ix/elements/github_com_fixture_catalog.json");
    let tap = "github.com/fixture/catalog";
    let add = ["elements", "tap", "add", tap];
    sandbox.write(&cache, "{}");
    check(&sandbox, &add, 0, "Added tap", "");
    let saved = fs::read_to_string(&file).expect("tap config");
    assert_eq!(
        saved,
        "taps:\n  - github.com/agent-ix\n  - github.com/fixture/catalog\n"
    );
    assert!(!cache.exists(), "add must invalidate the affected cache");
    sandbox.write(&cache, "{}");
    check(&sandbox, &add, 0, "already configured", "");
    assert_eq!(fs::read_to_string(&file).expect("tap config"), saved);
    assert!(cache.exists(), "duplicate add preserves cache");
    check(&sandbox, &list, 0, tap, "");
    check(
        &sandbox,
        &["elements", "tap", "remove", "github.com/agent-ix"],
        1,
        "Cannot remove the root tap",
        "",
    );
    check(
        &sandbox,
        &["elements", "tap", "remove", tap],
        0,
        "Removed tap",
        "",
    );
    assert_eq!(
        fs::read_to_string(&file).expect("tap config"),
        "taps:\n  - github.com/agent-ix\n"
    );
    assert!(!cache.exists(), "remove must invalidate the affected cache");
}

#[trace("FR-021-AC-4", "FR-022-AC-1", "FR-023-AC-3")]
#[test]
fn built_in_account_commands_without_credentials() {
    let sandbox = Sandbox::new();
    check(&sandbox, &["whoami"], 0, "not logged in", "");
    check(&sandbox, &["logout"], 0, "nothing to do", "");
    check(
        &sandbox,
        &["login", "http://example.invalid", "--no-browser"],
        1,
        "refusing to fetch service discovery over plain HTTP",
        "",
    );
    assert!(!sandbox.config("config.yaml").exists());
}

#[trace("FR-057-AC-3", "FR-047-AC-1")]
#[test]
fn the_rust_host_accepts_every_baseline_route_and_flag() {
    let sandbox = Sandbox::new();
    let mut mismatches = Vec::new();
    for row in ARGV.lines() {
        let [route, _, flags] = row.split('\t').collect::<Vec<_>>()[..] else {
            panic!("bad argv fixture row: {row}");
        };
        let mut args: Vec<_> = route.split_whitespace().collect();
        args.push("--help");
        let output = sandbox.rust(&args);
        if ["login", "logout", "whoami"].contains(&route) {
            // The optional `agent-ix/auth` module supplies these routes.
            let refusal = String::from_utf8_lossy(&output.stderr);
            if output.status.code() != Some(2) || !refusal.contains("ix install agent-ix/auth") {
                mismatches.push(format!("{route}: {:?}: {refusal}", output.status.code()));
            }
            continue;
        }
        if output.status.code() != Some(0) {
            mismatches.push(format!("{route}: help exits {:?}", output.status.code()));
            continue;
        }
        let help = String::from_utf8(output.stdout).expect("UTF-8 help");
        let offered: Vec<_> = help
            .split(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
            .collect();
        for spelling in flags.split("; ").flat_map(|flag| flag.split(", ")) {
            let name = spelling.split('=').next().expect("flag name");
            if !offered.contains(&name) {
                mismatches.push(format!("{route}: {name} is absent"));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[trace("FR-075-AC-6", "FR-057-AC-3")]
#[test]
fn a_false_that_npm_stored_as_true_is_set_again_by_the_rust_host() {
    let sandbox = Sandbox::new();
    let core = sandbox.config("config.yaml");
    let local = sandbox.config("config.d/local.yaml");
    for (args, file, key) in [
        (
            ["config", "set", "telemetry.enabled", "false"].as_slice(),
            &core,
            "telemetry",
        ),
        (
            &["config", "set", "updateCheck.enabled", "false"],
            &core,
            "updateCheck",
        ),
        (
            &["config", "set", "local", "domain.enableExternal", "false"],
            &local,
            "domain",
        ),
    ] {
        check(&sandbox, args, 0, "Set", "");
        let setting = |expected: &str| {
            let text = format!("\n{}", fs::read_to_string(file).expect("shared settings"));
            let section = text
                .split_once(&format!("\n{key}:\n"))
                .expect("settings section")
                .1;
            let line = section
                .lines()
                .take_while(|line| line.starts_with(' '))
                .find(|line| line.trim_start().starts_with("enable"))
                .expect("boolean line");
            assert!(line.ends_with(expected), "{args:?}: {line}");
        };
        // The baseline reads the text `false` as true.
        setting(": true");
        let output = sandbox.rust(args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "rust ix {args:?}: {output:?}"
        );
        setting(": false");
    }
}

#[trace("FR-057-AC-3", "FR-075-AC-4", "FR-144-AC-1", "FR-080-AC-1")]
#[test]
fn each_host_reads_the_state_that_the_other_one_wrote() {
    let sandbox = Sandbox::new();
    let rust = |args: &[&str], expected: &str| {
        let output = sandbox.rust(args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(0),
            "rust ix {args:?}: {output:?}"
        );
        assert!(stdout.contains(expected), "rust ix {args:?}: {stdout}");
        assert!(
            !stdout.contains(SENTINEL),
            "rust ix {args:?} disclosed a secret"
        );
    };

    check(&sandbox, &["config", "set", "theme", "dark"], 0, "Set", "");
    rust(&["config", "get", "theme"], "dark");
    rust(&["config", "set", "theme", "light"], "light");
    check(&sandbox, &["config", "get", "theme"], 0, "light", "");

    let tap = "github.com/fixture/from-npm";
    check(
        &sandbox,
        &["elements", "tap", "add", tap],
        0,
        "Added tap",
        "",
    );
    rust(&["elements", "tap", "list"], tap);
    let added = "github.com/fixture/from-rust";
    rust(&["elements", "tap", "add", added], added);
    check(&sandbox, &["elements", "tap", "list"], 0, added, "");

    check(
        &sandbox,
        &["tunnel", "domain", "npm.example.test"],
        0,
        "CNAME",
        "",
    );
    rust(&["tunnel", "domain"], "npm.example.test");
    rust(
        &["tunnel", "domain", "rust.example.test"],
        "rust.example.test",
    );
    check(&sandbox, &["tunnel", "domain"], 0, "rust.example.test", "");

    let identity = sandbox.config("secrets.key");
    let blob = sandbox.config("secrets.d/core.age");
    sandbox.write(&identity, include_str!("age-fixture/secrets.key"));
    fs::create_dir_all(blob.parent().expect("secrets directory")).expect("secrets directory");
    fs::write(&blob, include_bytes!("age-fixture/core.age")).expect("seed legacy age blob");
    let directory = blob.parent().expect("secrets directory").to_owned();
    for (path, mode) in [(&directory, 0o700), (&identity, 0o600), (&blob, 0o600)] {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("protect fixture");
    }
    // The age store needs TMPDIR on ext4, Btrfs or tmpfs.
    rust(&["secrets", "which", "core.github-token"], "age-file");
}

/// Describe the exit status and the streams that received output.
fn observed(output: &Output) -> String {
    let streams = match (output.stdout.is_empty(), output.stderr.is_empty()) {
        (false, false) => "stdout+stderr",
        (false, true) => "stdout",
        (true, false) => "stderr",
        (true, true) => "none",
    };
    let code = output.status.code().expect("exit status");
    format!("{code} {streams}")
}

/// Return whether one specification defines an acceptance criterion.
fn defines(directory: &Path, criterion: &str) -> bool {
    let row = format!("| {criterion} |");
    fs::read_dir(directory)
        .expect("specification directory")
        .map(|entry| entry.expect("specification entry").path())
        .any(|path| {
            if path.is_dir() {
                return defines(&path, criterion);
            }
            path.extension().is_some_and(|extension| extension == "md")
                && fs::read_to_string(&path)
                    .expect("read specification")
                    .lines()
                    .any(|line| line.starts_with(&row))
        })
}

/// Replay each recorded case on both hosts. A difference needs a criterion.
#[trace("FR-057-AC-3")]
#[test]
fn every_baseline_route_has_a_recorded_disposition() {
    let specifications = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec");
    let routes: Vec<_> = ARGV
        .lines()
        .map(|row| row.split('\t').next().expect("route"))
        .collect();
    let mut covered = BTreeSet::new();
    let mut wrong = Vec::new();
    for row in MISMATCHES.lines() {
        let [case, npm, rust, disposition, criterion, note] =
            row.split('\t').collect::<Vec<_>>()[..]
        else {
            panic!("bad mismatch row: {row}");
        };
        let args: Vec<_> = case.split(' ').collect();
        let route = routes
            .iter()
            .filter(|route| args.starts_with(&route.split(' ').collect::<Vec<_>>()))
            .max_by_key(|route| route.len())
            .unwrap_or_else(|| panic!("{case} is not a baseline route"));
        covered.insert(*route);

        let expected = match disposition {
            "same" => npm == rust && criterion == "-" && note == "-",
            "differs" | "unavailable" | "module" => {
                npm != rust && note != "-" && defines(&specifications, criterion)
            }
            _ => false,
        };
        if !expected {
            wrong.push(format!("{case}: the disposition does not fit the row"));
        }
        // A command must not see the state that another host or case wrote.
        for (host, recorded, output) in [
            ("npm", npm, Sandbox::new().run(&args)),
            ("rust", rust, Sandbox::new().rust(&args)),
        ] {
            let actual = observed(&output);
            if actual != recorded {
                wrong.push(format!("{case}: {host} gave {actual}, recorded {recorded}"));
            }
        }
    }
    let missing: Vec<_> = routes
        .iter()
        .filter(|route| !covered.contains(*route))
        .collect();
    assert!(missing.is_empty(), "routes without a case: {missing:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Record the startup time of both hosts. Run with `--nocapture` to read it.
#[trace("FR-057-AC-3")]
#[test]
fn startup_times_of_both_hosts_are_recorded() {
    const RUNS: u32 = 10;
    let sandbox = Sandbox::new();
    let measure = |run: &dyn Fn() -> Output| {
        let mut times: Vec<_> = (0..RUNS)
            .map(|_| {
                let started = Instant::now();
                assert_eq!(run().status.code(), Some(0));
                started.elapsed()
            })
            .collect();
        times.sort_unstable();
        times[times.len() / 2]
    };
    for args in [["--version"].as_slice(), &["config", "get", "theme"]] {
        let npm = measure(&|| sandbox.run(args));
        let rust = measure(&|| sandbox.rust(args));
        eprintln!("startup median of ix {args:?}: npm {npm:?}, rust {rust:?}");
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiConnection, ApiReadiness, Cancellation, CommandRequest, CommandResult, Context, Error,
    ErrorCode, Executor, HostPorts, Program, SystemExecutor,
};
use ix_config::ConfigRoots;
use ix_trace_rs::trace;

use super::record::{Record, orphans, reserve};
use super::selection;
use super::session::{Environment, Event, Failure, Remaining, Report, Session, State};
use super::system::{System, supervise};
use super::teardown::Places;
use ix_cluster::Redactor;

type Test = Result<(), Box<dyn std::error::Error>>;

#[derive(Default)]
struct Fake<'a> {
    calls: Option<&'a RefCell<Vec<&'static str>>>,
    fail: Option<(&'static str, Failure)>,
    panic: Option<&'static str>,
}

impl Fake<'_> {
    fn call(&mut self, name: &'static str) -> Result<(), Failure> {
        if let Some(calls) = self.calls {
            calls.borrow_mut().push(name);
        }
        assert!(self.panic != Some(name), "injected panic");
        match self.fail {
            Some((stage, failure)) if stage == name => Err(failure),
            _ => Ok(()),
        }
    }
}

impl Environment for Fake<'_> {
    fn create(&mut self) -> Result<(), Failure> {
        self.call("create")
    }
    fn deploy(&mut self) -> Result<(), Failure> {
        self.call("deploy")
    }
    fn run(&mut self) -> Result<(), Failure> {
        self.call("run")
    }
    fn collect(&mut self) -> Result<(), Failure> {
        self.call("collect")
    }
    fn delete(&mut self) -> Result<(), Remaining> {
        self.call("delete")
            .map_err(|_| Remaining::HostData(PathBuf::from("/data")))
    }
}

#[trace("FR-185-AC-1")]
#[test]
fn success_passes_the_states_and_deletes_once() {
    let calls = RefCell::new(Vec::new());
    let mut states = Vec::new();
    let fake = Fake {
        calls: Some(&calls),
        ..Fake::default()
    };
    let report = Session::new(fake, false, |event| {
        if let Event::Entered(state) = event {
            states.push(state);
        }
    })
    .drive();
    assert_eq!(report.failure, None);
    assert_eq!(*calls.borrow(), ["create", "deploy", "run", "delete"]);
    assert_eq!(
        states,
        [
            State::Reserved,
            State::Creating,
            State::Deploying,
            State::Running,
            State::Deleting,
            State::Deleted
        ]
    );
}

#[trace("FR-185-AC-2")]
#[test]
fn every_failure_collects_and_deletes_once() {
    for stage in ["create", "deploy", "run"] {
        for failure in [Failure::Exited(7), Failure::TimedOut, Failure::Interrupted] {
            let calls = RefCell::new(Vec::new());
            let fake = Fake {
                calls: Some(&calls),
                fail: Some((stage, failure)),
                panic: None,
            };
            let report = Session::new(fake, false, |_| {}).drive();
            assert_eq!(report.end, State::Deleted);
            assert_eq!(report.failure.map(|(_, failure)| failure), Some(failure));
            assert_eq!(calls.borrow().iter().filter(|c| **c == "delete").count(), 1);
            assert!(calls.borrow().contains(&"collect"));
        }
    }
}

#[trace("FR-185-AC-2")]
#[test]
fn a_panic_in_a_stage_still_deletes() {
    let calls = RefCell::new(Vec::new());
    let fake = Fake {
        calls: Some(&calls),
        fail: None,
        panic: Some("deploy"),
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        Session::new(fake, false, |_| {}).drive()
    }));
    assert!(outcome.is_err());
    assert_eq!(*calls.borrow(), ["create", "deploy", "delete"]);
}

#[trace("FR-185-AC-3")]
#[test]
fn keep_retains_and_a_failed_deletion_is_a_leftover() {
    let calls = RefCell::new(Vec::new());
    let fake = Fake {
        calls: Some(&calls),
        ..Fake::default()
    };
    let report = Session::new(fake, true, |_| {}).drive();
    assert_eq!(report.end, State::Retained);
    assert!(!calls.borrow().contains(&"delete"));

    let fake = Fake {
        fail: Some(("delete", Failure::Unavailable)),
        ..Fake::default()
    };
    let mut remaining = Vec::new();
    let report = Session::new(fake, false, |event| {
        if let Event::Remaining(reason) = event {
            remaining.push(reason.to_string());
        }
    })
    .drive();
    assert_eq!(report.end, State::Leftover);
    assert_eq!(report.exit_code(), 1);
    assert_eq!(remaining, ["host data remains in /data"]);
}

#[trace("FR-185-AC-2")]
#[test]
fn the_run_exits_with_the_status_of_its_failure() {
    for (failure, code) in [
        (None, 0),
        (Some(Failure::Exited(7)), 7),
        (Some(Failure::TimedOut), 124),
        (Some(Failure::Interrupted), 130),
    ] {
        let report = Report {
            end: State::Deleted,
            failure: failure.map(|failure| (State::Running, failure)),
        };
        assert_eq!(report.exit_code(), code);
    }
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

#[cfg(unix)]
#[trace("FR-185-AC-2")]
#[test]
fn a_child_returns_its_status_and_gets_no_input() {
    assert_eq!(supervise(shell("exit 0"), None, &|| false), Ok(()));
    assert_eq!(
        supervise(shell("exit 7"), None, &|| false),
        Err(Failure::Exited(7))
    );
    assert_eq!(supervise(shell("! read line"), None, &|| false), Ok(()));
    assert_eq!(
        supervise(Command::new("/nonexistent/program"), None, &|| false),
        Err(Failure::Unavailable)
    );
}

/// A descendant that ignores the first signal must also end.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[trace("FR-185-AC-2")]
#[test]
fn a_time_limit_and_an_interrupt_end_every_descendant() -> Test {
    let root = tempfile::tempdir()?;
    for expected in [Failure::TimedOut, Failure::Interrupted] {
        let beat = root.path().join(format!("{expected:?}"));
        let beats = || std::fs::metadata(&beat).map_or(0, |file| file.len());
        let mut command =
            shell("(trap '' TERM; while :; do echo x >> \"$BEAT\"; sleep 0.05; done) & wait");
        command.env("BEAT", &beat);
        let polls = Cell::new(0);
        let interrupted = || {
            polls.set(polls.get() + 1);
            expected == Failure::Interrupted && beats() > 0
        };
        let deadline = (expected == Failure::TimedOut)
            .then(|| Instant::now().checked_add(Duration::from_secs(1)))
            .flatten();
        assert_eq!(supervise(command, deadline, &interrupted), Err(expected));
        assert!(polls.get() > 1);
        let stopped = beats();
        assert!(stopped > 0, "the descendant did not start");
        thread::sleep(Duration::from_millis(500));
        assert_eq!(beats(), stopped, "a descendant still runs");
    }
    Ok(())
}

#[trace("FR-185-AC-8", "FR-216-AC-6")]
#[test]
fn every_child_reads_the_selected_configuration_and_no_everyday_data() -> Test {
    let root = tempfile::tempdir()?;
    let claim = reserve(root.path(), record("ix-e2e-child"))?;
    let kubeconfig = claim.kubeconfig().into_os_string();
    let selected = root.path().join("selected");
    let interrupts = SystemExecutor::new(Cancellation::default());
    let roots = |flag: Option<&OsStr>| {
        ConfigRoots::resolve(root.path(), flag, true, &|name: &str| {
            (name == "HOME").then(|| OsString::from("/home/operator"))
        })
    };
    let ports = HostPorts::resolve(Some("8080"), Some("8443"))?;
    let by_default = selection(&claim, &roots(None)?, ports, "/bin".into());
    assert!(by_default.iter().all(|(name, _)| *name != "IX_CONFIG_ROOT"));
    let system = System {
        variables: selection(
            &claim,
            &roots(Some(selected.as_os_str()))?,
            ports,
            "/bin:/tools/kind".into(),
        ),
        claim,
        places: Places {
            locks: root.path(),
            data: root.path(),
        },
        ix: PathBuf::from("/bin/ix"),
        options: vec!["--no-project-config"],
        skip_auth: true,
        profile: "agent-ix/stack:development".to_owned(),
        command: Vec::new(),
        deadline: None,
        interrupts: &interrupts,
        reader: &interrupts,
        logs: root.path().to_owned(),
    };
    let stage = system.init();
    let arguments: Vec<_> = stage.get_args().collect();
    assert_eq!(
        arguments,
        ["--no-project-config", "local", "init", "--skip-auth"]
    );
    for command in [stage, system.child(OsStr::new("true"))] {
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.map(OsStr::to_owned))
        };
        for (name, expected) in [
            ("IX_CONFIG_ROOT", selected.as_os_str()),
            ("PATH", OsStr::new("/bin:/tools/kind")),
            ("KUBECONFIG", &kubeconfig),
            ("DOCKER_HOST", OsStr::new("unix:///run/docker.sock")),
            ("IX_KIND_CLUSTER_NAME", OsStr::new("ix-e2e-child")),
            ("IX_KUBE_CONTEXT", OsStr::new("kind-ix-e2e-child")),
            ("IX_CLUSTER_HTTP_URL", OsStr::new("http://127.0.0.1:8080")),
            ("IX_CLUSTER_HTTPS_URL", OsStr::new("https://127.0.0.1:8443")),
        ] {
            assert_eq!(value(name), Some(Some(expected.to_owned())), "{name}");
        }
        for name in [
            "IX_VAULT_KEYS_DIR",
            "IX_PAPERCLIP_DATA_DIR",
            "IX_PAPERCLIP_DB_DIR",
            "IX_AGE_VAULT_DATA_DIR",
            "DOCKER_CONTEXT",
        ] {
            assert_eq!(value(name), Some(None), "{name}");
        }
    }
    Ok(())
}

fn record(name: &str) -> Record {
    Record {
        name: name.to_owned(),
        endpoint: "unix:///run/docker.sock".to_owned(),
        daemon: "daemon".to_owned(),
        node_image: None,
    }
}

#[trace("FR-185-AC-4")]
#[test]
fn cleanup_selects_only_free_records_of_this_command() -> std::io::Result<()> {
    let root = tempfile::tempdir()?;
    let held = reserve(root.path(), record("ix-e2e-held"))?;
    drop(reserve(root.path(), record("ix-e2e-dead"))?);
    drop(reserve(root.path(), record("platform"))?);
    let names: Vec<_> = orphans(root.path())?
        .into_iter()
        .map(|claim| claim.record.name)
        .collect();
    assert_eq!(names, ["ix-e2e-dead"]);
    drop(held);
    Ok(())
}

/// The answers of `kubectl` for a cluster with one Secret and three pods.
struct Pods {
    kubeconfig: OsString,
    /// Whether the Secrets can be read.
    secrets: bool,
}

impl Executor for Pods {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        assert!(matches!(request.program, Program::Kubectl));
        assert_eq!(request.kubeconfig, Some(self.kubeconfig.as_os_str()));
        let args = request
            .args
            .iter()
            .filter_map(|arg| arg.to_str())
            .filter(|arg| !arg.starts_with("--"))
            .collect::<Vec<_>>();
        // "aHVudGVyMjI=" is the base64 form of "hunter22".
        let stdout = match *args.as_slice() {
            ["get", "secrets", "-A", "-o", "json"] if self.secrets => {
                r#"{"items":[{"data":{"k":"aHVudGVyMjI="}}]}"#
            }
            ["get", "pods", "-A", "-o", "wide"] => {
                "auth identity-0 0/1 CrashLoopBackOff\napps web-0 1/1 Running\n"
            }
            ["get", "pods", "-A", "-o", _] => "auth identity-0\napps starting-0\napps web-0\n",
            ["logs", "-n", "auth", "identity-0"] => {
                "login failed for hunter22 (aHVudGVyMjI=)\nPASSWORD=other\nretrying\n"
            }
            ["logs", "-n", "apps", "web-0"] => "GET /?key=hunter22 200\n",
            _ => {
                return Ok(CommandResult {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
        };
        Ok(CommandResult {
            code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, Error> {
        Err(Error::new(ErrorCode::Unavailable, "not used"))
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, Error> {
        Err(Error::new(ErrorCode::Unavailable, "not used"))
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        Ok(())
    }
}

#[trace("FR-185-AC-5")]
#[test]
fn every_readable_pod_log_is_saved_without_a_secret() -> Test {
    let root = tempfile::tempdir()?;
    for secrets in [true, false] {
        let claim = reserve(root.path(), record(&format!("ix-e2e-{secrets}")))?;
        let pods = Pods {
            kubeconfig: claim.kubeconfig().into_os_string(),
            secrets,
        };
        let logs = root.path().join(format!("logs-{secrets}"));
        let mut system = System {
            variables: Vec::new(),
            claim,
            places: Places {
                locks: root.path(),
                data: root.path(),
            },
            ix: PathBuf::from("/bin/ix"),
            options: Vec::new(),
            skip_auth: false,
            profile: "agent-ix/stack:development".to_owned(),
            command: Vec::new(),
            deadline: None,
            interrupts: &pods,
            reader: &pods,
            logs: logs.clone(),
        };
        if !secrets {
            assert_eq!(system.collect(), Err(Failure::Unavailable));
            assert!(!logs.exists());
            continue;
        }
        assert_eq!(system.collect(), Ok(()));
        let mut saved = std::fs::read_dir(&logs)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        saved.sort();
        // The log of `starting-0` cannot be read, and the pod after it is still saved.
        assert_eq!(saved, ["apps_web-0.log", "auth_identity-0.log", "pods.txt"]);
        let text = |name: &str| std::fs::read_to_string(logs.join(name));
        assert!(text("pods.txt")?.contains("identity-0 0/1 CrashLoopBackOff"));
        assert!(text("auth_identity-0.log")?.contains("login failed for [redacted]"));
        assert!(text("auth_identity-0.log")?.contains("retrying"));
        assert!(text("apps_web-0.log")?.contains("GET /?key="));
        for name in &saved {
            for secret in ["hunter22", "aHVudGVyMjI", "other"] {
                assert!(!text(name)?.contains(secret), "{secret} remains in {name}");
            }
        }
    }
    Ok(())
}

#[trace("FR-185-AC-5")]
#[test]
fn saved_text_holds_no_secret() -> Result<(), Box<dyn std::error::Error>> {
    // "aHVudGVyMjI=" is the base64 form of "hunter22".
    let listing = br#"{"items":[{"data":{"k":"aHVudGVyMjI="}}]}"#;
    let redactor = Redactor::from_secrets(listing).ok_or("a valid listing")?;
    let clean =
        redactor.clean("got hunter22 aHVudGVyMjI=\nPASSWORD=abc\nAuthorization: Bearer xyz");
    for secret in ["hunter22", "aHVudGVyMjI=", "abc", "xyz"] {
        assert!(!clean.contains(secret), "{secret} remains");
    }
    Ok(())
}

#[trace("FR-185-AC-5")]
#[test]
fn saved_text_holds_no_short_or_escaped_secret() -> Result<(), Box<dyn std::error::Error>> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let value = "p@ss word/\"quoted\"+<é😀>";
    let listing = serde_json::json!({"items": [{"data": {
        "short": STANDARD.encode("q7"),
        "short_unicode": STANDARD.encode("éø"),
        "long": STANDARD.encode(value),
        "block": STANDARD.encode("{\nfirst-line-of-key\n}"),
    }}]});
    let redactor =
        Redactor::from_secrets(listing.to_string().as_bytes()).ok_or("a valid listing")?;
    for written in [
        // JSON, plain and with every escape that an encoder may add.
        r#"{"v":"p@ss word/\"quoted\"+<é😀>"}"#,
        r#"{"v":"p@ss word\/\"quoted\"+\u003c\u00e9\ud83d\ude00\u003e"}"#,
        // Percent encoding in either case, and the form that writes a space as `+`.
        "v=p%40ss%20word%2F%22quoted%22%2B%3C%C3%A9%F0%9F%98%80%3E&n=1",
        "v=p%40ss+word%2f%22quoted%22%2b%3c%c3%a9%f0%9f%98%80%3e&n=1",
    ] {
        let clean = redactor.clean(written);
        assert!(
            clean.contains("[redacted]") && !clean.contains("quoted") && !clean.contains("word"),
            "{clean}"
        );
    }
    assert_eq!(
        redactor.clean("pin q7, id=q7; seq77 xq7 {} first-line-of-key"),
        "pin [redacted], id=[redacted]; seq77 xq7 {} [redacted]\n"
    );
    assert_eq!(
        redactor.clean("word éø_ end éø! start ñéø tail éø界 token q7_secret"),
        "word [redacted]_ end [redacted]! start ñéø tail éø界 token [redacted]_secret\n"
    );
    for written in [r"written \u00e9\u00f8_", "written %C3%A9%C3%B8_"] {
        assert_eq!(redactor.clean(written), "written [redacted]_\n");
    }
    Ok(())
}

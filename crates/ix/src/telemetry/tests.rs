// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

#![allow(clippy::expect_used)]

mod credential_fault;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use ix_config::{CORE, ConfigRoots, ConfigStore};
use ix_telemetry::{ExportError, Exporter, Operation, OperationEvent};
use ix_trace_rs::trace;
use serde_json::Value;

use super::{
    DELIVERY_BUDGET, Factory, InjectedExporter, Telemetry, Window, discover_consent, local,
};
use crate::dispatch::BaseDistribution;
use crate::{Terminal, execute_with_telemetry};

const YES: &str = "telemetry: { enabled: true }\n";
const NO: &str = "telemetry: { enabled: false }\n";

fn protected_tempdir() -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

fn seed(path: &Path, value: &str) -> io::Result<()> {
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(value.as_bytes())
}

/// Stores consent in `root` as `ix config set` does.
fn confirm(root: &Path) -> io::Result<()> {
    let roots = ConfigRoots::resolve(root, Some(root.as_os_str()), true, &|_: &str| {
        None::<OsString>
    })
    .map_err(io::Error::other)?;
    ConfigStore::new(roots, &[CORE])
        .and_then(|store| store.set("core", "telemetry.enabled", "true"))
        .map(drop)
        .map_err(io::Error::other)
}

struct Record(Arc<Mutex<Vec<Value>>>, Result<(), ExportError>);

impl Exporter for Record {
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError> {
        self.0
            .lock()
            .expect("record lock")
            .push(serde_json::to_value(event).expect("event JSON"));
        self.1
    }
}

fn native(
    words: &[&str],
    environment: &dyn ix_config::Environment,
    factory: Factory,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let args = ["ix", "--diagnostics-format=json"]
        .into_iter()
        .chain(words.iter().copied())
        .map(OsString::from)
        .collect::<Vec<_>>();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exit = execute_with_telemetry(
        &args,
        &BaseDistribution::new(&args),
        &mut stdout,
        &mut stderr,
        &Terminal::piped(),
        &Telemetry {
            environment,
            factory,
        },
    );
    (exit, stdout, stderr)
}

#[test]
#[trace("FR-087-AC-1", "FR-087-AC-5", "FR-089-AC-1", "FR-204-AC-8")]
fn withdrawal_before_admission_discards_the_event() -> io::Result<()> {
    let temporary = protected_tempdir()?;
    let xdg = temporary.path().canonicalize()?;
    let file = xdg.join("ix/config.yaml");
    create_private_dir(&xdg.join("ix"))?;
    let environment =
        |name: &str| (name == "XDG_CONFIG_HOME").then(|| xdg.clone().into_os_string());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let unwritten = recorded.clone();
    let before = Telemetry {
        environment: &environment,
        factory: Factory::Injected(Arc::new(move |_| {
            Ok(Box::new(Record(unwritten.clone(), Ok(()))))
        })),
    };
    assert!(before.start(Operation::Config).is_none());
    seed(&file, YES)?;
    assert!(
        before.start(Operation::Config).is_none(),
        "an unconfirmed value"
    );
    for (replacement, mode) in [
        (None, 0o600),
        (Some(NO), 0o600),
        (Some(YES), 0o600),
        (None, 0o644),
    ] {
        confirm(&xdg.join("ix"))?;
        let operation = before.start(Operation::Config).expect("authorized");
        match replacement {
            // A readable file that others can open, or no file at all.
            None if mode == 0o644 => fs::set_permissions(&file, fs::Permissions::from_mode(mode))?,
            None => fs::remove_file(&file)?,
            Some(value) => seed(&file, value)?,
        }
        operation.finish(ExitCode::SUCCESS);
        assert!(recorded.lock().expect("record lock").is_empty());
    }

    let destination = recorded.clone();
    let withdraw = file.clone();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let after = Telemetry {
        environment: &environment,
        factory: Factory::Injected(Arc::new(move |_| {
            seed(&withdraw, NO).map_err(|_| ExportError::Unavailable)?;
            Ok(Box::new(Record(destination.clone(), Ok(()))))
        })),
    };
    after
        .start(Operation::MarketplaceIndex)
        .expect("authorized")
        .finish(ExitCode::SUCCESS);
    assert!(after.start(Operation::Config).is_none());

    let inherited = |name: &str| (name == "IX_TELEMETRY").then(|| "true".into());
    let rootless = Telemetry {
        environment: &inherited,
        factory: before.factory,
    };
    rootless
        .start(Operation::Secrets)
        .expect("root-independent authorization")
        .finish(ExitCode::SUCCESS);
    let delivered = recorded.lock().expect("record lock");
    let operations: Vec<_> = delivered
        .iter()
        .filter_map(|event| event.get("operation")?.as_str())
        .collect();
    assert_eq!(operations, ["marketplace_index", "secrets"]);
    assert!(!xdg.join("ix/telemetry").exists());
    Ok(())
}

#[test]
#[trace("FR-088-AC-1", "FR-089-AC-1")]
fn routes_map_to_their_registered_operations() {
    let command = crate::routes::command();
    let index = ["marketplace", "index", "in", "--output-dir", "out"];
    for (words, operation) in [
        (&["secrets", "age", "import"][..], Some(Operation::Secrets)),
        (
            &["marketplace", "add", "owner/repo"],
            Some(Operation::MarketplaceSources),
        ),
        (
            &["marketplace", "remove", "source"],
            Some(Operation::MarketplaceSources),
        ),
        (&index, Some(Operation::MarketplaceIndex)),
        (
            &["search", "--refresh"],
            Some(Operation::MarketplaceRefresh),
        ),
        (&["marketplace", "refresh", "--offline"], None),
        (&["update"], Some(Operation::Update)),
        (&["doctor"], Some(Operation::Doctor)),
        (&["local", "status"], Some(Operation::LocalCluster)),
    ] {
        let matches = command
            .clone()
            .try_get_matches_from(["ix"].iter().chain(words))
            .expect("built-in route");
        let selected = crate::dispatch::select(&command, &matches, || {
            unreachable!("a built-in route reads no module registry")
        })
        .unwrap_or_else(|_| unreachable!("a built-in route is selected"));
        assert_eq!(selected.telemetry_operation(), operation, "{words:?}");
    }
}

#[test]
#[trace("FR-089-AC-2", "FR-047-AC-6", "FR-051-AC-5")]
fn failed_export_preserves_the_final_diagnostic_and_command_streams() {
    let none = |_: &str| None;
    let enabled = |name: &str| (name == "IX_TELEMETRY").then(|| "true".into());
    for words in [
        &["marketplace", "list"][..],
        &["secrets", "which", "sentinel-undeclared"],
    ] {
        let baseline = native(words, &none, Factory::Local);
        let events = Arc::new(Mutex::new(Vec::new()));
        let attempted = events.clone();
        let failed = native(
            words,
            &enabled,
            Factory::Injected(Arc::new(move |_| {
                Ok(Box::new(Record(
                    attempted.clone(),
                    Err(ExportError::WriteFailed),
                )))
            })),
        );
        assert_eq!(failed, baseline);
        assert_eq!(events.lock().expect("record lock").len(), 1);
        let unavailable = native(
            words,
            &enabled,
            Factory::Injected(Arc::new(|_| Err(ExportError::Unavailable))),
        );
        assert_eq!(unavailable, baseline);
    }
}

#[test]
#[trace("FR-089-AC-5")]
fn deadline_is_one_monotonic_budget() {
    let started = Instant::now();
    let window = Window::opening_at(started);
    assert_eq!(window.remaining_at(started), DELIVERY_BUDGET);
    assert_eq!(
        window.remaining_at(started + Duration::from_millis(49)),
        Duration::from_millis(1)
    );
    assert_eq!(
        window.remaining_at(started + Duration::from_millis(50)),
        Duration::ZERO
    );
    assert_eq!(
        window.remaining_at(started + Duration::from_secs(1)),
        Duration::ZERO
    );
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("monotonic instant");
    assert_eq!(Window::opening_at(past).check(), Err(ExportError::Expired));
}

/// A window with ample time that expires after `checks` more steps begin.
fn expiring_after(checks: usize) -> Window {
    Window {
        checks: Some(Arc::new(AtomicUsize::new(checks))),
        ..ample_window()
    }
}

fn ample_window() -> Window {
    Window::until(Instant::now() + Duration::from_secs(10))
}

fn inherited_consent(name: &str) -> Option<OsString> {
    (name == "IX_TELEMETRY").then(|| "true".into())
}

#[test]
#[trace("FR-089-AC-5")]
fn expiry_before_export_admission_prevents_initialization_and_delivery() {
    // The window is checked before the consent read, the initialization and the export.
    for (checks, initialized, delivered) in [(0, 0, 0), (1, 0, 0), (2, 1, 0), (3, 1, 1)] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));
        let (attempted, recorded) = (attempts.clone(), events.clone());
        let telemetry = Telemetry {
            environment: &inherited_consent,
            factory: Factory::Injected(Arc::new(move |_| {
                attempted.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Record(recorded.clone(), Ok(()))))
            })),
        };
        let disposition = telemetry
            .start(Operation::Config)
            .expect("authorized")
            .finish_within(&expiring_after(checks), ExitCode::SUCCESS);
        assert_eq!(
            disposition, None,
            "the window expired after {checks} checks"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), initialized, "{checks}");
        assert_eq!(
            events.lock().expect("record lock").len(),
            delivered,
            "{checks}"
        );
    }
}

#[test]
#[trace("FR-089-AC-3", "FR-089-AC-5")]
fn expiry_before_publication_preserves_the_record() -> io::Result<()> {
    let directory = protected_tempdir()?;
    let root = directory.path().canonicalize()?.join("ix");
    let record = root.join("telemetry/operation.json");
    let event = |operation| {
        ix_telemetry::Measurement::start(operation, ix_telemetry::Consent::Enabled)
            .expect("consent")
            .finish(ix_cli_kit::Outcome::Ok)
            .admit(ix_telemetry::Consent::Enabled)
            .expect("admitted fixture")
    };
    let publish = |operation, window| {
        local::LocalExporter::new(root.clone(), window).export(&event(operation))
    };
    assert_eq!(
        publish(Operation::Config, expiring_after(0)),
        Err(ExportError::Expired)
    );
    assert!(!root.exists(), "an expired export opens no destination");

    publish(Operation::Config, ample_window()).expect("initial event");
    let previous = fs::read(&record)?;
    // The window is checked before the destination, the stage and the rename.
    for checks in 0..3 {
        assert_eq!(
            publish(Operation::Secrets, expiring_after(checks)),
            Err(ExportError::Expired)
        );
        assert_eq!(fs::read(&record)?, previous, "{checks}");
        assert!(!root.join("telemetry/operation.pending").exists());
    }
    publish(Operation::Secrets, expiring_after(3)).expect("live through publication");
    assert_ne!(fs::read(&record)?, previous);
    Ok(())
}

#[test]
#[trace("FR-089-AC-5", "FR-051-AC-5")]
fn reported_failure_returns_before_the_budget_is_spent() {
    let initialization: InjectedExporter = Arc::new(|_| Err(ExportError::Unavailable));
    let delivery: InjectedExporter = Arc::new(|_| {
        Ok(Box::new(Record(
            Arc::default(),
            Err(ExportError::WriteFailed),
        )))
    });
    for (factory, failure) in [
        (initialization, ExportError::Unavailable),
        (delivery, ExportError::WriteFailed),
    ] {
        let telemetry = Telemetry {
            environment: &inherited_consent,
            factory: Factory::Injected(factory),
        };
        let window = ample_window();
        let disposition = telemetry
            .start(Operation::Config)
            .expect("authorized")
            .finish_within(&window, ExitCode::SUCCESS);
        assert_eq!(disposition, Some(Err(failure)));
        assert!(!window.remaining_at(Instant::now()).is_zero());
    }
}

#[test]
#[trace("FR-087-AC-6")]
fn explicit_off_bypasses_root_and_late_file_consent_is_discarded() {
    use ix_telemetry::{Consent, Measurement};

    let disabled = |name: &str| {
        assert_eq!(name, "IX_TELEMETRY", "explicit off skips every root lookup");
        Some("false".into())
    };
    let telemetry = Telemetry {
        environment: &disabled,
        factory: Factory::Local,
    };
    assert!(telemetry.start(Operation::Config).is_none());

    let (complete, wait) = std::sync::mpsc::channel();
    let decision = discover_consent(move || {
        wait.recv()
            .expect("release the authority fixture after expiry");
        true
    });
    complete.send(()).expect("release stalled root inspection");
    assert_eq!(decision, Consent::Disabled);
    assert!(Measurement::start(Operation::Config, decision).is_none());
}

const WORKER_DRIVER: &str = "telemetry::tests::worker_driver";

struct PauseBeforePublish {
    sink: local::LocalExporter,
    marker: PathBuf,
}

impl Exporter for PauseBeforePublish {
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError> {
        self.sink.publish(event, || {
            pause(&self.marker);
            Ok(())
        })
    }
}

fn pause(marker: &Path) {
    UnixDatagram::unbound()
        .expect("fixture socket")
        .send_to(b"entered", marker)
        .expect("report worker entry");
    Barrier::new(2).wait();
}

#[test]
#[ignore = "subprocess fixture for bounded telemetry shutdown and staging"]
fn worker_driver() {
    let mode = std::env::var("IX_WORKER_TEST_MODE").expect("fixture mode");
    let mark = PathBuf::from(std::env::var_os("IX_WORKER_TEST_SOCKET").expect("fixture socket"));
    let root = PathBuf::from(std::env::var_os("IX_CONFIG_ROOT").expect("fixture root"));
    if mode == "crash" {
        let event = ix_telemetry::Measurement::start(
            Operation::MarketplaceSources,
            ix_telemetry::Consent::Enabled,
        )
        .expect("consent")
        .finish(ix_cli_kit::Outcome::Ok)
        .admit(ix_telemetry::Consent::Enabled)
        .expect("admitted fixture");
        let sink =
            local::LocalExporter::new(root, Window::until(Instant::now() + Duration::from_secs(5)));
        let _ = sink.publish(&event, || {
            pause(&mark);
            Ok(())
        });
        std::process::exit(255);
    }
    let failing = mode == "write";
    let create: InjectedExporter = Arc::new(move |window| {
        if !failing {
            pause(&mark);
        }
        Ok(Box::new(PauseBeforePublish {
            sink: local::LocalExporter::new(root.clone(), window),
            marker: mark.clone(),
        }))
    });
    let route: &[&str] = if failing {
        &["secrets", "which", "missing-test-id"]
    } else {
        &["marketplace", "list"]
    };
    let result = native(
        route,
        &crate::config::process_env,
        Factory::Injected(create),
    );
    assert_eq!(result, native(route, &|_: &str| None, Factory::Local));
    let status = ix_cli_kit::Outcome::ALL
        .iter()
        .find(|value| ExitCode::from(**value) == result.0)
        .expect("typed status");
    std::process::exit(i32::from(status.code()));
}

fn worker(root: &Path, socket: &Path, mode: &str) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .env_clear()
        .env("IX_WORKER_TEST_MODE", mode)
        .env("IX_WORKER_TEST_SOCKET", socket)
        .env("IX_CONFIG_ROOT", root)
        .env("IX_TELEMETRY", "true")
        .args(["--ignored", "--exact", WORKER_DRIVER, "--nocapture"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

fn await_barrier(socket: &UnixDatagram) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut message = [0; 7];
    assert_eq!(socket.recv(&mut message)?, message.len());
    assert_eq!(&message, b"entered");
    Ok(())
}

#[test]
#[trace("FR-089-AC-5", "FR-047-AC-6", "FR-051-AC-5")]
fn fixture_exits_while_its_interruptible_export_barrier_remains_held() -> io::Result<()> {
    let directory = protected_tempdir()?;
    let parent = directory.path().canonicalize()?;
    let root = parent.join("ix");
    let marker = parent.join("worker.sock");
    let socket = UnixDatagram::bind(&marker)?;
    for (mode, expected) in [("init", 0), ("write", 3)] {
        let mut child = worker(&root, &marker, mode)?.spawn()?;
        await_barrier(&socket)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                child.kill()?;
                let _ = child.wait()?;
                return Err(io::Error::other(
                    "CLI fixture remained live at its interruptible exporter barrier",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
        let output = child.wait_with_output()?;
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    }
    assert!(!root.join("telemetry/operation.json").exists());
    Ok(())
}

#[test]
#[trace("FR-089-AC-3", "FR-089-AC-6")]
fn interrupted_stage_is_private_bounded_and_never_replayed() -> io::Result<()> {
    let directory = protected_tempdir()?;
    let parent = directory.path().canonicalize()?;
    let root = parent.join("ix");
    let marker = parent.join("worker.sock");
    let socket = UnixDatagram::bind(&marker)?;
    let config = |name: &str| match name {
        "XDG_CONFIG_HOME" => Some(parent.clone().into_os_string()),
        "IX_TELEMETRY" => Some("true".into()),
        _ => None,
    };
    let telemetry = Telemetry {
        environment: &config,
        factory: Factory::Local,
    };
    telemetry
        .start(Operation::Secrets)
        .expect("authorized")
        .finish(ExitCode::SUCCESS);
    let record = root.join("telemetry/operation.json");
    let pending = root.join("telemetry/operation.pending");
    let previous = fs::read(&record)?;
    let mut child = worker(&root, &marker, "crash")?.spawn()?;
    await_barrier(&socket)?;
    child.kill()?;
    let _ = child.wait()?;
    let stage = fs::read(&pending)?;
    assert!(stage.len() <= 256);
    assert_eq!(fs::metadata(&pending)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(root.join("telemetry"))?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read(&record)?, previous);
    let disabled = Telemetry {
        environment: &|_: &str| None,
        factory: Factory::Local,
    };
    assert!(disabled.start(Operation::Config).is_none());
    assert_eq!(fs::read(&pending)?, stage);
    assert_eq!(fs::read(&record)?, previous);
    telemetry
        .start(Operation::Config)
        .expect("authorized")
        .finish(ExitCode::SUCCESS);
    assert!(!pending.exists());
    let event: Value = serde_json::from_slice(&fs::read(&record)?)?;
    assert_eq!(
        event.get("operation").and_then(Value::as_str),
        Some("config")
    );
    Ok(())
}

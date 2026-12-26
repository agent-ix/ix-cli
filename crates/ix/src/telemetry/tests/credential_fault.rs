// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::process::{Child, ExitStatus};
use std::rc::Rc;

use dbus::MethodErr;
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use ix_cli_kit::Outcome;
use serde_json::json;

use super::*;

const TOKEN: &str = "synthetic-credential-never-export";
const DETAIL: &str = "synthetic-dbus-detail-never-export";
const DRIVER: &str = "telemetry::tests::credential_fault::credential_driver";

struct SessionBus(Child);

struct CredentialRecording(Arc<Mutex<Vec<(Value, String)>>>, Result<(), ExportError>);

impl Exporter for CredentialRecording {
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError> {
        self.0.lock().expect("record lock").push((
            serde_json::to_value(event).expect("event JSON"),
            format!("{event:?}"),
        ));
        self.1
    }
}

impl Drop for SessionBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn new_bus() -> Result<(SessionBus, String, LocalConnection), Box<dyn std::error::Error>> {
    let mut bus = SessionBus(
        Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().expect("bus address pipe")).read_line(&mut address)?;
    let address = address.trim().to_owned();
    assert!(
        address.starts_with("unix:"),
        "isolated session bus must be local"
    );
    let service = LocalConnection::new_address(&address)?;
    service.request_name("org.freedesktop.secrets", false, false, true)?;
    Ok((bus, address, service))
}

fn serve_until_exit(
    mut child: Child,
    service: &LocalConnection,
) -> Result<ExitStatus, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(exit) = child.try_wait()? {
            return Ok(exit);
        }
        if Instant::now() >= deadline {
            child.kill()?;
            let _ = child.wait()?;
            return Err(io::Error::other("native credential fixture did not complete").into());
        }
        service.process(Duration::from_millis(10))?;
    }
}

#[test]
#[ignore = "subprocess fixture using the real native keyring adapter"]
fn credential_driver() {
    let format = std::env::var("IX_FIXTURE_FORMAT").expect("fixture diagnostics format");
    let mode = std::env::var("IX_FIXTURE_MODE").expect("fixture mode");
    let capture = PathBuf::from(std::env::var_os("IX_FIXTURE_CAPTURE").expect("fixture capture"));
    let events = Arc::new(Mutex::new(Vec::new()));
    let recorded = events.clone();
    let factory = if mode == "local" {
        Factory::Local
    } else {
        Factory::Injected(Arc::new(move |_| {
            let status = if mode == "failed" {
                Err(ExportError::WriteFailed)
            } else {
                Ok(())
            };
            Ok(Box::new(CredentialRecording(recorded.clone(), status)))
        }))
    };
    let args = [
        "ix",
        "secrets",
        "which",
        "core.github-token",
        "--diagnostics-format",
        &format,
    ]
    .map(OsString::from);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit = execute_with_telemetry(
        &args,
        &BaseDistribution::new(&args),
        &mut stdout,
        &mut stderr,
        &Terminal::piped(),
        &Telemetry {
            environment: &crate::config::process_env,
            factory,
        },
    );
    let observations = events.lock().expect("observations");
    let status = Outcome::ALL
        .iter()
        .find(|value| ExitCode::from(**value) == exit)
        .expect("typed exit")
        .code();
    let report = json!({
        "status": status,
        "stdout": String::from_utf8(stdout).expect("command UTF-8"),
        "stderr": String::from_utf8(stderr).expect("diagnostic UTF-8"),
        "events": observations.iter().map(|(wire, _)| wire).collect::<Vec<_>>(),
        "event_debug": observations.iter().map(|(_, debug)| debug).collect::<Vec<_>>(),
    });
    fs::write(capture, serde_json::to_vec(&report).expect("fixture JSON"))
        .expect("write fixture capture");
    std::process::exit(i32::from(status));
}

#[test]
#[trace("FR-078-AC-6", "FR-090-AC-1")]
fn native_credential_failure_redacts_before_reporting_and_export()
-> Result<(), Box<dyn std::error::Error>> {
    let (_bus, address, service) = new_bus()?;
    let temporary = protected_tempdir()?;
    let root = temporary.path().canonicalize()?;
    let consent = root.join("ix/config.yaml");
    let local = root.join("ix/telemetry/operation.json");
    let capture = root.join("capture.json");
    create_private_dir(&root.join("ix"))?;
    let calls = Rc::new(Cell::new(0));
    let observed = calls.clone();
    let revoke = Rc::new(Cell::new(false));
    let withdraw = revoke.clone();
    let consent_for_reply = consent.clone();
    let mut rule = MatchRule::new_method_call();
    rule.member = Some("OpenSession".into());
    service.start_receive(
        rule,
        Box::new(move |message, conn| {
            observed.set(observed.get() + 1);
            if withdraw.get() {
                seed(&consent_for_reply, NO).expect("withdraw consent before backend replies");
            }
            let payload = format!("{DETAIL}: value={TOKEN}");
            let error = MethodErr::failed(&payload).to_message(&message);
            let body: String = error.read1().expect("raw backend error body");
            assert_eq!(body, payload);
            conn.send(error).expect("return tainted backend failure");
            true
        }),
    );

    for format in ["human", "json"] {
        let mut baseline = None;
        for mode in ["disabled", "recorded", "revoked", "failed", "local"] {
            revoke.set(mode == "revoked");
            if mode == "disabled" {
                seed(&consent, NO)?;
            } else {
                confirm(&root.join("ix"))?;
            }
            calls.set(0);
            let child = Command::new(std::env::current_exe()?)
                .env_clear()
                .env("DBUS_SESSION_BUS_ADDRESS", &address)
                .env("IX_SECRETS_BACKEND", "keyring")
                .env("IX_CONFIG_ROOT", &root)
                .env("XDG_CONFIG_HOME", &root)
                .env("IX_FIXTURE_FORMAT", format)
                .env("IX_FIXTURE_MODE", mode)
                .env("IX_FIXTURE_CAPTURE", &capture)
                .args(["--ignored", "--exact", DRIVER, "--nocapture"])
                .stdout(Stdio::null())
                .spawn()?;
            let exit = serve_until_exit(child, &service)?;
            assert_eq!(calls.get(), 1, "{format} {mode}");
            assert_eq!(exit.code(), Some(i32::from(Outcome::Refused.code())));
            let report = fs::read_to_string(&capture)?;
            assert!(!report.contains(TOKEN));
            assert!(!report.contains(DETAIL));
            let report: Value = serde_json::from_str(&report)?;
            let stdout = report
                .get("stdout")
                .and_then(Value::as_str)
                .expect("captured stdout");
            let stderr = report
                .get("stderr")
                .and_then(Value::as_str)
                .expect("captured stderr");
            assert_eq!(stdout, "");
            assert!(stderr.contains("keyring is unavailable"), "{stderr}");
            if format == "json" {
                assert!(stderr.contains("secret_keyring_unavailable"));
            }
            if let Some(expected) = &baseline {
                assert_eq!(stderr, expected, "{format} {mode}");
            } else {
                baseline = Some(stderr.to_owned());
            }
            let events = report
                .get("events")
                .and_then(Value::as_array)
                .expect("recorded events");
            if matches!(mode, "recorded" | "failed") {
                assert_eq!(events.len(), 1);
                assert_failure_event(events.first().expect("one typed event"));
            } else {
                assert_eq!(events.as_slice(), &[] as &[Value]);
            }
            if mode == "local" {
                let event = fs::read_to_string(&local)?;
                assert!(!event.contains(TOKEN) && !event.contains(DETAIL));
                assert_failure_event(&serde_json::from_str(&event)?);
                fs::remove_file(&local)?;
            } else {
                assert!(!local.exists());
            }
        }
    }
    Ok(())
}

fn assert_failure_event(event: &Value) {
    assert_eq!(
        event.get("operation").and_then(Value::as_str),
        Some("secrets")
    );
    assert_eq!(
        event.get("outcome").and_then(Value::as_str),
        Some("refused")
    );
}

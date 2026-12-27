// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic module executable for the assembled-host tests (IT-002).
//!
//! Without arguments it serves one structured exchange and takes its scenario
//! from the first element of the invocation's argv. With arguments it acts as a
//! passthrough executable. `name=path` supplies a scenario with a scratch file.

use std::error::Error;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

use ix_module::protocol::{
    BrokerReply, BrokerRequest, CallId, Diagnostic, DiagnosticSeverity, Empty, Frame, HostFrame,
    HostMessage, Invocation, JsonObject, JsonPayload, ModuleMessage, Operation, OperationName,
    Progress, RequestId, TerminalReport, read_frame, write_frame,
};
use serde_json::json;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Ends a scenario whose host failed to stop it.
const ABANDONED: Duration = Duration::from_secs(20);

pub(crate) fn run() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let program = env::args_os().next().unwrap_or_default();
    if matches!(
        Path::new(&program)
            .file_name()
            .and_then(|part| part.to_str()),
        Some("kubectl" | "helm" | "docker")
    ) {
        if let Some(home) = env::var_os("HOME") {
            let _ = fs::write(
                Path::new(&home).join("broker-effect"),
                program.as_encoded_bytes(),
            );
        }
        return ExitCode::FAILURE;
    }
    let result = if Path::new(&program).ends_with("xdg-open") {
        browse(&args)
    } else if args.is_empty() {
        structured()
    } else {
        passthrough(&args)
    };
    result.unwrap_or_else(|error| {
        eprintln!("fixture failed: {error}");
        ExitCode::from(70)
    })
}

fn passthrough(args: &[std::ffi::OsString]) -> Result<ExitCode> {
    let text = |index: usize| args.get(index).and_then(|arg| arg.to_str());
    let path = || {
        args.get(1)
            .map(Path::new)
            .ok_or("a scratch path is required")
    };
    match text(0) {
        Some("exit") => Ok(ExitCode::from(
            text(1).ok_or("a status is required")?.parse::<u8>()?,
        )),
        Some("abort") => process::abort(),
        Some("hold") => {
            abandon();
            Ok(ExitCode::SUCCESS)
        }
        Some("await-signal") => {
            let received = ignore_termination()?;
            mark(path()?, &process::id().to_string())?;
            wait_until(|| received.load(Ordering::SeqCst));
            Ok(ExitCode::from(7))
        }
        Some("relay") => relay(),
        Some("count-signals") => count_signals(path()?),
        Some("ignore-signal") => {
            let _received = ignore_termination()?;
            mark(path()?, &process::id().to_string())?;
            abandon();
            Ok(ExitCode::SUCCESS)
        }
        _ => record(args),
    }
}

/// Record the opened page in the home directory, then fail as a broken browser does.
fn browse(args: &[std::ffi::OsString]) -> Result<ExitCode> {
    let home = env::var_os("HOME").ok_or("a home directory is required")?;
    let page = args.first().ok_or("a page is required")?;
    let mut opened = fs::File::options()
        .create(true)
        .append(true)
        .open(Path::new(&home).join("opened"))?;
    writeln!(opened, "{}", page.display())?;
    Ok(ExitCode::from(3))
}

/// Write the working directory and then standard input to standard output.
fn relay() -> Result<ExitCode> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", env::current_dir()?.display())?;
    io::copy(&mut io::stdin().lock(), &mut stdout)?;
    Ok(ExitCode::SUCCESS)
}

/// Report this process's group, then count interrupts until termination.
fn count_signals(path: &Path) -> Result<ExitCode> {
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    let terminated = ignore_termination()?;
    mark(path, &nix::unistd::getpgrp().to_string())?;
    let mut interrupts = 0;
    let started = Instant::now();
    while !terminated.load(Ordering::SeqCst) && started.elapsed() < ABANDONED {
        if interrupted.swap(false, Ordering::SeqCst) {
            interrupts += 1;
            mark(&path.with_extension("interrupted"), "")?;
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(ExitCode::from(40 + interrupts))
}

/// Write the native arguments and environment names after `record <path>`.
fn record(args: &[std::ffi::OsString]) -> Result<ExitCode> {
    let [_, path, rest @ ..] = args else {
        return Err("an unknown scenario was requested".into());
    };
    let mut bytes = Vec::new();
    for arg in rest {
        bytes.extend_from_slice(arg.as_encoded_bytes());
        bytes.push(0);
    }
    bytes.push(b'\n');
    for (name, _) in env::vars_os() {
        bytes.extend_from_slice(name.as_encoded_bytes());
        bytes.push(0);
    }
    fs::write(path, bytes)?;
    Ok(ExitCode::SUCCESS)
}

struct Module<R> {
    request: RequestId,
    input: R,
    calls: u32,
}

impl<R: BufRead> Module<R> {
    fn send(&self, message: ModuleMessage) -> Result<()> {
        write_frame(
            &mut io::stdout().lock(),
            &Frame::v1(self.request.clone(), message),
        )?;
        Ok(())
    }

    fn ready(&self) -> Result<()> {
        self.send(ModuleMessage::Ready(Empty {}))
    }

    fn progress(&self, message: &str) -> Result<()> {
        self.send(ModuleMessage::Progress(Progress {
            message: message.to_owned(),
        }))
    }

    fn finish(&self, report: TerminalReport) -> Result<()> {
        self.send(ModuleMessage::Terminal(report))
    }

    fn ok(&self, payload: &str) -> Result<()> {
        self.finish(TerminalReport::Ok {
            payload: JsonPayload::try_parse(payload)?,
        })
    }

    fn next(&mut self) -> Result<Option<HostMessage>> {
        let frame: Option<HostFrame> = read_frame(&mut self.input)?;
        Ok(frame.map(Frame::into_message))
    }

    fn request(&mut self, name: &str, version: u32, parameters: &serde_json::Value) -> Result<()> {
        self.calls += 1;
        self.send(ModuleMessage::BrokerRequest(BrokerRequest {
            call_id: CallId::new(self.calls.try_into()?),
            operation: Operation {
                name: OperationName::try_new(name)?,
                version: version.try_into()?,
            },
            parameters: JsonObject::try_encode(parameters)?,
        }))
    }

    fn reply(&mut self) -> Result<serde_json::Value> {
        match self.next()? {
            Some(HostMessage::BrokerReply(response)) => Ok(match response.reply {
                BrokerReply::Ok(result) => serde_json::to_value(result.result)?,
                BrokerReply::Error(denial) => serde_json::to_value(denial.code)?,
            }),
            other => Err(format!("expected a broker reply, received {other:?}").into()),
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "each arm is one independent transcript"
)]
fn structured() -> Result<ExitCode> {
    let mut input = io::stdin().lock();
    let frame: HostFrame = read_frame(&mut input)?.ok_or("no invocation")?;
    let request = frame.request_id().clone();
    let HostMessage::Invoke(invocation) = frame.into_message() else {
        return Err("the first frame was not an invocation".into());
    };
    let mut module = Module {
        request,
        input,
        calls: 0,
    };
    let scenario = invocation.argv().first().map_or("", String::as_str);
    let (scenario, path) = scenario.split_once('=').unwrap_or((scenario, ""));
    let path = Path::new(path);
    match scenario {
        "ok" => {
            module.ready()?;
            // The spelling of these numbers must survive the host.
            module.ok(r#"{"exact": 1.50, "large": 12345678901234567890123}"#)?;
        }
        "partial" => {
            module.ready()?;
            module.finish(TerminalReport::Partial {
                payload: JsonPayload::try_parse("null")?,
            })?;
        }
        "refused" | "invalid" | "internal" => {
            module.ready()?;
            let message = format!("fixture {scenario}\u{1b}[31m");
            module.finish(match scenario {
                "refused" => TerminalReport::Refused { message },
                "invalid" => TerminalReport::Invalid { message },
                _ => TerminalReport::Internal { message },
            })?;
        }
        "pid" => {
            mark(path, &process::id().to_string())?;
            module.ready()?;
            module.ok("{}")?;
        }
        "gate" => {
            module.ready()?;
            module.progress("waiting for the gate")?;
            module.send(ModuleMessage::Diagnostic(Diagnostic {
                severity: DiagnosticSeverity::Warning,
                message: "gate is closed".to_owned(),
            }))?;
            wait_until(|| path.exists());
            module.ok("\"open\"")?;
        }
        "premature" => module.progress("before readiness")?,
        "malformed" => {
            module.ready()?;
            println!("{{\"protocol_version\":1");
            abandon();
        }
        "oversized" => {
            module.ready()?;
            println!("{{\"padding\":\"{}\"}}", "x".repeat(70_000));
            abandon();
        }
        "silent" => abandon(),
        "hang" => {
            mark(path, &process::id().to_string())?;
            module.ready()?;
            module.ok("{}")?;
            abandon();
        }
        "unclean" => {
            module.ready()?;
            module.ok("{}")?;
            return Ok(ExitCode::from(3));
        }
        "unfinished" => module.ready()?,
        "crash" => {
            module.ready()?;
            return Ok(ExitCode::from(9));
        }
        "blocked-diagnostic" => {
            let _received = ignore_termination()?;
            mark(path, &process::id().to_string())?;
            module.ready()?;
            module.send(ModuleMessage::Diagnostic(Diagnostic {
                severity: DiagnosticSeverity::Warning,
                message: "the operator pipe is full".to_owned(),
            }))?;
            abandon();
        }
        "flood" => {
            mark(path, &process::id().to_string())?;
            module.ready()?;
            // Each distinct message is a new line for a host that writes to a pipe.
            for line in 0..200 {
                module.progress(&format!("{line} {}", "x".repeat(4000)))?;
            }
            abandon();
        }
        "descendant" => {
            let child = process::Command::new(env::current_exe()?)
                .arg("hold")
                .stdin(process::Stdio::null())
                .spawn()?;
            mark(path, &child.id().to_string())?;
            module.ready()?;
            module.ok("{}")?;
        }
        "noisy" => {
            module.ready()?;
            eprintln!("first line");
            io::stderr().write_all("é".repeat(100_000).as_bytes())?;
            module.ok("{}")?;
        }
        "cancel" => {
            let _received = ignore_termination()?;
            module.ready()?;
            module.progress("ready to cancel")?;
            if matches!(module.next()?, Some(HostMessage::Cancel(_))) {
                mark(path, "cancelled")?;
            }
        }
        "ignore" => {
            let _received = ignore_termination()?;
            mark(path, &process::id().to_string())?;
            module.ready()?;
            module.progress("ready to cancel")?;
            abandon();
        }
        "signal-parent" => {
            module.ready()?;
            let parent = std::os::unix::process::parent_id().to_string();
            process::Command::new("/bin/kill")
                .args(["-TERM", &parent])
                .status()?;
            abandon();
        }
        "broker" => {
            module.ready()?;
            let mut replies = Vec::new();
            for _ in 0..2 {
                module.request("fixture.lookup", 1, &json!({"name": "alpha"}))?;
                replies.push(module.reply()?);
            }
            module.ok(&serde_json::Value::Array(replies).to_string())?;
        }
        "broker-other" | "broker-version" | "broker-parameters" => {
            module.ready()?;
            match scenario {
                "broker-other" => module.request("fixture.other", 1, &json!({"name": "alpha"}))?,
                "broker-version" => {
                    module.request("fixture.lookup", 2, &json!({"name": "alpha"}))?;
                }
                _ => module.request("fixture.lookup", 1, &json!({"name": "alpha", "url": "x"}))?,
            }
            let reply = module.reply()?;
            module.ok(&reply.to_string())?;
        }
        "window-operation" => {
            module.ready()?;
            // Empty parameters cannot describe a deployment. Observe the actual
            // broker decision before converting its refusal to a terminal report.
            module.request("ix.local.up", 1, &json!({}))?;
            let reply = module.reply()?;
            if reply == "capability_denied" {
                module.finish(TerminalReport::Refused {
                    message: reply.to_string(),
                })?;
            } else {
                module.ok(&reply.to_string())?;
            }
        }
        "broker-request" => {
            module.ready()?;
            module.request(&path.to_string_lossy(), 1, &json!({}))?;
            let reply = module.reply()?;
            module.ok(&reply.to_string())?;
        }
        "broker-denied" => {
            module.ready()?;
            module.request("fixture.lookup", 1, &json!({"name": "alpha"}))?;
            let reply = module.reply()?;
            let report = if reply == "capability_denied" {
                TerminalReport::Refused {
                    message: "the operation was denied".to_owned(),
                }
            } else {
                TerminalReport::Internal {
                    message: reply.to_string(),
                }
            };
            module.finish(report)?;
        }
        "broker-concurrent" => {
            module.ready()?;
            module.request("fixture.lookup", 1, &json!({"name": "alpha"}))?;
            module.progress("still supervised")?;
            let reply = module.reply()?;
            module.ok(&reply.to_string())?;
        }
        _ => {
            module.ready()?;
            module.ok(&echo(&invocation)?)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn echo(invocation: &Invocation) -> Result<String> {
    Ok(serde_json::to_string(&json!({
        "invocation": invocation,
        "process_arguments": env::args_os().count() - 1,
        "environment": env::vars_os()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
    }))?)
}

/// Publish a complete file in one step, so that a reader never sees part of it.
fn mark(path: &Path, text: &str) -> io::Result<()> {
    let staged = path.with_extension("staged");
    fs::write(&staged, text)?;
    fs::rename(staged, path)
}

fn ignore_termination() -> io::Result<Arc<AtomicBool>> {
    let received = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&received))?;
    Ok(received)
}

fn wait_until(ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() && started.elapsed() < ABANDONED {
        thread::sleep(Duration::from_millis(5));
    }
}

fn abandon() {
    wait_until(|| false);
}

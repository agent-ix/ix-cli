// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Supervision of one structured exchange.

use std::ffi::OsString;
use std::io::{self, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ix_module::protocol::{
    BrokerFailure, BrokerRequest, CANCEL_GRACE, CallId, Diagnostic, HostEvent, HostFrame,
    HostSession, Invocation, JsonObject, MAX_STDERR_BYTES, ModuleFrame, PROTOCOL_VERSION,
    ProcessEvent, Progress, ProtocolError, ProtocolErrorCode, ProtocolPhase, RequestId,
    TerminalReport, read_frame, write_frame,
};
use ix_trace_rs::implements;

use super::broker;
use super::error::ExecutionError;
use super::registry::{ModuleRegistry, ModuleRoute};
use super::supervise::{ChildScope, POLL, Supervised, Supervision};

/// Frames read ahead of the renderer. The pipe applies back pressure beyond it.
const PENDING_EVENTS: usize = 16;
/// Host frames waiting for a child that has stopped reading its input.
const PENDING_FRAMES: usize = 8;
/// Time allowed to flush the cancel frame before the tree is signalled.
const CANCEL_FLUSH: Duration = Duration::from_millis(100);

/// Untrusted display input from a structured child.
#[derive(Clone, Debug)]
pub enum ModuleEvent {
    /// A progress update, delivered as it arrives.
    Progress(Progress),
    /// A diagnostic, delivered as it arrives.
    Diagnostic(Diagnostic),
    /// Nothing arrived during one supervision interval. Refresh a live view.
    Idle,
    /// Text retained from the child's stderr, delivered once after the child stops.
    Stderr {
        /// Retained text with invalid UTF-8 replaced.
        text: String,
        /// Whether the child wrote more than the contract retains.
        truncated: bool,
    },
}

/// Result of an exchange that did not fail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StructuredOutcome {
    /// The completed exchange released its report.
    Report(TerminalReport),
    /// This signal cancelled the exchange, and the report was withheld.
    Cancelled(i32),
}

enum PipeEvent {
    Frame(Result<Option<ModuleFrame>, ProtocolError>),
    StderrEof,
    StderrFailed,
    InputClosed,
    InputFailed,
    Reply(CallId, Result<JsonObject, BrokerFailure>),
}

#[derive(Default)]
struct RetainedStderr {
    bytes: Vec<u8>,
    truncated: bool,
}

impl ModuleRoute<'_> {
    /// Run a structured route and release its report after a completed exchange.
    ///
    /// The child and its process group no longer run when this returns.
    ///
    /// # Errors
    ///
    /// Returns the authority's denial, a spawn or supervision failure, or the
    /// protocol failure for which the report was withheld.
    #[implements(
        "FR-047-AC-8",
        "FR-049-AC-10",
        "FR-049-AC-11",
        "FR-049-AC-12",
        "FR-049-AC-13",
        "FR-052-AC-4"
    )]
    pub fn run_structured(
        &self,
        registry: &ModuleRegistry<'_>,
        argv: Vec<String>,
        environment: Vec<(OsString, OsString)>,
        supervision: &Supervision,
        display: &mut dyn FnMut(ModuleEvent),
    ) -> Result<StructuredOutcome, ExecutionError> {
        if self.protocol() != Some(PROTOCOL_VERSION) {
            return Err(ExecutionError::Denied(BrokerFailure::StateInvalid));
        }
        let command_path = self.command_path();
        let request_id = RequestId::try_new(&format!("ix-{}", std::process::id()))
            .map_err(before_negotiation)?;
        let invocation =
            Invocation::try_new(command_path.clone(), argv).map_err(before_negotiation)?;
        // Check the frame limit before the child starts.
        let (_, probe) = HostSession::start(request_id.clone(), invocation.clone(), Instant::now());
        encode(&probe).map_err(|error| match error.code() {
            ProtocolErrorCode::FrameTooLarge => ExecutionError::InvocationTooLarge,
            _ => before_negotiation(error),
        })?;

        let (mut child, _artifact) = self.launch(|entrypoint| {
            let mut command = Command::new(entrypoint);
            command
                .env_clear()
                .envs(environment)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            Supervised::spawn(command, ChildScope::Owned)
        })?;
        let (session, invoke) = HostSession::start(request_id, invocation, Instant::now());
        let pipes = Pipes::connect(&mut child).map_err(ExecutionError::Wait)?;
        let mut exchange = Exchange {
            route: self,
            registry,
            command_path,
            session,
            child,
            pipes,
            exited: false,
        };
        let result = exchange
            .send(&invoke)
            .and_then(|()| exchange.drive(supervision, display));
        let stopped = exchange.stop();
        exchange.pipes.report_stderr(display);
        let outcome = result?;
        stopped?;
        Ok(outcome)
    }
}

struct Exchange<'run, 'a> {
    route: &'run ModuleRoute<'a>,
    registry: &'run ModuleRegistry<'a>,
    command_path: Vec<String>,
    session: HostSession,
    child: Supervised,
    pipes: Pipes,
    exited: bool,
}

impl Exchange<'_, '_> {
    fn drive(
        &mut self,
        supervision: &Supervision,
        display: &mut dyn FnMut(ModuleEvent),
    ) -> Result<StructuredOutcome, ExecutionError> {
        loop {
            if let Some(signal) = supervision.interrupts.take() {
                self.cancel();
                return Ok(StructuredOutcome::Cancelled(signal));
            }
            self.observe_exit()?;
            let now = Instant::now();
            let report = self.session.take_report(now);
            if let Some(report) = self.checked(report)? {
                return Ok(StructuredOutcome::Report(report));
            }
            let wait = self
                .session
                .remaining(now)
                .map_or(POLL, |left| left.min(POLL));
            match self.pipes.next(wait) {
                Some(event) => self.handle(event, display)?,
                None => display(ModuleEvent::Idle),
            }
        }
    }

    fn handle(
        &mut self,
        event: PipeEvent,
        display: &mut dyn FnMut(ModuleEvent),
    ) -> Result<(), ExecutionError> {
        let now = Instant::now();
        let accepted = match event {
            PipeEvent::Frame(Ok(Some(frame))) => {
                let event = self.session.receive(frame, now);
                match self.checked(event)? {
                    HostEvent::Progress(progress) => display(ModuleEvent::Progress(progress)),
                    HostEvent::Diagnostic(message) => display(ModuleEvent::Diagnostic(message)),
                    HostEvent::BrokerRequest(request) => return self.broker(&request),
                    HostEvent::Ready | HostEvent::TerminalPending => {}
                }
                Ok(())
            }
            PipeEvent::Frame(Ok(None)) => self.session.observe(ProcessEvent::StdoutEof, now),
            PipeEvent::Frame(Err(error)) => Err(self.session.fail(error)),
            PipeEvent::StderrEof => self.session.observe(ProcessEvent::StderrEof, now),
            PipeEvent::StderrFailed => Err(self.session.fail(ProtocolError::transport())),
            PipeEvent::InputFailed => {
                // An exit explains a closed input better than the failed write does.
                self.observe_exit()?;
                Err(self.session.fail(ProtocolError::transport()))
            }
            PipeEvent::InputClosed => Ok(()),
            PipeEvent::Reply(call, result) => return self.reply(call, result),
        };
        self.checked(accepted)
    }

    fn observe_exit(&mut self) -> Result<(), ExecutionError> {
        if self.exited {
            return Ok(());
        }
        let Some(status) = self.child.poll()? else {
            return Ok(());
        };
        self.exited = true;
        let event = if status.success() {
            ProcessEvent::CleanExit
        } else {
            ProcessEvent::UncleanExit
        };
        let observed = self.session.observe(event, Instant::now());
        self.checked(observed)
    }

    #[implements("FR-049-AC-14")]
    fn broker(&mut self, request: &BrokerRequest) -> Result<(), ExecutionError> {
        // An operation may start only while its requester still runs.
        self.observe_exit()?;
        let started = broker::start(
            self.registry,
            self.route.authority(),
            &self.command_path,
            request,
        );
        let call = request.call_id;
        let completion = match started {
            Ok(completion) => completion,
            Err(reason) => return self.reply(call, Err(reason)),
        };
        let events = self.pipes.sender.clone();
        let worker = thread::Builder::new()
            .name("ix-operation".to_owned())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(completion))
                    .unwrap_or(Err(BrokerFailure::OperationFailed));
                // The exchange may have ended while the operation ran.
                let _ = events.send(PipeEvent::Reply(call, result));
            });
        match worker {
            Ok(_) => Ok(()),
            Err(_) => self.reply(call, Err(BrokerFailure::OperationFailed)),
        }
    }

    fn reply(
        &mut self,
        call: CallId,
        result: Result<JsonObject, BrokerFailure>,
    ) -> Result<(), ExecutionError> {
        let reply = self
            .session
            .broker_reply(call, broker::reply(result), Instant::now());
        let frame = self.checked(reply)?;
        self.send(&frame)
    }

    fn send(&mut self, frame: &HostFrame) -> Result<(), ExecutionError> {
        let sent = encode(frame)
            .and_then(|bytes| self.pipes.write(bytes))
            .map_err(|error| self.session.fail(error));
        self.checked(sent)
    }

    fn cancel(&mut self) {
        // The tree is signalled even when the child cannot receive the frame.
        if let Ok(frame) = self.session.cancel()
            && let Ok(bytes) = encode(&frame)
            && self.pipes.write(bytes).is_ok()
        {
            self.pipes.flush_input(CANCEL_FLUSH);
        }
    }

    fn stop(&mut self) -> Result<(), ExecutionError> {
        self.pipes.input = None;
        let pipes = &self.pipes;
        self.child.stop(CANCEL_GRACE, |wait| {
            // Draining lets a child that is writing observe the request to stop.
            let _ = pipes.next(wait);
        })
    }

    fn checked<T>(&self, result: Result<T, ProtocolError>) -> Result<T, ExecutionError> {
        result.map_err(|source| ExecutionError::Protocol {
            source,
            phase: self.session.phase(),
        })
    }
}

/// The child's three streams, each served by its own thread.
///
/// A descendant can hold a pipe open after the exchange ends. The threads are
/// therefore never joined, and end at EOF, on error or with the process.
struct Pipes {
    input: Option<SyncSender<Vec<u8>>>,
    sender: SyncSender<PipeEvent>,
    events: Receiver<PipeEvent>,
    stderr: Arc<Mutex<RetainedStderr>>,
}

impl Pipes {
    fn connect(child: &mut Supervised) -> io::Result<Self> {
        let missing = || io::Error::other("a standard stream was not piped");
        let child = child.child();
        let mut stdin = child.stdin().take().ok_or_else(missing)?;
        let stdout = child.stdout().take().ok_or_else(missing)?;
        let stderr = child.stderr().take().ok_or_else(missing)?;
        let (sender, events) = sync_channel(PENDING_EVENTS);
        let (input, frames) = sync_channel::<Vec<u8>>(PENDING_FRAMES);

        let writes = sender.clone();
        spawn("ix-module-stdin", move || {
            let result = frames
                .iter()
                .try_for_each(|bytes| stdin.write_all(&bytes).and_then(|()| stdin.flush()));
            drop(stdin);
            let _ = writes.send(match result {
                Ok(()) => PipeEvent::InputClosed,
                Err(_) => PipeEvent::InputFailed,
            });
        })?;
        let frames = sender.clone();
        spawn("ix-module-stdout", move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let frame = read_frame(&mut reader);
                let last = !matches!(frame, Ok(Some(_)));
                if frames.send(PipeEvent::Frame(frame)).is_err() || last {
                    break;
                }
            }
        })?;
        let retained = Arc::new(Mutex::new(RetainedStderr::default()));
        let (output, text) = (sender.clone(), Arc::clone(&retained));
        spawn("ix-module-stderr", move || {
            let _ = output.send(match retain(stderr, &text) {
                Ok(()) => PipeEvent::StderrEof,
                Err(_) => PipeEvent::StderrFailed,
            });
        })?;
        Ok(Self {
            input: Some(input),
            sender,
            events,
            stderr: retained,
        })
    }

    fn next(&self, wait: Duration) -> Option<PipeEvent> {
        // `sender` keeps the channel connected, so an error is a timeout.
        self.events.recv_timeout(wait).ok()
    }

    fn write(&self, bytes: Vec<u8>) -> Result<(), ProtocolError> {
        self.input
            .as_ref()
            .and_then(|input| input.try_send(bytes).ok())
            .ok_or_else(ProtocolError::transport)
    }

    /// Close the input and wait briefly until the queued frames are written.
    fn flush_input(&mut self, limit: Duration) {
        self.input = None;
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Some(PipeEvent::InputClosed | PipeEvent::InputFailed) = self.next(POLL) {
                break;
            }
        }
    }

    fn report_stderr(&self, display: &mut dyn FnMut(ModuleEvent)) {
        let retained = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        if !retained.bytes.is_empty() {
            display(ModuleEvent::Stderr {
                text: String::from_utf8_lossy(&retained.bytes).into_owned(),
                truncated: retained.truncated,
            });
        }
    }
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new().name(name.to_owned()).spawn(run)?;
    Ok(())
}

/// Drain the stream to EOF and keep its first bytes.
fn retain(mut stream: impl Read, retained: &Mutex<RetainedStderr>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let mut retained = retained.lock().unwrap_or_else(PoisonError::into_inner);
        let room = MAX_STDERR_BYTES.saturating_sub(retained.bytes.len());
        let kept = buffer.iter().take(read.min(room)).copied();
        retained.bytes.extend(kept);
        retained.truncated |= read > room;
    }
}

fn encode(frame: &HostFrame) -> Result<Vec<u8>, ProtocolError> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, frame)?;
    Ok(bytes)
}

fn before_negotiation(source: ProtocolError) -> ExecutionError {
    ExecutionError::Protocol {
        source,
        phase: ProtocolPhase::Negotiation,
    }
}

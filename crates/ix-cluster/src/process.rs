// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded process execution for the kind, Docker and Kubernetes provider ports.

use std::ffi::{OsStr, OsString};
use std::net::{SocketAddr, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use zeroize::Zeroizing;

use crate::tools::Limits;
use crate::{Context, Error, ErrorCode};

/// A supervised provider executable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Program {
    /// Docker CLI.
    Docker,
    /// kind CLI with Docker selected.
    Kind,
    /// Kubernetes CLI.
    Kubectl,
    /// Helm CLI in an invocation-owned environment.
    Helm,
    /// Make for the build of an explicitly selected source checkout.
    Make,
    /// Local browser credential vault.
    Browser,
}

impl Program {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Kind => "kind",
            Self::Kubectl => "kubectl",
            Self::Helm => "helm",
            Self::Make => "make",
            Self::Browser => "agent-browser",
        }
    }
}

/// Structured arguments and input for one provider call.
#[derive(Clone, Copy)]
pub struct CommandRequest<'a> {
    /// Which provider is being invoked.
    pub program: Program,
    /// Native arguments, with no shell expansion.
    pub args: &'a [OsString],
    /// Optional protected input bytes for the child's stdin.
    pub input: &'a [u8],
    /// Bound Docker socket for Docker and kind commands.
    pub docker_host: Option<&'a str>,
    /// Immutable invocation kubeconfig selection.
    pub kubeconfig: Option<&'a OsStr>,
    /// Total execution and capture deadline.
    pub timeout: Duration,
}

/// Provider exit status and bounded output.
pub struct CommandResult {
    /// Zero if the provider confirmed success.
    pub code: Option<i32>,
    /// Output for protocol decoding, which may contain protected material.
    pub stdout: Vec<u8>,
    /// Error text of `kubectl`, which may contain protected material. Empty for every other
    /// provider, whose error text is withheld.
    pub stderr: Vec<u8>,
}

/// Privately captured output for a structured identity-management command.
pub struct ProtectedCommandResult {
    /// Child exit code, if available.
    pub code: Option<i32>,
    /// Bounded structured output. Do not send this buffer to a diagnostic sink.
    pub stdout: Zeroizing<Vec<u8>>,
    /// Bounded error envelope. Do not send this buffer to a diagnostic sink.
    pub stderr: Zeroizing<Vec<u8>>,
}

/// Connection state at the verified API endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApiConnection {
    /// The local endpoint accepted a connection, which may come from a port proxy.
    Connected,
    /// The local endpoint refused, dropped or did not answer the connection.
    Pending,
}

/// Authenticated Kubernetes readiness from the bound local API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApiReadiness {
    /// The API confirmed readiness.
    Ready,
    /// The API is still initializing, or nothing serves its published port yet.
    Pending,
    /// The API refused the principal, as it also does before it has loaded its rules.
    Forbidden,
}

/// Execute a provider request within its deadline and cancellation scope.
pub trait Executor {
    /// Run one provider request.
    ///
    /// # Errors
    /// Returns a typed transport, timeout or interruption failure.
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error>;

    /// Capture a protected identity command's separate response channels.
    ///
    /// # Errors
    /// Returns a redacted error on unavailable private transport or supervision failure.
    fn execute_protected(
        &self,
        _request: CommandRequest<'_>,
    ) -> Result<ProtectedCommandResult, Error> {
        Err(Error::new(
            ErrorCode::Unavailable,
            "Protected command transport is unavailable.",
        ))
    }

    /// Probe transport at the verified local endpoint.
    ///
    /// # Errors
    /// Returns interruption or a non-retryable connection error.
    fn connect_api(&self, endpoint: SocketAddr, timeout: Duration) -> Result<ApiConnection, Error>;

    /// Query readiness with the selected API principal and trust.
    ///
    /// # Errors
    /// Returns cancellation, verification, authentication or protocol failures.
    fn api_readiness(&self, context: &Context, timeout: Duration) -> Result<ApiReadiness, Error>;

    /// Reject further work if cancellation has been observed.
    ///
    /// # Errors
    /// Returns an interruption diagnostic.
    fn check_cancelled(&self) -> Result<(), Error>;

    /// Make one program available, so that its absence is reported before any effect.
    ///
    /// # Errors
    /// Returns a diagnostic if the program is neither installed nor obtainable.
    fn obtain(&self, _program: Program) -> Result<(), Error> {
        Ok(())
    }

    /// Read the monotonic clock that bounds waits between provider requests.
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// Pause between observations. Callers check cancellation around each short pause.
    fn pause(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

/// Cancellation scoped to one invocation.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    /// Request that the current and future provider work stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        if self.0.load(Ordering::Relaxed) {
            Err(Error::interrupted())
        } else {
            Ok(())
        }
    }
}

/// Native supervised process executor.
pub struct SystemExecutor {
    cancelled: Cancellation,
    offline: bool,
    #[cfg(unix)]
    signals: Vec<signal_hook::SigId>,
}

impl SystemExecutor {
    /// Use an injected cancellation source without installing signal handlers.
    #[must_use]
    pub const fn new(cancelled: Cancellation) -> Self {
        Self {
            cancelled,
            offline: false,
            #[cfg(unix)]
            signals: Vec::new(),
        }
    }

    /// Create a process executor bound to the invocation's interrupt signals.
    ///
    /// # Errors
    /// Returns an unavailable diagnostic if signal hooks cannot be installed.
    pub fn process() -> Result<Self, Error> {
        let mut executor = Self::new(Cancellation::default());
        #[cfg(unix)]
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            let id = signal_hook::flag::register(signal, Arc::clone(&executor.cancelled.0))
                .map_err(|_| {
                    Error::new(
                        ErrorCode::Unavailable,
                        "Cannot install cluster cancellation handler.",
                    )
                })?;
            executor.signals.push(id);
        }
        Ok(executor)
    }

    /// Whether to refuse the download of a cluster program that the machine lacks.
    #[must_use]
    pub const fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    fn executable(&self, program: Program) -> Result<OsString, Error> {
        crate::tools::executable(program, self.offline, self.limits(None))
    }

    const fn limits(&self, deadline: Option<Instant>) -> Limits<'_> {
        Limits {
            cancelled: &self.cancelled,
            deadline,
            download: None,
        }
    }

    /// The search path of this process, extended so that it has every cluster program.
    ///
    /// # Errors
    /// Returns a diagnostic if a program is neither installed nor obtainable, and a timeout at
    /// `deadline`.
    pub fn search_path(&self, deadline: Option<Instant>) -> Result<OsString, Error> {
        crate::tools::search_path(self.offline, self.limits(deadline))
    }
}

#[cfg(unix)]
impl Drop for SystemExecutor {
    fn drop(&mut self) {
        for id in self.signals.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

impl Executor for SystemExecutor {
    #[implements("FR-065-AC-4", "FR-065-AC-6")]
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        self.check_cancelled()?;
        #[cfg(unix)]
        {
            let capture_errors = request.program == Program::Kubectl;
            let program = self.executable(request.program)?;
            let mut capture = unix::execute(&self.cancelled, &program, request, capture_errors)?;
            Ok(CommandResult {
                code: capture.code,
                stdout: std::mem::take(&mut *capture.stdout),
                stderr: std::mem::take(&mut *capture.stderr),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = request;
            Err(Error::new(
                ErrorCode::Unavailable,
                "Local cluster process supervision requires a Unix installation.",
            ))
        }
    }

    fn execute_protected(
        &self,
        request: CommandRequest<'_>,
    ) -> Result<ProtectedCommandResult, Error> {
        self.check_cancelled()?;
        #[cfg(unix)]
        {
            let program = self.executable(request.program)?;
            unix::execute(&self.cancelled, &program, request, true)
        }
        #[cfg(not(unix))]
        {
            let _ = request;
            Err(Error::new(
                ErrorCode::Unavailable,
                "Protected command transport requires Unix.",
            ))
        }
    }

    #[implements("FR-068-AC-4")]
    fn connect_api(&self, endpoint: SocketAddr, timeout: Duration) -> Result<ApiConnection, Error> {
        self.check_cancelled()?;
        let connection = TcpStream::connect_timeout(&endpoint, timeout);
        self.check_cancelled()?;
        match connection {
            Ok(_) => Ok(ApiConnection::Connected),
            Err(error) if crate::readiness::not_serving(error.kind()) => Ok(ApiConnection::Pending),
            Err(_) => Err(Error::new(
                ErrorCode::Provider,
                "Could not connect to the verified Kubernetes endpoint.",
            )),
        }
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        self.cancelled.check()
    }

    #[implements("FR-216-AC-4")]
    fn obtain(&self, program: Program) -> Result<(), Error> {
        self.executable(program).map(drop)
    }

    #[implements("FR-068-AC-4")]
    fn api_readiness(&self, context: &Context, timeout: Duration) -> Result<ApiReadiness, Error> {
        self.check_cancelled()?;
        let readiness =
            crate::readiness::probe(context.endpoint, &context.ca_data, &context.user, timeout);
        self.check_cancelled()?;
        readiness
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsStr;
    use std::io::{self, Read, Write};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use ix_trace_rs::implements;
    use rustix::fs::{OFlags, fcntl_setfl};
    use rustix::process::{Pid, Signal, kill_process_group};

    use super::{Cancellation, CommandRequest, Program, ProtectedCommandResult, Zeroizing};
    use crate::{Error, ErrorCode};

    const MAX_OUTPUT: usize = 8 * 1024 * 1024;
    const POLL_INTERVAL: Duration = Duration::from_millis(10);

    pub(super) fn execute(
        cancelled: &Cancellation,
        program: &OsStr,
        request: CommandRequest<'_>,
        capture_errors: bool,
    ) -> Result<ProtectedCommandResult, Error> {
        let mut child = command(program, &request, capture_errors)
            .spawn()
            .map_err(|_| {
                Error::new(
                    ErrorCode::Provider,
                    format!("Could not start {}.", request.program.name()),
                )
            })?;
        supervise_and_reap(cancelled, &mut child, &request)
    }

    /// Program, arguments and environment of one request.
    #[implements("FR-106-AC-3")]
    fn command(program: &OsStr, request: &CommandRequest<'_>, capture_errors: bool) -> Command {
        let mut command = Command::new(program);
        command
            .args(request.args)
            .process_group(0)
            .stdin(if request.input.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(if capture_errors {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        if let Some(host) = request.docker_host {
            command
                .env_remove("DOCKER_CONTEXT")
                .env("DOCKER_HOST", host);
        }
        if request.program == Program::Kind {
            command.env("KIND_EXPERIMENTAL_PROVIDER", "docker");
        }
        if request.program == Program::Make {
            // Each of these adds Makefiles or options to the admitted command line.
            for name in ["MAKEFILES", "MAKEFLAGS", "GNUMAKEFLAGS", "MFLAGS"] {
                command.env_remove(name);
            }
        }
        if request.program == Program::Helm {
            command.env_clear();
            if let Some(path) = std::env::var_os("PATH") {
                command.env("PATH", path);
            }
            if let Some(config) = request.kubeconfig {
                // Without a home, Helm would put its discovery cache in the working directory.
                let mut cache = config.to_owned();
                cache.push(".cache");
                command.env("KUBECACHEDIR", cache);
            }
        }
        if let Some(config) = request.kubeconfig {
            command.env("KUBECONFIG", config);
        }
        command
    }

    fn supervise_and_reap(
        cancelled: &Cancellation,
        child: &mut Child,
        request: &CommandRequest<'_>,
    ) -> Result<ProtectedCommandResult, Error> {
        let result = supervise(cancelled, child, request);
        if result.is_err() {
            if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                let _ = kill_process_group(group, Signal::KILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }

    fn supervise(
        cancelled: &Cancellation,
        child: &mut Child,
        request: &CommandRequest<'_>,
    ) -> Result<ProtectedCommandResult, Error> {
        let failed = || {
            Error::new(
                ErrorCode::Provider,
                format!("Could not supervise {}.", request.program.name()),
            )
        };
        let mut stdout = child.stdout.take().ok_or_else(failed)?;
        fcntl_setfl(&stdout, OFlags::NONBLOCK).map_err(|_| failed())?;
        let mut stderr = child.stderr.take();
        if let Some(stream) = &stderr {
            fcntl_setfl(stream, OFlags::NONBLOCK).map_err(|_| failed())?;
        }
        let mut stdin = child.stdin.take();
        if let Some(stream) = &stdin {
            fcntl_setfl(stream, OFlags::NONBLOCK).map_err(|_| failed())?;
        }
        let mut input = request.input;
        let mut bytes = Zeroizing::new(Vec::new());
        let mut errors = Zeroizing::new(Vec::new());
        let mut chunk = Zeroizing::new([0; 8192]);
        let deadline = Instant::now().checked_add(request.timeout).ok_or_else(|| {
            Error::new(
                ErrorCode::Invalid,
                "Provider deadline is outside the supported range.",
            )
        })?;
        let mut eof = false;
        loop {
            cancelled.check()?;
            if Instant::now() >= deadline {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!(
                        "{} did not finish before its deadline.",
                        request.program.name()
                    ),
                ));
            }
            if let Some(stream) = &mut stdin {
                match stream.write(input) {
                    Ok(written) => input = input.get(written..).ok_or_else(failed)?,
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => input = &[],
                    Err(error) if retry_io(&error) => {}
                    Err(_) => return Err(failed()),
                }
                if input.is_empty() {
                    stdin.take();
                }
            }
            if let Some(stream) = &mut stderr
                && read_capture(stream, &mut errors, &mut chunk[..])? == Capture::Eof
            {
                stderr.take();
            }
            if !eof {
                match read_capture(&mut stdout, &mut bytes, &mut chunk[..])? {
                    Capture::Eof => eof = true,
                    Capture::Read => continue,
                    Capture::Pending => {}
                }
            }
            if eof
                && stderr.is_none()
                && let Some(status) = child.try_wait().map_err(|_| failed())?
            {
                return Ok(ProtectedCommandResult {
                    code: status.code(),
                    stdout: bytes,
                    stderr: errors,
                });
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    #[derive(PartialEq, Eq)]
    enum Capture {
        Eof,
        Read,
        Pending,
    }

    fn read_capture(
        stream: &mut impl Read,
        bytes: &mut Vec<u8>,
        chunk: &mut [u8],
    ) -> Result<Capture, Error> {
        match stream.read(chunk) {
            Ok(0) => Ok(Capture::Eof),
            Ok(count) => {
                let received = chunk
                    .get(..count)
                    .filter(|_| bytes.len() + count <= MAX_OUTPUT)
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::Provider,
                            "Provider output exceeded the capture limit.",
                        )
                    })?;
                bytes.extend_from_slice(received);
                Ok(Capture::Read)
            }
            Err(error) if retry_io(&error) => Ok(Capture::Pending),
            Err(_) => Err(Error::new(
                ErrorCode::Provider,
                "Could not read provider output.",
            )),
        }
    }

    fn retry_io(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        )
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        use std::thread;

        use ix_trace_rs::trace;

        use crate::{Executor as _, SystemExecutor};

        use super::{
            Cancellation, Command, CommandRequest, Duration, ErrorCode, OsStr, Program, Stdio,
            command, supervise_and_reap,
        };

        #[test]
        #[trace("FR-106-AC-3")]
        fn a_build_inherits_no_make_variables() {
            let request = |program| CommandRequest {
                program,
                args: &[],
                input: &[],
                docker_host: None,
                kubeconfig: None,
                timeout: Duration::from_secs(1),
            };
            let removed = |program: Program| {
                command(OsStr::new(program.name()), &request(program), false)
                    .get_envs()
                    .filter(|(_, value)| value.is_none())
                    .filter_map(|(name, _)| name.to_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                removed(Program::Make),
                ["GNUMAKEFLAGS", "MAKEFILES", "MAKEFLAGS", "MFLAGS"]
            );
            assert_eq!(removed(Program::Kind), [] as [String; 0]);
        }

        const PROVIDER_ERRORS: &str = "process::unix::tests::provider_errors_fixture";

        #[test]
        #[ignore = "spawned only by the test of the provider error text"]
        fn provider_errors_fixture() {
            if !std::env::args().any(|argument| argument == PROVIDER_ERRORS) {
                return;
            }
            for (program, expected) in [
                (Program::Kubectl, b"refused by kubectl\n".as_slice()),
                (Program::Kind, b""),
                (Program::Docker, b""),
                (Program::Helm, b""),
            ] {
                let result = SystemExecutor::new(Cancellation::default()).execute(CommandRequest {
                    program,
                    args: &[],
                    input: &[],
                    docker_host: None,
                    kubeconfig: None,
                    timeout: Duration::from_secs(10),
                });
                let result = result.map(|result| (result.code, result.stdout, result.stderr));
                assert_eq!(
                    result.map_err(|error| error.code()),
                    Ok((Some(3), b"reply\n".to_vec(), expected.to_vec())),
                    "{program:?}"
                );
            }
        }

        #[test]
        #[trace("FR-065-AC-6")]
        fn only_the_error_text_of_kubectl_is_kept() -> Result<(), Box<dyn std::error::Error>> {
            let programs = tempfile::tempdir()?;
            for name in ["kubectl", "kind", "docker", "helm"] {
                let path = programs.path().join(name);
                std::fs::write(
                    &path,
                    format!("#!/bin/sh\necho reply\necho refused by {name} >&2\nexit 3\n"),
                )?;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
            }
            let output = Command::new(std::env::current_exe()?)
                .args(["--ignored", "--exact", PROVIDER_ERRORS])
                .env("PATH", programs.path())
                .output()?;
            let report = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && report.contains("1 passed"),
                "{report}"
            );
            Ok(())
        }

        #[test]
        #[ignore = "spawned only by the supervision test"]
        fn waiting_fixture() {
            if std::env::args().any(|argument| argument == "process::unix::tests::waiting_fixture")
            {
                thread::sleep(Duration::from_secs(60));
            }
        }

        #[test]
        #[trace("FR-065-AC-4")]
        fn cancellation_reaps_the_real_supervised_child() -> Result<(), Box<dyn std::error::Error>>
        {
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "process::unix::tests::waiting_fixture",
                ])
                .process_group(0)
                .stdout(Stdio::piped())
                .spawn()?;
            let cancelled = Cancellation::default();
            cancelled.cancel();
            let result = supervise_and_reap(
                &cancelled,
                &mut child,
                &CommandRequest {
                    program: Program::Kind,
                    args: &[],
                    input: &[],
                    docker_host: None,
                    kubeconfig: None,
                    timeout: Duration::from_secs(2),
                },
            );
            assert_eq!(
                result.err().map(|error| error.code()),
                Some(ErrorCode::Interrupted)
            );
            assert!(child.try_wait()?.is_some());
            Ok(())
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ownership of a started child, its process tree and the host's signals.

use std::cell::Cell;
use std::io;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};

use ix_trace_rs::implements;

use super::authority::RetainedArtifact;
use super::error::ExecutionError;

/// Interval between checks for child exit and host signals.
pub(super) const POLL: Duration = Duration::from_millis(10);
/// Time allowed for the kernel to report a killed child.
const REAP_LIMIT: Duration = Duration::from_secs(1);
/// Requests termination of the owned tree. The number is the same on every Unix.
pub(super) const TERMINATE: i32 = 15;

/// How the host supervises an invocation's child.
pub struct Supervision {
    /// Source of signals sent to the host.
    pub interrupts: Interrupts,
    /// Process group of a passthrough child. Structured children always own theirs.
    pub passthrough: ChildScope,
}

impl Supervision {
    /// Supervise on behalf of this process and its terminal.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when a signal handler cannot be installed.
    pub fn process() -> io::Result<Self> {
        Ok(Self {
            interrupts: Interrupts::process()?,
            passthrough: ChildScope::for_terminal(),
        })
    }
}

/// Process group in which a child runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildScope {
    /// Share the host's group, which receives the terminal's signals and job control.
    Shared,
    /// Lead a new group, or a job on Windows, that the host signals as a whole.
    Owned,
}

impl ChildScope {
    fn for_terminal() -> Self {
        // Opening the controlling terminal fails when the session has none.
        if cfg!(unix) && std::fs::File::open("/dev/tty").is_err() {
            Self::Owned
        } else {
            Self::Shared
        }
    }
}

/// The most recent unhandled signal sent to the host.
///
/// Dropping the process instance restores each signal's default action. Keep it
/// until the invocation has written its last output, because it also ends a host
/// that is too blocked to act on a signal.
pub struct Interrupts {
    pending: Arc<AtomicUsize>,
    /// The signal that already cancelled this invocation, or zero.
    leaving: Arc<AtomicUsize>,
    finished: Arc<AtomicBool>,
    target: Arc<Mutex<Option<Target>>>,
    deadline: Cell<Option<Instant>>,
    interruption: Cell<Option<Interruption>>,
}

/// Why the host asked a child to stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interruption {
    /// The host received this signal.
    Signal(i32),
    /// The child used up the limit set by [`Interrupts::limit`].
    TimeLimit,
}

/// The child that a blocked host still has to stop.
#[derive(Clone, Copy)]
struct Target {
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix observes signals"))]
    id: u32,
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix observes signals"))]
    scope: ChildScope,
}

impl Interrupts {
    /// Observe interrupt, quit, termination and hangup signals sent to this process.
    ///
    /// A signal that the process inherited as ignored stays ignored. A signal that
    /// nothing handles within the contract's cancellation grace kills the child's
    /// process tree and ends this process by the signal's default action.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when a handler cannot be installed.
    #[implements("FR-049-AC-12", "FR-049-AC-18")]
    pub fn process() -> io::Result<Self> {
        let interrupts = Self::from_pending(Arc::default());
        #[cfg(unix)]
        unix::guard(&interrupts)?;
        #[cfg(unix)]
        let ignored = unix::ignored();
        #[cfg(unix)]
        for signal in unix::SIGNALS {
            if ignored.contains(&signal) {
                continue;
            }
            let number = usize::try_from(signal).map_err(io::Error::other)?;
            // The first action applies only after the invocation has finished.
            signal_hook::flag::register_conditional_default(
                signal,
                Arc::clone(&interrupts.finished),
            )?;
            signal_hook::flag::register_usize(signal, Arc::clone(&interrupts.pending), number)?;
        }
        Ok(interrupts)
    }

    /// Observe signal numbers stored in `pending` by the caller. Zero means none.
    #[must_use]
    pub fn from_pending(pending: Arc<AtomicUsize>) -> Self {
        Self {
            pending,
            leaving: Arc::default(),
            finished: Arc::default(),
            target: Arc::default(),
            deadline: Cell::default(),
            interruption: Cell::default(),
        }
    }

    /// Terminate a child that still runs after `limit`, as a termination signal would.
    ///
    /// The limit starts now, replaces an earlier one and applies once.
    #[implements("FR-137-AC-3")]
    pub fn limit(&self, limit: Duration) {
        self.deadline.set(Some(Instant::now() + limit));
    }

    pub(super) fn has_deadline(&self) -> bool {
        self.deadline.get().is_some()
    }

    /// Return the first reason for which a child was asked to stop.
    #[must_use]
    pub fn interruption(&self) -> Option<Interruption> {
        self.interruption.get()
    }

    pub(super) fn take(&self) -> Option<i32> {
        let signal = self.pending.swap(0, Ordering::SeqCst);
        let signal = i32::try_from(signal).ok().filter(|signal| *signal != 0);
        let (signal, interruption) = if let Some(signal) = signal {
            (signal, Interruption::Signal(signal))
        } else if self.deadline.get().is_some_and(|end| Instant::now() >= end) {
            self.deadline.set(None);
            (TERMINATE, Interruption::TimeLimit)
        } else {
            return None;
        };
        self.interruption
            .set(self.interruption.get().or(Some(interruption)));
        Some(signal)
    }

    /// Record that `signal` ends this invocation, so the host must exit soon.
    pub(super) fn leave(&self, signal: i32) {
        // A fixture limit stops the group but does not signal the host. The
        // failure report may have to wait for its reader after the child exits.
        if self.interruption.get() == Some(Interruption::TimeLimit) {
            return;
        }
        self.leaving.store(
            usize::try_from(signal).unwrap_or_default(),
            Ordering::SeqCst,
        );
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::SeqCst);
    }
}

/// Keeps a signal from ending the host during a step that it must finish or undo.
///
/// A child receives its own signals as usual. Dropping the value restores each
/// signal's default action.
pub struct Deferral(Arc<AtomicBool>);

impl Deferral {
    /// Defer interrupt, quit, termination and hangup signals sent to this process.
    ///
    /// Only Unix defers signals. A signal that the process inherited as ignored
    /// stays ignored.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when a handler cannot be installed.
    #[implements("FR-141-AC-7")]
    pub fn start() -> io::Result<Self> {
        let deferral = Self(Arc::default());
        #[cfg(unix)]
        {
            let ignored = unix::ignored();
            for signal in unix::SIGNALS {
                if !ignored.contains(&signal) {
                    signal_hook::flag::register_conditional_default(
                        signal,
                        Arc::clone(&deferral.0),
                    )?;
                }
            }
        }
        Ok(deferral)
    }
}

impl Drop for Deferral {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A started child and the artifact it runs from.
///
/// Dropping it kills a child that is still running, then releases the artifact.
pub(super) struct Supervised {
    child: Box<dyn ChildWrapper>,
    scope: ChildScope,
    status: Option<ExitStatus>,
    target: Arc<Mutex<Option<Target>>>,
    artifact: Option<Box<dyn RetainedArtifact>>,
}

impl Supervised {
    pub(super) fn spawn(
        command: Command,
        scope: ChildScope,
        interrupts: &Interrupts,
    ) -> Result<Self, ExecutionError> {
        let mut command = CommandWrap::from(command);
        if scope == ChildScope::Owned {
            #[cfg(unix)]
            command.wrap(ProcessGroup::leader());
            #[cfg(windows)]
            command.wrap(JobObject);
        }
        let child = command.spawn().map_err(ExecutionError::Spawn)?;
        let target = Arc::clone(&interrupts.target);
        *lock(&target) = Some(Target {
            id: child.id(),
            scope,
        });
        Ok(Self {
            child,
            scope,
            status: None,
            target,
            artifact: None,
        })
    }

    /// Hold the artifact pin until the child has been stopped.
    #[implements("FR-049-AC-13")]
    pub(super) fn retaining(mut self, artifact: Box<dyn RetainedArtifact>) -> Self {
        self.artifact = Some(artifact);
        self
    }

    pub(super) fn child(&mut self) -> &mut dyn ChildWrapper {
        self.child.as_mut()
    }

    /// Return the direct child's status once it has exited.
    pub(super) fn poll(&mut self) -> Result<Option<ExitStatus>, ExecutionError> {
        if self.status.is_none() {
            let mut target = lock(&self.target);
            self.status = self.child.try_wait().map_err(ExecutionError::Wait)?;
            if self.stopped() {
                // Its identifiers can now name another process.
                *target = None;
            }
        }
        Ok(self.status)
    }

    /// Send a signal to the owned tree, or to a direct child in a shared group.
    pub(super) fn signal(&mut self, signal: i32) {
        if self.stopped() {
            return;
        }
        // A target that exited since the check needs no signal.
        #[cfg(unix)]
        let _ = self.child.signal(signal);
        #[cfg(not(unix))]
        {
            let _ = signal;
            let _ = self.child.start_kill();
        }
    }

    pub(super) fn kill(&mut self) {
        if !self.stopped() {
            let _ = self.child.start_kill();
        }
    }

    /// Stop the owned tree, escalating after `grace`, and reap the direct child.
    ///
    /// `idle` waits for at most the supplied time and may drain pipes meanwhile.
    pub(super) fn stop(
        &mut self,
        grace: Duration,
        mut idle: impl FnMut(Duration),
    ) -> Result<(), ExecutionError> {
        self.signal(TERMINATE);
        let deadline = Instant::now() + grace;
        while self.poll()?.is_none() || !self.stopped() {
            if Instant::now() >= deadline {
                self.kill();
                break;
            }
            idle(POLL);
        }
        let deadline = Instant::now() + REAP_LIMIT;
        while self.poll()?.is_none() && Instant::now() < deadline {
            idle(POLL);
        }
        Ok(())
    }

    /// Report whether no process remains that this supervisor may signal.
    fn stopped(&self) -> bool {
        match self.scope {
            ChildScope::Shared => self.status.is_some(),
            ChildScope::Owned => self.status.is_some() && !self.group_running(),
        }
    }

    #[cfg(unix)]
    fn group_running(&self) -> bool {
        i32::try_from(self.child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|group| rustix::process::test_kill_process_group(group).is_ok())
    }

    // Closing the job handle kills its remaining processes.
    #[cfg(not(unix))]
    fn group_running(&self) -> bool {
        false
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        if !matches!(self.poll(), Ok(Some(_))) {
            self.kill();
            let deadline = Instant::now() + REAP_LIMIT;
            while matches!(self.poll(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(POLL);
            }
        }
        *lock(&self.target) = None;
        // The installer may replace the artifact from here on.
        drop(self.artifact.take());
    }
}

fn lock(target: &Mutex<Option<Target>>) -> std::sync::MutexGuard<'_, Option<Target>> {
    target.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
pub(super) mod unix {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::{Duration, Instant};

    use ix_module::protocol::CANCEL_GRACE;
    use ix_trace_rs::implements;
    use rustix::process::{Pid, Signal, kill_process, kill_process_group};
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

    use super::{ChildScope, Interrupts, Target, lock};

    pub(super) const SIGNALS: [i32; 4] = [SIGINT, SIGQUIT, SIGTERM, SIGHUP];

    /// Report whether the terminal also delivers this signal to a shared group.
    pub(in crate::execution) fn from_terminal(signal: i32) -> bool {
        matches!(signal, SIGINT | SIGQUIT)
    }

    /// Interval between checks for a signal that nothing handles.
    const WATCH: Duration = Duration::from_millis(50);
    /// Time in which a cancelled invocation stops its child and writes its outcome.
    const LEAVE_LIMIT: Duration = CANCEL_GRACE.saturating_mul(3);

    /// End the process when the thread that should handle a signal is blocked.
    pub(super) fn guard(interrupts: &Interrupts) -> io::Result<()> {
        let pending = Arc::clone(&interrupts.pending);
        let leaving = Arc::clone(&interrupts.leaving);
        let finished = Arc::clone(&interrupts.finished);
        let target = Arc::clone(&interrupts.target);
        thread::Builder::new()
            .name("ix-signals".to_owned())
            .spawn(move || {
                let mut waiting = None;
                while !finished.load(Ordering::SeqCst) {
                    let (signal, limit) = match leaving.load(Ordering::SeqCst) {
                        0 => (pending.load(Ordering::SeqCst), CANCEL_GRACE),
                        signal => (signal, LEAVE_LIMIT),
                    };
                    let since = match waiting {
                        _ if signal == 0 => None,
                        Some((stage, since)) if stage == limit => Some(since),
                        _ => Some(Instant::now()),
                    };
                    if since.is_some_and(|since| since.elapsed() >= limit) {
                        end(*lock(&target), signal);
                        return;
                    }
                    waiting = since.map(|since| (limit, since));
                    thread::sleep(WATCH);
                }
            })?;
        Ok(())
    }

    fn end(target: Option<Target>, signal: usize) {
        if let Some(target) = target
            && let Some(id) = i32::try_from(target.id).ok().and_then(Pid::from_raw)
        {
            // A target that exited meanwhile needs no signal.
            let _ = match target.scope {
                ChildScope::Owned => kill_process_group(id, Signal::KILL),
                ChildScope::Shared => kill_process(id, Signal::KILL),
            };
        }
        if let Ok(signal) = i32::try_from(signal) {
            let _ = signal_hook::low_level::emulate_default_handler(signal);
        }
    }

    /// Return the signals that this process inherited as ignored.
    #[implements("FR-049-AC-18")]
    pub(super) fn ignored() -> Vec<i32> {
        #[cfg(target_os = "linux")]
        let ignored = kernel_ignores;
        #[cfg(not(target_os = "linux"))]
        let ignored = child_survives;
        SIGNALS
            .into_iter()
            .filter(|signal| ignored(*signal))
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn kernel_ignores(signal: i32) -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                let mask = status
                    .lines()
                    .find_map(|line| line.strip_prefix("SigIgn:"))?;
                u64::from_str_radix(mask.trim(), 16).ok()
            })
            .is_some_and(|mask| mask >> (signal - 1) & 1 == 1)
    }

    /// A child inherits ignored signals, so it survives sending one to itself.
    ///
    /// Reading the disposition directly needs unsafe code.
    #[cfg(not(target_os = "linux"))]
    fn child_survives(signal: i32) -> bool {
        // A shell ignores both for a background job, and a quit can dump core.
        let probe = if signal == SIGQUIT { SIGINT } else { signal };
        std::process::Command::new("/bin/sh")
            .args(["-c", "kill -\"$0\" $$; exit 0", &probe.to_string()])
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use ix_trace_rs::trace;
    use rustix::process::{Pid, test_kill_process};

    use super::*;

    struct Pin {
        child: Option<Pid>,
        stopped: Rc<Cell<Option<bool>>>,
    }

    impl RetainedArtifact for Pin {}

    impl Drop for Pin {
        fn drop(&mut self) {
            let running = self.child.is_some_and(|id| test_kill_process(id).is_ok());
            self.stopped.set(Some(!running));
        }
    }

    #[trace("FR-049-AC-13")]
    #[test]
    fn an_abandoned_child_stops_before_its_artifact_is_released() -> Result<(), ExecutionError> {
        for scope in [ChildScope::Shared, ChildScope::Owned] {
            let mut command = Command::new("/bin/sleep");
            command.arg("30");
            let interrupts = Interrupts::from_pending(Arc::default());
            let mut child = Supervised::spawn(command, scope, &interrupts)?;
            assert!(child.poll()?.is_none());
            let stopped = Rc::new(Cell::new(None));
            let child = child.retaining_for_test(&stopped);
            assert_eq!(stopped.get(), None);
            drop(child);
            assert_eq!(stopped.get(), Some(true), "{scope:?}");
            assert!(lock(&interrupts.target).is_none());
        }
        Ok(())
    }

    impl Supervised {
        fn retaining_for_test(self, stopped: &Rc<Cell<Option<bool>>>) -> Self {
            let child = i32::try_from(self.child.id()).ok().and_then(Pid::from_raw);
            assert!(child.is_some());
            let stopped = Rc::clone(stopped);
            self.retaining(Box::new(Pin { child, stopped }))
        }
    }
}

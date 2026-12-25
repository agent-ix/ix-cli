// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ownership of a started child, its process tree and the host's signals.

use std::io;
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};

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
/// Dropping the process instance restores each signal's default action.
pub struct Interrupts {
    pending: Arc<AtomicUsize>,
    finished: Arc<AtomicBool>,
}

impl Interrupts {
    /// Observe interrupt, quit, termination and hangup signals sent to this process.
    ///
    /// A signal that the process inherited as ignored stays ignored.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when a handler cannot be installed.
    pub fn process() -> io::Result<Self> {
        let interrupts = Self::from_pending(Arc::default());
        #[cfg(unix)]
        for signal in unix::SIGNALS {
            if unix::ignored(signal) {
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
            finished: Arc::default(),
        }
    }

    pub(super) fn take(&self) -> Option<i32> {
        let signal = self.pending.swap(0, Ordering::SeqCst);
        i32::try_from(signal).ok().filter(|signal| *signal != 0)
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::SeqCst);
    }
}

/// A started child. Dropping it kills a child that is still running.
pub(super) struct Supervised {
    child: Box<dyn ChildWrapper>,
    scope: ChildScope,
    status: Option<ExitStatus>,
}

impl Supervised {
    pub(super) fn spawn(command: Command, scope: ChildScope) -> Result<Self, ExecutionError> {
        let mut command = CommandWrap::from(command);
        if scope == ChildScope::Owned {
            #[cfg(unix)]
            command.wrap(ProcessGroup::leader());
            #[cfg(windows)]
            command.wrap(JobObject);
        }
        let child = command.spawn().map_err(ExecutionError::Spawn)?;
        Ok(Self {
            child,
            scope,
            status: None,
        })
    }

    pub(super) fn child(&mut self) -> &mut dyn ChildWrapper {
        self.child.as_mut()
    }

    /// Return the direct child's status once it has exited.
    pub(super) fn poll(&mut self) -> Result<Option<ExitStatus>, ExecutionError> {
        if self.status.is_none() {
            self.status = self.child.try_wait().map_err(ExecutionError::Wait)?;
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
        if matches!(self.poll(), Ok(Some(_))) {
            return;
        }
        self.kill();
        let deadline = Instant::now() + REAP_LIMIT;
        while matches!(self.poll(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
    }
}

#[cfg(unix)]
pub(super) mod unix {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

    pub(super) const SIGNALS: [i32; 4] = [SIGINT, SIGQUIT, SIGTERM, SIGHUP];

    /// Report whether the terminal also delivers this signal to a shared group.
    pub(in crate::execution) fn from_terminal(signal: i32) -> bool {
        matches!(signal, SIGINT | SIGQUIT)
    }

    /// Read the inherited disposition where the platform exposes it safely.
    pub(super) fn ignored(signal: i32) -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                let mask = status
                    .lines()
                    .find_map(|line| line.strip_prefix("SigIgn:"))?;
                u64::from_str_radix(mask.trim(), 16).ok()
            })
            .zip(u32::try_from(signal - 1).ok())
            .is_some_and(|(mask, bit)| mask >> bit & 1 == 1)
    }
}

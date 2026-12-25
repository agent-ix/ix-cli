// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::ffi::{OsStr, OsString};
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::Instant;

use ix_module::protocol::CANCEL_GRACE;
use ix_trace_rs::implements;

use super::error::ExecutionError;
use super::registry::ModuleRoute;
use super::supervise::{ChildScope, POLL, Supervised, Supervision};

impl ModuleRoute<'_> {
    /// Run a passthrough route with native arguments and inherited streams.
    ///
    /// The returned status belongs to the direct child, including after a
    /// forwarded signal.
    ///
    /// # Errors
    ///
    /// Returns the authority's denial, a spawn failure or a supervision failure.
    #[implements(
        "FR-047-AC-8",
        "FR-049-AC-5",
        "FR-049-AC-12",
        "FR-049-AC-13",
        "FR-049-AC-15",
        "FR-052-AC-4"
    )]
    pub fn run_passthrough(
        &self,
        args: &[&OsStr],
        environment: Vec<(OsString, OsString)>,
        supervision: &Supervision,
    ) -> Result<ExitStatus, ExecutionError> {
        self.passthrough(args, environment, supervision, Lifetime::Child)
    }

    /// Run a passthrough route that may leave no process behind.
    ///
    /// The child leads its own process group whatever `supervision` selects, so it
    /// cannot read from the terminal. When it exits, the rest of the group is
    /// terminated, and killed after the contract's cancellation grace.
    ///
    /// # Errors
    ///
    /// Returns the authority's denial, a spawn failure or a supervision failure.
    #[implements("FR-137-AC-3", "FR-137-AC-5")]
    pub fn run_passthrough_contained(
        &self,
        args: &[&OsStr],
        environment: Vec<(OsString, OsString)>,
        supervision: &Supervision,
    ) -> Result<ExitStatus, ExecutionError> {
        self.passthrough(args, environment, supervision, Lifetime::Group)
    }

    fn passthrough(
        &self,
        args: &[&OsStr],
        environment: Vec<(OsString, OsString)>,
        supervision: &Supervision,
        lifetime: Lifetime,
    ) -> Result<ExitStatus, ExecutionError> {
        let scope = match lifetime {
            Lifetime::Child => supervision.passthrough,
            Lifetime::Group => ChildScope::Owned,
        };
        let mut child = self.launch(|entrypoint| {
            let mut command = Command::new(entrypoint);
            command.args(args).env_clear().envs(environment);
            Supervised::spawn(command, scope, &supervision.interrupts)
        })?;
        let mut deadline = None;
        loop {
            if let Some(status) = child.poll()? {
                if deadline.is_some() {
                    // A signal applies to the whole owned tree.
                    child.kill();
                } else if lifetime == Lifetime::Group {
                    child.stop(CANCEL_GRACE, |wait| {
                        // A signal that arrives now still interrupts the run.
                        let _ = supervision.interrupts.take();
                        thread::sleep(wait);
                    })?;
                }
                return Ok(status);
            }
            if let Some(signal) = supervision.interrupts.take()
                && forwards(scope, signal)
            {
                child.signal(signal);
                deadline.get_or_insert_with(|| Instant::now() + CANCEL_GRACE);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                child.kill();
            }
            thread::sleep(POLL);
        }
    }
}

/// How long the processes of a passthrough run may last.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Lifetime {
    /// The run ends with the direct child. Others in its group may continue.
    Child,
    /// The run ends with the child's whole group.
    Group,
}

fn forwards(scope: ChildScope, signal: i32) -> bool {
    #[cfg(unix)]
    let delivered = super::supervise::unix::from_terminal(signal);
    #[cfg(not(unix))]
    let delivered = {
        let _ = signal;
        true
    };
    scope == ChildScope::Owned || !delivered
}

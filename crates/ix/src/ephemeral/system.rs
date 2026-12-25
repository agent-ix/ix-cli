// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The effects of a throwaway environment as supervised child processes (FR-185).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::Executor;

use super::redact::Redactor;
use super::session::{Environment, Failure};

const STEP: Duration = Duration::from_millis(100);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const GRACE: Duration = Duration::from_secs(30);
const DELETE_LIMIT: Duration = Duration::from_secs(600);

/// Variables that every child of one environment receives.
pub(super) type Variables = Vec<(&'static str, OsString)>;

/// The real environment.
pub(super) struct System<'a, E: Executor> {
    pub(super) ix: PathBuf,
    pub(super) variables: Variables,
    pub(super) profile: String,
    pub(super) command: Vec<OsString>,
    pub(super) deadline: Option<Instant>,
    pub(super) interrupts: &'a E,
    pub(super) logs: PathBuf,
}

impl<E: Executor> System<'_, E> {
    fn stage(&self, arguments: &[&str]) -> Result<(), Failure> {
        let mut command = Command::new(&self.ix);
        command.args(arguments);
        self.bounded(command)
    }

    fn bounded(&self, mut command: Command) -> Result<(), Failure> {
        command.envs(self.variables.iter().cloned());
        supervise(command, self.deadline, &|| {
            self.interrupts.check_cancelled().is_err()
        })
    }

    fn kubectl(&self, arguments: &[&str]) -> Result<Vec<u8>, Failure> {
        let output = Command::new("kubectl")
            .envs(self.variables.iter().cloned())
            .arg("--request-timeout=30s")
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .map_err(|_| Failure::Unavailable)?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(Failure::Unavailable)
        }
    }

    fn save(&self, redactor: &Redactor, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        let text = redactor.clean(&String::from_utf8_lossy(bytes));
        fs::write(self.logs.join(name), text).map_err(|_| Failure::Unavailable)
    }
}

impl<E: Executor> Environment for System<'_, E> {
    fn create(&mut self) -> Result<(), Failure> {
        self.stage(&["local", "init"])
    }

    fn deploy(&mut self) -> Result<(), Failure> {
        self.stage(&["local", "up", "--profile", &self.profile])
    }

    fn run(&mut self) -> Result<(), Failure> {
        let (program, arguments) = self.command.split_first().ok_or(Failure::Unavailable)?;
        let mut command = Command::new(program);
        command.args(arguments);
        self.bounded(command)
    }

    fn collect(&mut self) -> Result<(), Failure> {
        // Without the Secret values nothing can be cleaned, so nothing is saved.
        let secrets = self.kubectl(&["get", "secrets", "-A", "-o", "json"])?;
        let redactor = Redactor::from_secrets(&secrets).ok_or(Failure::Unavailable)?;
        fs::create_dir_all(&self.logs).map_err(|_| Failure::Unavailable)?;
        let status = self.kubectl(&["get", "pods", "-A", "-o", "wide"])?;
        self.save(&redactor, "pods.txt", &status)?;
        let names = self.kubectl(&[
            "get",
            "pods",
            "-A",
            "-o",
            "jsonpath={range .items[*]}{.metadata.namespace} {.metadata.name}{\"\\n\"}{end}",
        ])?;
        for (namespace, pod) in String::from_utf8_lossy(&names)
            .lines()
            .filter_map(|line| line.split_once(' '))
        {
            // A pod without logs must not stop the rest.
            if let Ok(log) = self.kubectl(&[
                "logs",
                "-n",
                namespace,
                pod,
                "--all-containers",
                "--tail=1000",
            ]) {
                self.save(&redactor, &format!("{namespace}_{pod}.log"), &log)?;
            }
        }
        Ok(())
    }

    fn delete(&mut self) -> Result<(), Failure> {
        delete(&self.ix, &self.variables)
    }
}

/// Delete the cluster that the variables select. Interrupts do not stop it.
pub(super) fn delete(ix: &Path, variables: &Variables) -> Result<(), Failure> {
    let mut command = Command::new(ix);
    command
        .args(["local", "cluster", "down", "--yes"])
        .envs(variables.iter().cloned());
    supervise(command, Instant::now().checked_add(DELETE_LIMIT), &|| false)
}

/// Run one child in its own process group until it ends, is interrupted or runs out of time.
fn supervise(
    mut command: Command,
    deadline: Option<Instant>,
    interrupted: &dyn Fn() -> bool,
) -> Result<(), Failure> {
    if interrupted() {
        return Err(Failure::Interrupted);
    }
    command.stdin(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
    loop {
        if let Some(status) = child.try_wait().map_err(|_| Failure::Unavailable)? {
            return match status.code() {
                Some(0) => Ok(()),
                code => Err(Failure::Exited(
                    code.and_then(|code| u8::try_from(code).ok()).unwrap_or(1),
                )),
            };
        }
        let stopped = if interrupted() {
            Some(Failure::Interrupted)
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Some(Failure::TimedOut)
        } else {
            None
        };
        if let Some(failure) = stopped {
            stop(&mut child);
            return Err(failure);
        }
        thread::sleep(STEP);
    }
}

/// Ask the child's group to end, then force it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop(child: &mut Child) {
    use rustix::process::{Pid, Signal, kill_process_group};

    let group = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    // A group that already ended needs no signal.
    if let Some(group) = group {
        let _ = kill_process_group(group, Signal::TERM);
    }
    let end = Instant::now() + GRACE;
    while Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
        thread::sleep(STEP);
    }
    if let Some(group) = group {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = child.wait();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

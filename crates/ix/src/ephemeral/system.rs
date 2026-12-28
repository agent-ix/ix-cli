// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The effects of a throwaway environment as supervised child processes (FR-185).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::{CommandRequest, Executor, Program};
use ix_trace_rs::implements;

use super::record::Claim;
use super::session::{Environment, Failure, Remaining};
use super::teardown::{self, Places};
use crate::deployment::DATA_VARIABLES;
use ix_cluster::Redactor;

const STEP: Duration = Duration::from_millis(100);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const GRACE: Duration = Duration::from_secs(30);
const KUBECTL_LIMIT: Duration = Duration::from_secs(60);

/// Variables that every child of one environment receives.
pub(super) type Variables = Vec<(&'static str, OsString)>;

/// The real environment.
pub(super) struct System<'a, E: Executor> {
    pub(super) claim: Claim,
    pub(super) places: Places<'a>,
    pub(super) ix: PathBuf,
    /// Options that every `ix` stage receives before its route.
    pub(super) options: Vec<&'static str>,
    pub(super) variables: Variables,
    /// Leave the identity service out of the cluster.
    pub(super) skip_auth: bool,
    pub(super) profile: String,
    pub(super) command: Vec<OsString>,
    pub(super) deadline: Option<Instant>,
    pub(super) interrupts: &'a E,
    /// Reads the cluster for the diagnostics. No interrupt of the run cancels it.
    pub(super) reader: &'a dyn Executor,
    pub(super) logs: PathBuf,
}

impl<E: Executor> System<'_, E> {
    /// A child that can reach only this environment.
    #[implements("FR-185-AC-8")]
    pub(super) fn child(&self, program: &OsStr) -> Command {
        let mut command = Command::new(program);
        command.envs(self.variables.iter().cloned());
        // The recorded address is in DOCKER_HOST, which a context would override.
        for name in DATA_VARIABLES.iter().chain(&["DOCKER_CONTEXT"]) {
            command.env_remove(name);
        }
        command
    }

    /// One `ix` stage of the run.
    #[implements("FR-185-AC-8")]
    pub(super) fn stage(&self, arguments: &[&str]) -> Command {
        let mut command = self.child(self.ix.as_os_str());
        command.args(&self.options).args(arguments);
        command
    }

    /// The stage that creates the cluster.
    #[implements("FR-185-AC-8")]
    pub(super) fn init(&self) -> Command {
        let mut command = self.stage(&["local", "init"]);
        if self.skip_auth {
            command.arg("--skip-auth");
        }
        command
    }

    fn bounded(&self, command: Command) -> Result<(), Failure> {
        supervise(command, self.deadline, &|| {
            self.interrupts.check_cancelled().is_err()
        })
    }

    /// Read from the cluster.
    fn kubectl(&self, arguments: &[&str]) -> Result<Vec<u8>, Failure> {
        let mut args = vec![OsString::from("--request-timeout=30s")];
        args.extend(arguments.iter().map(OsString::from));
        let result = self
            .reader
            .execute(CommandRequest {
                program: Program::Kubectl,
                args: &args,
                input: &[],
                docker_host: None,
                kubeconfig: Some(self.claim.kubeconfig().as_os_str()),
                timeout: KUBECTL_LIMIT,
            })
            .map_err(|_| Failure::Unavailable)?;
        if result.code == Some(0) {
            Ok(result.stdout)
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
        self.bounded(self.init())
    }

    fn deploy(&mut self) -> Result<(), Failure> {
        self.bounded(self.stage(&["local", "up", "--profile", &self.profile]))
    }

    fn run(&mut self) -> Result<(), Failure> {
        let (program, arguments) = self.command.split_first().ok_or(Failure::Unavailable)?;
        let mut command = self.child(program);
        command.args(arguments);
        self.bounded(command)
    }

    #[implements("FR-185-AC-5")]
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

    fn delete(&mut self) -> Result<(), Remaining> {
        teardown::remove(&mut self.claim, &self.places)
    }
}

/// Run one child in its own process group until it ends, is interrupted or runs out of time.
#[implements("FR-185-AC-2")]
pub(super) fn supervise(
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

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! `ix local ephemeral`: run a command in a throwaway cluster (FR-185).

mod record;
mod session;
mod system;
mod teardown;

#[cfg(test)]
#[path = "ephemeral/tests.rs"]
mod tests;

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::ArgMatches;
use ix_cluster::{
    Cancellation, Cluster, Error, ErrorCode, Executor as _, HostPorts, Program, SystemExecutor,
    Target,
};
use ix_config::{ConfigRoots, Origin};
use ix_trace_rs::implements;

use crate::cluster::Ambient;
use crate::config::invocation_roots;
use crate::deployment::cluster_data_directory;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use record::{Claim, PREFIX, Record};
use session::{Event, Failure, Session};
use system::{System, Variables};
use teardown::Places;

fn failed(message: &str) -> Error {
    Error::new(ErrorCode::Failed, message)
}

fn home_directory() -> Result<PathBuf, Error> {
    home::home_dir().ok_or_else(|| failed("Could not resolve the home directory."))
}

fn records(home: &Path) -> PathBuf {
    home.join(".cache/ix/ephemeral")
}

fn unique_name() -> Result<String, Error> {
    let mut bytes = [0_u8; 6];
    getrandom::fill(&mut bytes).map_err(|_| failed("Could not choose a cluster name."))?;
    Ok(bytes
        .iter()
        .fold(PREFIX.to_owned(), |name, byte| format!("{name}{byte:02x}")))
}

/// Variables that select the recorded cluster, its programs and the configuration of the run.
#[implements("FR-185-AC-8", "FR-216-AC-6")]
fn selection(
    claim: &Claim,
    roots: &ConfigRoots,
    ports: HostPorts,
    search_path: OsString,
) -> Variables {
    let name = &claim.record.name;
    let mut variables: Variables = vec![
        ("PATH", search_path),
        ("IX_KIND_CLUSTER_NAME", name.into()),
        ("KUBECONFIG", claim.kubeconfig().into_os_string()),
        ("DOCKER_HOST", (&claim.record.endpoint).into()),
        ("IX_KUBE_CONTEXT", format!("kind-{name}").into()),
        ("IX_CLUSTER_HTTP_PORT", ports.http().to_string().into()),
        ("IX_CLUSTER_HTTPS_PORT", ports.https().to_string().into()),
        (
            "IX_CLUSTER_HTTP_URL",
            format!("http://127.0.0.1:{}", ports.http()).into(),
        ),
        (
            "IX_CLUSTER_HTTPS_URL",
            format!("https://127.0.0.1:{}", ports.https()).into(),
        ),
    ];
    // The default root needs no variable, and a variable would move its cache.
    if matches!(roots.user_origin(), Origin::Flag | Origin::Environment(_)) {
        variables.push(("IX_CONFIG_ROOT", roots.user().into()));
    }
    variables
}

fn report(name: &str, event: Event) {
    let text = match event {
        Event::Entered(state) => state.as_str().to_owned(),
        Event::Failed(state, failure) => format!("{} failed: {failure:?}", state.as_str()),
        Event::Diagnostics { saved: true } => "diagnostics saved".to_owned(),
        Event::Diagnostics { saved: false } => "diagnostics not saved".to_owned(),
        Event::Remaining(remaining) => format!("not deleted: {remaining}"),
    };
    // A closed standard error must not stop teardown.
    let _ = writeln!(io::stderr(), "ephemeral {name}: {text}");
}

/// Whether a cluster name belongs to a throwaway run.
pub(crate) fn is_throwaway(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// Create, deploy, run and delete.
#[implements("FR-185-AC-1", "FR-088-AC-5", "FR-216-AC-8")]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let profile = args
        .get_one::<String>("profile")
        .cloned()
        .ok_or(HostError::InvalidInvocation("A profile is required."))?;
    let command = args
        .get_many::<OsString>("command")
        .ok_or(HostError::InvalidInvocation("A command is required."))?
        .cloned()
        .collect::<Vec<_>>();
    let deadline = args
        .get_one::<u64>("timeout")
        .map(|seconds| {
            Instant::now()
                .checked_add(Duration::from_secs(*seconds))
                .ok_or(HostError::InvalidInvocation("The time limit is too large."))
        })
        .transpose()?;
    let roots = invocation_roots(args)?;
    let home = home_directory()?;
    let ports = HostPorts::resolve(Some("auto"), Some("auto"))?;
    let name = unique_name()?;
    let ix = env::current_exe().map_err(|_| failed("Could not locate ix."))?;
    // Interrupt handlers are in place before anything needs teardown.
    let interrupts = SystemExecutor::process()?;
    // The programs are in place before anything is created.
    let search_path = match interrupts.search_path(deadline) {
        Err(error) if error.code() == ErrorCode::Timeout => {
            // The status alone tells a caller about the time limit.
            let _ = HostError::from(error).write(output.terminal);
            return Ok(ExitCode::from(Failure::TimedOut.exit_code()));
        }
        result => result?,
    };
    let ambient = Ambient::capture()?;
    let target = Target::try_new(Some(OsStr::new(&name)))?;
    let record = {
        let cluster = Cluster::connect(&interrupts, target, ambient.environment())?;
        Record {
            name: name.clone(),
            endpoint: cluster.endpoint().to_owned(),
            daemon: cluster.daemon_id().to_owned(),
            node_image: None,
        }
    };
    let claim = record::reserve(&records(&home), record)
        .map_err(|_| failed("Could not record the throwaway cluster."))?;
    let logs = args
        .get_one::<PathBuf>("logs-dir")
        .cloned()
        .unwrap_or_else(|| PathBuf::from(format!("{name}-logs")));
    let environment = System {
        variables: selection(&claim, &roots, ports, search_path),
        claim,
        places: Places {
            locks: ambient.locks(),
            data: &cluster_data_directory(&home, &name),
        },
        ix,
        options: if args.get_flag("no-project-config") {
            vec!["--no-project-config"]
        } else {
            Vec::new()
        },
        skip_auth: args.get_flag("skip-auth"),
        profile,
        command,
        deadline,
        interrupts: &interrupts,
        reader: &SystemExecutor::new(Cancellation::default()),
        logs,
    };
    let outcome = Session::new(environment, args.get_flag("keep"), |event| {
        report(&name, event);
    })
    .drive();
    output.command_failed = outcome.command_failed();
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Delete the recorded clusters that no run owns.
#[implements("FR-185-AC-4", "FR-185-AC-6", "FR-185-AC-7", "FR-216-AC-8")]
pub(crate) fn cleanup(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let home = home_directory()?;
    let ambient = Ambient::capture()?;
    let claims = record::orphans(&records(&home))
        .map_err(|_| failed("Could not read the ownership records."))?;
    // An interrupt ends a download at once, and the removals before the next cluster.
    let interrupts = SystemExecutor::process()?;
    if !claims.is_empty() {
        interrupts.obtain(Program::Kind)?;
    }
    let mut exit = ExitCode::SUCCESS;
    for mut claim in claims {
        interrupts.check_cancelled()?;
        let places = Places {
            locks: ambient.locks(),
            data: &cluster_data_directory(&home, &claim.record.name),
        };
        let line = match teardown::remove(&mut claim, &places) {
            Ok(()) => format!("{}: deleted\n", claim.record.name),
            Err(remaining) => {
                exit = ExitCode::FAILURE;
                format!("{}: not deleted: {remaining}\n", claim.record.name)
            }
        };
        write_output(output.stdout, line.as_bytes())?;
    }
    Ok(exit)
}

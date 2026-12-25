// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! `ix local ephemeral`: run a command in a throwaway cluster (FR-185).

mod record;
mod redact;
mod session;
mod system;

#[cfg(test)]
#[path = "ephemeral/tests.rs"]
mod tests;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::ArgMatches;
use ix_cluster::{Error, ErrorCode, HostPorts, SystemExecutor};

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use record::{Claim, PREFIX, Record};
use session::{Event, Session, State};
use system::{System, Variables};

fn failed(message: &str) -> Error {
    Error::new(ErrorCode::Failed, message)
}

fn records() -> Result<PathBuf, Error> {
    Ok(home::home_dir()
        .ok_or_else(|| failed("Could not resolve the home directory."))?
        .join(".cache/ix/ephemeral"))
}

fn unique_name() -> Result<String, Error> {
    let mut bytes = [0_u8; 6];
    getrandom::fill(&mut bytes).map_err(|_| failed("Could not choose a cluster name."))?;
    Ok(bytes
        .iter()
        .fold(PREFIX.to_owned(), |name, byte| format!("{name}{byte:02x}")))
}

/// Variables that select the recorded cluster.
fn selection(claim: &Claim) -> Variables {
    let mut variables: Variables = vec![
        ("IX_KIND_CLUSTER_NAME", claim.record.name.clone().into()),
        ("KUBECONFIG", claim.kubeconfig().into_os_string()),
    ];
    if let Some(host) = &claim.record.docker_host {
        variables.push(("DOCKER_HOST", host.into()));
    }
    if let Some(context) = &claim.record.docker_context {
        variables.push(("DOCKER_CONTEXT", context.into()));
    }
    variables
}

fn report(name: &str, event: Event) {
    let text = match event {
        Event::Entered(state) => state.as_str().to_owned(),
        Event::Failed(state, failure) => format!("{} failed: {failure:?}", state.as_str()),
        Event::Diagnostics { saved: true } => "diagnostics saved".to_owned(),
        Event::Diagnostics { saved: false } => "diagnostics not saved".to_owned(),
    };
    // A closed standard error must not stop teardown.
    let _ = writeln!(io::stderr(), "ephemeral {name}: {text}");
}

/// Create, deploy, run and delete.
pub(crate) fn run(args: &ArgMatches) -> Result<ExitCode, HostError> {
    let variable = |name| {
        env::var(name)
            .ok()
            .filter(|value: &String| !value.is_empty())
    };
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
    let ports = HostPorts::resolve(Some("auto"), Some("auto"))?;
    let name = unique_name()?;
    let ix = env::current_exe().map_err(|_| failed("Could not locate ix."))?;
    // Interrupt handlers are in place before anything needs teardown.
    let interrupts = SystemExecutor::process()?;
    let claim = record::reserve(
        &records()?,
        Record {
            name: name.clone(),
            docker_host: variable("DOCKER_HOST"),
            docker_context: variable("DOCKER_CONTEXT"),
        },
    )
    .map_err(|_| failed("Could not record the throwaway cluster."))?;
    let logs = args
        .get_one::<PathBuf>("logs-dir")
        .cloned()
        .unwrap_or_else(|| PathBuf::from(format!("{name}-logs")));
    let mut variables = selection(&claim);
    variables.extend([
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
    ]);
    let environment = System {
        ix,
        variables,
        profile,
        command,
        deadline,
        interrupts: &interrupts,
        logs,
    };
    let outcome = Session::new(environment, args.get_flag("keep"), |event| {
        report(&name, event);
    })
    .drive();
    if outcome.end == State::Deleted {
        claim
            .release()
            .map_err(|_| failed("Could not remove the ownership record."))?;
    }
    Ok(match outcome.failure {
        Some((_, failure)) => ExitCode::from(failure.exit_code()),
        None if outcome.end == State::Leftover => ExitCode::FAILURE,
        None => ExitCode::SUCCESS,
    })
}

/// Delete the recorded clusters that no run owns.
pub(crate) fn cleanup(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let ix = env::current_exe().map_err(|_| failed("Could not locate ix."))?;
    let claims = record::orphans(&records()?)
        .map_err(|_| failed("Could not read the ownership records."))?;
    let mut remaining = 0_usize;
    for claim in claims {
        let deleted = system::delete(&ix, &selection(&claim)).is_ok() && claim.release().is_ok();
        remaining += usize::from(!deleted);
        let state = if deleted { "deleted" } else { "not deleted" };
        let line = format!("{}: {state}\n", claim.record.name);
        write_output(output.stdout, line.as_bytes())?;
    }
    Ok(if remaining == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

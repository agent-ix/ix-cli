// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native local identity route composition.

mod accounts;
mod admin;
mod kube;
mod settings;

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cluster::{Cluster, Environment, Executor, SystemExecutor, Target};
use ix_config::LocalIngress;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, ListingRow};

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    Invalid,
    Denied,
    Unavailable,
    Missing,
    Policy,
    Conflict,
    Protocol,
    Failed,
    Interrupted,
    Unresolved,
}

impl Code {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "identity_invalid",
            Self::Denied => "identity_denied",
            Self::Unavailable => "identity_unavailable",
            Self::Missing => "identity_missing",
            Self::Policy => "identity_policy",
            Self::Conflict => "identity_conflict",
            Self::Protocol => "identity_protocol",
            Self::Failed => "identity_failed",
            Self::Interrupted => "identity_interrupted",
            Self::Unresolved => "identity_unresolved",
        }
    }

    pub(crate) fn exit(self) -> ExitCode {
        match self {
            Self::Invalid => ExitCode::from(2),
            Self::Interrupted => ExitCode::from(130),
            _ => ExitCode::FAILURE,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Failure {
    pub(crate) code: Code,
    message: &'static str,
}

impl Failure {
    const fn new(code: Code, message: &'static str) -> Self {
        Self { code, message }
    }

    const fn invalid(message: &'static str) -> Self {
        Self::new(Code::Invalid, message)
    }

    const fn protocol() -> Self {
        Self::new(
            Code::Protocol,
            "The identity provider returned an invalid result.",
        )
    }

    const fn missing_provider() -> Self {
        Self::new(
            Code::Unavailable,
            "This operation requires an admitted local identity provider for its tenant, transport and policy.",
        )
    }
}

struct Report {
    summary: &'static str,
    fields: Vec<(&'static str, String)>,
    disclose: Option<SecretValue>,
    status: Option<Failure>,
}

impl Report {
    fn new(summary: &'static str) -> Self {
        Self {
            summary,
            fields: Vec::new(),
            disclose: None,
            status: None,
        }
    }

    fn field(&mut self, name: &'static str, value: impl Into<String>) {
        self.fields.push((name, value.into()));
    }
}

fn text(args: &ArgMatches, name: &str) -> Option<&str> {
    args.get_one::<String>(name).map(String::as_str)
}

fn required<'a>(args: &'a ArgMatches, name: &str) -> Result<&'a str, Failure> {
    text(args, name).ok_or_else(|| Failure::invalid("A required identity argument is missing."))
}

#[implements("FR-095-AC-3", "FR-095-AC-4")]
pub(crate) fn run(
    route: &[&str],
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let request = match route {
        ["reset-admin"] => Operation::Recover(admin::Selector::parse(text(args, "user"))?),
        ["kubeconfig", "issue"] => Operation::Issue(kube::Issue::parse(args)?),
        ["config", route @ ..] if route != ["email", "test"] => {
            Operation::Settings(settings::Request::parse(route, args)?)
        }
        _ => Operation::Account(accounts::Request::parse(route, args)?),
    };
    let executor = SystemExecutor::process()?;
    let report = match request {
        Operation::Account(request) => accounts::run(request, &mut accounts::Unadmitted, || {
            protected_input(&executor)
        })?,
        operation => {
            let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
            let home = home::home_dir().ok_or_else(|| {
                Failure::new(
                    Code::Unavailable,
                    "The cluster lock directory is unavailable.",
                )
            })?;
            let lock_root = home.join(".cache/ix/cluster-locks");
            let docker_context = env::var_os("DOCKER_CONTEXT").filter(|value| !value.is_empty());
            let docker_host = env::var_os("DOCKER_HOST").filter(|value| !value.is_empty());
            let kubeconfig = env::var_os("KUBECONFIG").filter(|value| !value.is_empty());
            let cluster = Cluster::connect(
                &executor,
                target,
                Environment {
                    docker_context: docker_context.as_deref(),
                    docker_host: docker_host.as_deref(),
                    kubeconfig: kubeconfig.as_deref(),
                    lock_root: &lock_root,
                },
            )?;
            let context = cluster.context()?;
            context.require_inline_auth()?;
            let client = kube::Client::new(&executor, &context);
            match operation {
                Operation::Recover(selector) => {
                    let _lease = cluster.lease()?;
                    let local = crate::cluster::snapshot(args)?;
                    let ingress = LocalIngress::resolve(&local, &|name| env::var_os(name))?;
                    let domain = ingress.hosts.first().ok_or_else(|| {
                        Failure::invalid("Recovery requires a configured internal domain.")
                    })?;
                    admin::recover(&client, selector, domain)?
                }
                Operation::Issue(request) => request.issue(&client)?,
                Operation::Settings(request) => {
                    let _lease = if request.mutates() {
                        Some(cluster.lease()?)
                    } else {
                        None
                    };
                    settings::run(request, &client, || protected_input(&executor))?
                }
                Operation::Account(_) => return Err(Failure::protocol().into()),
            }
        }
    };
    render(route, report, output)
}

enum Operation {
    Recover(Option<admin::Selector>),
    Issue(kube::Issue),
    Settings(settings::Request),
    Account(accounts::Request),
}

#[implements("FR-104-AC-1", "FR-104-AC-3")]
fn render(
    route: &[&str],
    report: Report,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let title = format!("ix local auth {}", route.join(" "));
    let rows = report
        .fields
        .iter()
        .map(|(name, value)| ListingRow::Info(name, value))
        .collect::<Vec<_>>();
    let text = output.renderer.listing(
        &title,
        if report.status.is_some() {
            FrameStatus::Failed
        } else {
            FrameStatus::Passed
        },
        &[],
        &rows,
        Some(Completion::Success(report.summary)),
    );
    let exit = write_output(output.stdout, text.as_bytes())?;
    if let Some(status) = report.status {
        return Err(status.into());
    }
    if let Some(secret) = report.disclose {
        output
            .terminal
            .explicit_secret("Generated password", secret.expose_secret())
            .map_err(HostError::OutputWrite)?;
    }
    Ok(exit)
}

#[cfg(unix)]
#[implements("FR-104-AC-2")]
fn protected_input(executor: &impl Executor) -> Result<zeroize::Zeroizing<String>, Failure> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::io::{IsTerminal as _, Read};
    use std::os::fd::AsFd as _;
    use zeroize::Zeroizing;

    const MAX: usize = 16 * 1024;
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(Failure::invalid(
            "Supply the credential through a protected stdin pipe.",
        ));
    }
    let mut poll_fds = [PollFd::new(
        stdin.as_fd(),
        PollFlags::POLLIN | PollFlags::POLLHUP,
    )];
    let mut bytes = Zeroizing::new(Vec::new());
    let mut chunk = Zeroizing::new([0_u8; 4096]);
    let mut source = stdin.lock();
    loop {
        if executor.check_cancelled().is_err() {
            return Err(Failure::new(
                Code::Interrupted,
                "Credential input was interrupted.",
            ));
        }
        match poll(&mut poll_fds, PollTimeout::from(50_u8)) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => return Err(Failure::invalid("Protected stdin could not be read.")),
            Ok(_) => {}
        }
        let count = source
            .read(&mut chunk[..])
            .map_err(|_| Failure::invalid("Protected stdin could not be read."))?;
        if count == 0 {
            break;
        }
        let next = chunk
            .get(..count)
            .filter(|_| bytes.len() + count <= MAX)
            .ok_or_else(|| Failure::invalid("Protected stdin exceeds the input limit."))?;
        bytes.extend_from_slice(next);
    }
    let value = std::str::from_utf8(&bytes)
        .map_err(|_| Failure::invalid("Protected stdin must be UTF-8."))?;
    Ok(Zeroizing::new(value.to_owned()))
}

#[cfg(not(unix))]
fn protected_input(_: &impl Executor) -> Result<zeroize::Zeroizing<String>, Failure> {
    Err(Failure::new(
        Code::Unavailable,
        "Protected identity input requires Unix.",
    ))
}

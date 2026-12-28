// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native local identity route composition.

mod accounts;
mod admin;
mod events;
#[cfg(test)]
mod fixture;
mod kube;
mod principal;
mod rotation;
mod settings;

pub(crate) use admin::BootstrapReport;
pub(crate) use admin::{admit_render, seed_admin_observed};
pub(crate) use events::{IdentityCompletion, IdentityEvent};
pub(crate) use principal::OpenApi;

use std::borrow::Cow;
use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cluster::{Cluster, Executor, SystemExecutor, Target};
use ix_config::LocalIngress;
use ix_lifecycle::EventSink;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind};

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
    NotProvisioned,
    RotationForbidden,
    RotationConflict,
    RemovalTimeout,
    RecreateTimeout,
    ReissueFailed,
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
            Self::NotProvisioned => "identity_not_found",
            Self::RotationForbidden => "rotation_forbidden",
            Self::RotationConflict => "rotation_conflict",
            Self::RemovalTimeout => "removal_timeout",
            Self::RecreateTimeout => "recreate_timeout",
            Self::ReissueFailed => "reissue_failed",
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
    message: Cow<'static, str>,
}

impl Failure {
    const fn new(code: Code, message: &'static str) -> Self {
        Self {
            code,
            message: Cow::Borrowed(message),
        }
    }

    /// A diagnostic composed by the host, never from unchecked provider text.
    fn described(code: Code, message: String) -> Self {
        Self {
            code,
            message: Cow::Owned(message),
        }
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
    temporary_admin_password: Option<SecretValue>,
    disclose: Option<SecretValue>,
    status: Option<Failure>,
}

impl Report {
    fn new(summary: &'static str) -> Self {
        Self {
            summary,
            fields: Vec::new(),
            temporary_admin_password: None,
            disclose: None,
            status: None,
        }
    }

    fn field(&mut self, name: &'static str, value: impl Into<String>) {
        self.fields.push((name, value.into()));
    }
}

fn text<'a>(args: &'a ArgMatches, name: &str) -> Option<&'a str> {
    args.get_one::<String>(name).map(String::as_str)
}

fn required<'a>(args: &'a ArgMatches, name: &str) -> Result<&'a str, Failure> {
    text(args, name).ok_or_else(|| Failure::invalid("A required identity argument is missing."))
}

pub(crate) fn run_observed(
    route: &[&str],
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<IdentityEvent>,
) -> Result<ExitCode, HostError> {
    let mut events = events::Events::new(sink);
    let interactive = crate::cluster::has_prompt(args);
    let report = run_operation(
        route,
        args,
        &mut events,
        interactive,
        |question, executor| confirm(question, executor, output),
    );
    let error = match &report {
        Ok(report) => report.status.as_ref().map(|error| error.code.as_str()),
        Err(error) => Some(error.stable_code()),
    };
    events.finish(error);
    render(
        &format!("ix local auth {}", route.join(" ")),
        report?,
        output,
    )
}

fn run_operation(
    route: &[&str],
    args: &ArgMatches,
    events: &mut events::Events<'_>,
    interactive: bool,
    ask: impl FnOnce(&str, &SystemExecutor) -> Result<bool, Failure>,
) -> Result<Report, HostError> {
    let request = Operation::parse(route, args)?;
    if let Operation::Rotate(rotate) = &request {
        rotate.require_consent(interactive)?;
    }
    let executor = SystemExecutor::process()?;
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let ambient = crate::cluster::Ambient::capture()?;
    let cluster = Cluster::connect(&executor, target, ambient.environment())?;
    let context = cluster.identity_context()?;
    context.require_inline_auth()?;
    let client = kube::Client::new(&executor, &context);
    let mut report = match request {
        Operation::Account(request) => {
            accounts::run(request, &client, || protected_input(&executor), events)?
        }
        Operation::Recover(selector) => {
            let _lease = cluster.lease()?;
            let local = crate::cluster::snapshot(args)?;
            let ingress = LocalIngress::resolve(&local, &|name: &str| env::var_os(name))?;
            let domain = ingress.hosts.first().ok_or_else(|| {
                Failure::invalid("Recovery requires a configured internal domain.")
            })?;
            admin::recover_observed(&client, selector.as_ref(), domain, events)?
        }
        Operation::Issue(request) => request.issue(&client)?,
        Operation::Rotate(request) => request.run(
            &client,
            |question| ask(question, &executor),
            || cluster.lease().map_err(HostError::from),
        )?,
        Operation::Settings(request) => {
            let _lease = if request.mutates() {
                Some(cluster.lease()?)
            } else {
                None
            };
            settings::run(request, &client, || protected_input(&executor), events)?
        }
    };
    report.field("Cluster", cluster.target().name());
    Ok(report)
}

/// Ask one question whose default answer declines, until the invocation is cancelled.
fn confirm(
    question: &str,
    executor: &impl Executor,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<bool, Failure> {
    let answer = output.terminal.prompt_cancellable(
        Prompt {
            message: question,
            hint: None,
            kind: PromptKind::Confirm(false),
        },
        || executor.check_cancelled().is_err(),
    );
    executor.check_cancelled()?;
    answer
        .map(|answer| answer == PromptAnswer::Confirmed)
        .map_err(|_| Failure::new(Code::Failed, "Could not read the confirmation."))
}

enum Operation {
    Recover(Option<admin::Selector>),
    Issue(kube::Issue),
    Rotate(rotation::Rotate),
    Settings(settings::Request),
    Account(accounts::Request),
}

impl Operation {
    fn parse(route: &[&str], args: &ArgMatches) -> Result<Self, Failure> {
        Ok(match route {
            ["reset-admin"] => Self::Recover(admin::Selector::parse(text(args, "user"))?),
            ["kubeconfig", "issue"] => Self::Issue(kube::Issue::parse(args)?),
            ["kubeconfig", "rotate"] => Self::Rotate(rotation::Rotate::parse(args)?),
            ["config", route @ ..] => Self::Settings(settings::Request::parse(route, args)?),
            _ => Self::Account(accounts::Request::parse(route, args)?),
        })
    }
}

#[implements("FR-104-AC-1", "FR-104-AC-3")]
fn render(
    title: &str,
    report: Report,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let rows = report
        .fields
        .iter()
        .map(|(name, value)| ListingRow::Info(name, value))
        .collect::<Vec<_>>();
    let text = output.renderer.listing(
        title,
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
    if let Some(password) = report.temporary_admin_password {
        writeln!(output.stdout, "Temp password: {}", password.expose_secret())
            .and_then(|()| output.stdout.flush())
            .map_err(HostError::OutputWrite)?;
    }
    if let Some(secret) = report.disclose {
        output
            .terminal
            .explicit_secret("Generated password", secret.expose_secret())
            .map_err(HostError::OutputWrite)?;
    }
    Ok(exit)
}

/// Publish the confirmed bootstrap result after lifecycle completion.
///
/// `dns` holds the dnsmasq rules of the observed node address. A skipped identity stage
/// has no seed.
#[implements("FR-054-AC-5", "FR-055-AC-6", "FR-096-AC-1")]
pub(crate) fn render_bootstrap(
    cluster: &str,
    seed: Option<BootstrapReport>,
    dns: &[String],
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let seeded = seed.is_some();
    let mut report = seed.map_or_else(
        || Report::new("The cluster and its default releases are ready."),
        BootstrapReport::into_report,
    );
    report.field("Cluster", cluster);
    for rule in dns {
        report.field("dnsmasq", rule);
    }
    if dns.is_empty() {
        report.field("DNS", "No node address was observed.");
    }
    if seeded {
        report.field(
            "Next",
            "ix local auth kubeconfig issue --output ~/.kube/ix-local.yaml",
        );
        report.field("Then", "export KUBECONFIG=~/.kube/ix-local.yaml");
    }
    render("ix local init", report, output)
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

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use ix_trace_rs::trace;

    use super::*;

    #[test]
    #[trace("FR-095-AC-3", "FR-097-AC-1", "FR-104-AC-3")]
    fn all_shipped_identity_leaves_parse_to_typed_handlers()
    -> Result<(), Box<dyn std::error::Error>> {
        let tenant = "72c658aa-34a4-4d76-925a-dbe31d72c0ad";
        let cases: &[(&[&str], &[&str])] = &[
            (&["accept-invite"], &["fixture-token", "--generate"]),
            (&["config", "email", "disable"], &[]),
            (
                &["config", "email", "enable"],
                &[
                    "--smtp-host",
                    "smtp.example.test",
                    "--smtp-port",
                    "587",
                    "--smtp-user",
                    "mailer",
                    "--from",
                    "user@example.test",
                ],
            ),
            (&["config", "email", "show"], &[]),
            (&["config", "email", "test"], &["user@example.test"]),
            (&["config", "password-reset", "set"], &["disabled"]),
            (&["config", "password-reset", "show"], &[]),
            (&["config", "registration", "set"], &["invite_only"]),
            (&["config", "registration", "show"], &[]),
            (
                &["config", "social", "add"],
                &[
                    "fixture",
                    "--display-name",
                    "Fixture",
                    "--type",
                    "oidc",
                    "--client-id",
                    "fixture",
                    "--issuer",
                    "https://issuer.example.test",
                ],
            ),
            (&["config", "social", "list"], &[]),
            (&["config", "social", "remove"], &["fixture"]),
            (&["config", "social", "show"], &["fixture"]),
            (&["create-user"], &["user@example.test", "--tenant", tenant]),
            (&["invite"], &["user@example.test"]),
            (&["kubeconfig", "issue"], &["--output", "fixture.yaml"]),
            (&["kubeconfig", "rotate"], &["--force"]),
            (&["reset-admin"], &[]),
            (&["reset-user"], &["user@example.test"]),
            (
                &["rotate-password"],
                &[
                    "user@example.test",
                    "--current-password-stdin",
                    "--generate",
                ],
            ),
            (
                &["tenant", "add"],
                &["user@example.test", "--tenant", tenant],
            ),
            (&["tenant", "list"], &["user@example.test"]),
            (
                &["tenant", "remove"],
                &["user@example.test", "--tenant", tenant],
            ),
            (
                &["tenant", "set-default"],
                &["user@example.test", "--tenant", tenant],
            ),
            (&["uninvite"], &["user@example.test"]),
        ];
        for (route, input) in cases {
            let argv = ["ix", "local", "auth"]
                .into_iter()
                .chain(route.iter().copied())
                .chain(input.iter().copied());
            let matches = crate::routes::command().try_get_matches_from(argv)?;
            let mut leaf = &matches;
            for node in ["local", "auth"].into_iter().chain(route.iter().copied()) {
                leaf = leaf
                    .subcommand_matches(node)
                    .ok_or_else(|| io::Error::other("Missing native identity route."))?;
            }
            let _ = Operation::parse(route, leaf)?;
        }
        let matches = crate::routes::command().try_get_matches_from([
            "ix",
            "local",
            "admin-reset",
            "--user",
            "operator",
        ])?;
        let alias = matches
            .subcommand_matches("local")
            .and_then(|local| local.subcommand_matches("admin-reset"))
            .ok_or_else(|| io::Error::other("Missing admin-reset alias."))?;
        assert!(matches!(
            Operation::parse(&["reset-admin"], alias)?,
            Operation::Recover(Some(_))
        ));
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1", "FR-104-AC-2", "FR-104-AC-3")]
    fn email_test_rejects_an_invalid_recipient_before_cluster_access() {
        let args = [
            "ix",
            "local",
            "auth",
            "config",
            "email",
            "test",
            "invalid-synthetic-do-not-log",
        ]
        .map(OsString::from);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = crate::execute(
            &args,
            &crate::dispatch::BaseDistribution::new(&[]),
            &mut stdout,
            &mut stderr,
            &crate::terminal::Terminal::piped(),
        );
        assert_eq!(exit, ExitCode::from(2));
        assert_eq!(stdout.len(), 0);
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(stderr.contains("An email address is required."), "{stderr}");
        assert!(!stderr.contains("invalid-synthetic-do-not-log"));
    }
}

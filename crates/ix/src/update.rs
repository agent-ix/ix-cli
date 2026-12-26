// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Explicit updates and automatic notices for the running binary (FR-139 through FR-142).

pub(crate) mod check;
mod install;
pub(crate) mod owner;

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_config::ConfigRoots;
use ix_marketplace::{GitRevision, NativeFetcher};
use ix_trace_rs::implements;
use ix_ui::{DiagnosticFields, FrameStatus, Record, Severity};

use crate::LONG_VERSION;
use crate::config::{invocation_roots, print_listing, process_env};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use check::{CheckCache, CheckRecord, Policy, now};
pub(crate) use install::UpdateError;
use install::{RELEASES, install_command, reinstall_command};
use owner::{CargoInstall, Owner};

/// Limit for a head read that the operator asked for.
const EXPLICIT_LIMIT: Duration = Duration::from_secs(30);
/// Limit for a head read that delays an unrelated command.
const AUTOMATIC_LIMIT: Duration = Duration::from_secs(3);

const TITLE: &str = "ix update";

type Rows = Vec<(String, String)>;

/// Check or update the running installation through its owner.
#[implements(
    "FR-140-AC-1",
    "FR-140-AC-2",
    "FR-140-AC-3",
    "FR-140-AC-4",
    "FR-141-AC-4",
    "FR-047-AC-13",
    "FR-057-AC-1"
)]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let offline = check::offline(args);
    let mut rows = vec![("Installed".to_owned(), format!("ix {LONG_VERSION}"))];
    let install = match owner::current() {
        Owner::Cargo(install) => install,
        Owner::Pinned(_, pin) => {
            rows.push(("Owner".into(), format!("Cargo, pinned to {pin}")));
            return manual(output, &rows, "This installation keeps its pin.");
        }
        Owner::Unconfirmed(reason) => {
            rows.push(("Owner".into(), format!("unconfirmed, because {reason}")));
            rows.push(("Releases".into(), RELEASES.into()));
            return manual(output, &rows, "Update this installation manually.");
        }
    };
    rows.push(("Commit".into(), install.revision.as_str().into()));
    if args.get_flag("check") {
        if offline {
            return cached_check(&invocation_roots(args)?, &install, rows, output);
        }
        return live_check(&install, rows, output);
    }
    if offline {
        return Err(UpdateError::Offline.into());
    }
    if check::head(EXPLICIT_LIMIT).is_ok_and(|head| head == install.revision) {
        return print_listing(
            output,
            TITLE,
            FrameStatus::Passed,
            &rows,
            Some("IX is up to date."),
        );
    }
    let updated = install::install(&install)?;
    rows.push(("Updated commit".into(), updated.as_str().into()));
    print_listing(
        output,
        TITLE,
        FrameStatus::Passed,
        &rows,
        Some("IX is updated."),
    )?;
    command_line(
        output,
        "Return to the previous commit",
        &reinstall_command(&install.revision),
    )
}

fn manual(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    rows: &[(String, String)],
    summary: &str,
) -> Result<ExitCode, HostError> {
    print_listing(output, TITLE, FrameStatus::Passed, rows, Some(summary))?;
    command_line(output, "Install the latest commit", &install_command())
}

/// Write a command on its own unwrapped line, so that it can be copied.
fn command_line(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    label: &str,
    command: &str,
) -> Result<ExitCode, HostError> {
    write_output(output.stdout, format!("{label}:\n  {command}\n").as_bytes())
}

fn cached_check(
    roots: &ConfigRoots,
    install: &CargoInstall,
    mut rows: Rows,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let row = cached_candidate(roots, install)
        .unwrap_or_else(|| "no cached check for this commit".to_owned());
    rows.push(("Cached candidate".into(), row));
    print_listing(
        output,
        TITLE,
        FrameStatus::Passed,
        &rows,
        Some("Offline. The source was not contacted."),
    )
}

/// Describe the cached candidate and its age.
pub(crate) fn cached_candidate(roots: &ConfigRoots, install: &CargoInstall) -> Option<String> {
    let now = now();
    let record = CheckCache::new(roots).read(&install.revision, now)?;
    let candidate = record.candidate.as_ref()?;
    Some(format!(
        "{} (checked {} minutes ago)",
        candidate.as_str(),
        record.age(now) / 60
    ))
}

fn live_check(
    install: &CargoInstall,
    mut rows: Rows,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    for message in install::check()?.messages {
        rows.push(("Cargo".into(), message));
    }
    let head = match check::head(EXPLICIT_LIMIT) {
        Ok(head) => head,
        Err(error) => {
            output
                .terminal
                .diagnostic(
                    Record::error(
                        "update_check_failed",
                        "Could not read the latest IX commit.",
                    )
                    .with_fields(DiagnosticFields {
                        subject: Some("update"),
                        reason: Some(error.code().as_str()),
                        remedy: Some("Check the network and run `ix doctor update`."),
                        ..DiagnosticFields::default()
                    }),
                )
                .map_err(HostError::OutputWrite)?;
            print_listing(output, TITLE, FrameStatus::Failed, &rows, None)?;
            return Ok(Outcome::Partial.into());
        }
    };
    let summary = if head == install.revision {
        "IX is up to date."
    } else {
        "An update is available. Run `ix update`."
    };
    rows.push(("Available commit".into(), head.as_str().into()));
    print_listing(output, TITLE, FrameStatus::Passed, &rows, Some(summary))
}

/// Report an available update after a successful command, and install it by opt-in.
#[implements(
    "FR-142-AC-1",
    "FR-142-AC-2",
    "FR-142-AC-3",
    "FR-142-AC-5",
    "FR-142-AC-6"
)]
pub(crate) fn automatic(
    args: &ArgMatches,
    fetcher: fn() -> NativeFetcher<'static>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) {
    if !output.terminal.interactive() {
        return;
    }
    let Ok(roots) = invocation_roots(args) else {
        return;
    };
    let Ok(policy) = Policy::resolve(args, &roots, &process_env) else {
        return;
    };
    let Ok(interval) = policy.checks else { return };
    if let Some(count) = crate::module_updates::cached_behind(&roots, fetcher) {
        let message = format!("Installed modules with a newer version: {count}.");
        let _ = output.terminal.diagnostic(
            Record::warning("module_update_available", &message).with_fields(DiagnosticFields {
                subject: Some("update"),
                remedy: Some("ix update --modules"),
                ..DiagnosticFields::default()
            }),
        );
    }
    let Owner::Cargo(install) = owner::current() else {
        return;
    };
    let Some((candidate, live)) = due_candidate(&CheckCache::new(&roots), &install, interval)
    else {
        return;
    };
    let message = format!(
        "IX commit {} is available. The installed commit is {}.",
        candidate.as_str(),
        install.revision.as_str()
    );
    let _ = output
        .terminal
        .diagnostic(
            Record::warning("update_available", &message).with_fields(DiagnosticFields {
                subject: Some("update"),
                remedy: Some("ix update"),
                ..DiagnosticFields::default()
            }),
        );
    // Only the head read in this invocation can authorize the installation.
    if !(live && policy.opt_in && policy.operator_checks) {
        return;
    }
    let _ = match install::install(&install) {
        Ok(updated) => output.terminal.diagnostic(Record::warning(
            "update_installed",
            &format!("IX is updated to commit {}.", updated.as_str()),
        )),
        Err(error) => error.with_record(Severity::Warning, |record| {
            output.terminal.diagnostic(record)
        }),
    };
}

/// Return a commit other than the installed one, and whether it was read just now.
fn due_candidate(
    cache: &CheckCache,
    install: &CargoInstall,
    interval: u64,
) -> Option<(GitRevision, bool)> {
    let now = now();
    let record = cache.read(&install.revision, now);
    let (candidate, live) = match record {
        Some(record) if record.age(now) < interval => (record.candidate, false),
        prior => {
            let prior = prior.and_then(|record| record.candidate);
            let attempt = |candidate| CheckRecord::new(install.revision.clone(), candidate, now);
            // Without a record of the attempt, every later command would repeat it.
            cache.publish(&attempt(prior.clone())).ok()?;
            match check::head(AUTOMATIC_LIMIT) {
                Ok(head) => {
                    let _ = cache.publish(&attempt(Some(head.clone())));
                    (Some(head), true)
                }
                Err(_) => return None,
            }
        }
    };
    candidate
        .filter(|candidate| *candidate != install.revision)
        .map(|candidate| (candidate, live))
}

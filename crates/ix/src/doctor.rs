// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local diagnosis of the installation, update policy and external tools (FR-143).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cluster::{Program, supplied_tool};
use ix_marketplace::MINIMUM_GIT;
use ix_programs::find_program;
use ix_trace_rs::implements;
use ix_ui::{DiagnosticFields, FrameStatus, Record};

use crate::LONG_VERSION;
use crate::config::{invocation_roots, print_listing, process_env};
use crate::diagnostics::HostError;
use crate::dispatch::InvocationOutput;
use crate::probe::version_output;
use crate::update::check::Policy;
use crate::update::owner::{self, Owner};
use crate::update::{CachedCandidate, RecoveryStatus, UpdateError, cached_candidate};

const PROBE_LIMIT: Duration = Duration::from_secs(5);

/// Command surfaces and the external tools that they start.
pub(crate) const SURFACES: [(&str, &[Tool]); 5] = [
    ("update", &[Tool::Git, Tool::Cargo, Tool::Npm]),
    (
        "local",
        &[Tool::Docker, Tool::Kind, Tool::Kubectl, Tool::Helm],
    ),
    ("tunnel", &[Tool::Kubectl, Tool::Helm]),
    ("elements", &[Tool::Git]),
    ("marketplace", &[Tool::Git]),
];

/// An external executable that a built-in route starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tool {
    Git,
    Cargo,
    Npm,
    Docker,
    Kind,
    Kubectl,
    Helm,
}

impl Tool {
    const ALL: [Self; 7] = [
        Self::Git,
        Self::Cargo,
        Self::Npm,
        Self::Docker,
        Self::Kind,
        Self::Kubectl,
        Self::Helm,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Cargo => "cargo",
            Self::Npm => "npm",
            Self::Docker => "docker",
            Self::Kind => "kind",
            Self::Kubectl => "kubectl",
            Self::Helm => "helm",
        }
    }

    /// The program of which the host has a pinned copy for this platform.
    const fn supplied(self) -> Option<Program> {
        match self {
            Self::Kind => Some(Program::Kind),
            Self::Kubectl => Some(Program::Kubectl),
            Self::Helm => Some(Program::Helm),
            Self::Git | Self::Cargo | Self::Npm | Self::Docker => None,
        }
    }

    /// Arguments that print a version without contacting a daemon or a cluster.
    const fn version_args(self) -> &'static [&'static str] {
        match self {
            Self::Git | Self::Cargo | Self::Npm | Self::Docker => &["--version"],
            Self::Kind => &["version"],
            Self::Kubectl => &["version", "--client"],
            Self::Helm => &["version", "--short"],
        }
    }

    fn minimum(self) -> Option<[u64; 3]> {
        match self {
            Self::Git => Some([MINIMUM_GIT.0.into(), MINIMUM_GIT.1.into(), 0]),
            Self::Cargo => version_numbers(env!("CARGO_PKG_RUST_VERSION")),
            Self::Npm | Self::Docker | Self::Kind | Self::Kubectl | Self::Helm => None,
        }
    }

    fn remedy(self) -> String {
        match self {
            Self::Git => format!(
                "Install Git {}.{} or newer and add it to PATH.",
                MINIMUM_GIT.0, MINIMUM_GIT.1
            ),
            Self::Cargo => format!(
                "Install Rust {} or newer from https://rustup.rs.",
                env!("CARGO_PKG_RUST_VERSION")
            ),
            Self::Npm => "Install Node.js with npm from https://nodejs.org/.".into(),
            Self::Docker => "Install Docker from https://docs.docker.com/get-docker/.".into(),
            Self::Kind => "Install kind from https://kind.sigs.k8s.io/.".into(),
            Self::Kubectl => "Install kubectl from https://kubernetes.io/docs/tasks/tools/.".into(),
            Self::Helm => "Install Helm from https://helm.sh/docs/intro/install/.".into(),
        }
    }
}

struct Problem {
    kind: &'static str,
    message: String,
    path: Option<PathBuf>,
}

/// Report the installation and the tools of the selected surfaces.
#[implements(
    "FR-143-AC-1",
    "FR-143-AC-2",
    "FR-143-AC-3",
    "FR-143-AC-4",
    "FR-057-AC-1"
)]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let selected = args
        .get_many::<String>("surface")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let roots = invocation_roots(args)?;
    let policy = Policy::resolve(args, &roots, &process_env)?;
    let recovery = crate::update::recovery_status();
    let owner = owner::current();
    let mut problems = 0_usize;
    let mut rows = vec![("IX".to_owned(), LONG_VERSION.to_owned())];
    if let Ok(executable) = std::env::current_exe() {
        rows.push(("Executable".into(), executable.display().to_string()));
    }
    rows.extend(installation(&owner, &policy));
    problems += report_recovery(recovery, &mut rows, output)?;
    if let Owner::Cargo(install) = &owner {
        problems += report_candidate(cached_candidate(&roots, install), &mut rows, output)?;
    }
    for namespace in &policy.invalid {
        problems += 1;
        let message = format!("The `{namespace}` settings are invalid and use defaults.");
        report(
            output,
            Record::error("config_invalid", &message).with_fields(DiagnosticFields {
                subject: Some(namespace),
                remedy: Some("Run `ix config doctor`."),
                ..DiagnosticFields::default()
            }),
        )?;
    }

    problems += report_tools(&owner, &selected, &mut rows, output)?;
    if problems == 0 {
        return print_listing(
            output,
            "ix doctor",
            FrameStatus::Passed,
            &rows,
            Some("No problems found."),
        );
    }
    rows.push(("Problems".into(), problems.to_string()));
    print_listing(output, "ix doctor", FrameStatus::Failed, &rows, None)?;
    Ok(Outcome::Partial.into())
}

/// Report an unfinished self-update. Returns the number of problems.
fn report_recovery(
    recovery: Result<Option<RecoveryStatus>, UpdateError>,
    rows: &mut Vec<(String, String)>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<usize, HostError> {
    match recovery {
        Ok(Some(recovery)) => {
            let state = if recovery.in_progress {
                "in progress"
            } else {
                "interrupted"
            };
            let kind = if recovery.in_progress {
                "update_in_progress"
            } else {
                "update_interrupted"
            };
            rows.push(("Update recovery".into(), state.into()));
            rows.push(("Update phase".into(), recovery.phase.into()));
            let copy = recovery.copy.display().to_string();
            report(
                output,
                Record::error(
                    kind,
                    &format!("Self-update is {state} during {}.", recovery.phase),
                )
                .with_fields(DiagnosticFields {
                    subject: Some("update"),
                    path: Some(&copy),
                    remedy: Some("Run `ix update` after the active updater exits."),
                    ..DiagnosticFields::default()
                }),
            )?;
            Ok(1)
        }
        Err(error) => {
            report(
                output,
                Record::error("update_journal_unreadable", &error.to_string()).with_fields(
                    DiagnosticFields {
                        subject: Some("update"),
                        remedy: Some("Inspect the journal and recovery copy before retrying."),
                        ..DiagnosticFields::default()
                    },
                ),
            )?;
            Ok(1)
        }
        Ok(None) => Ok(0),
    }
}

/// Report the cached update check. Returns the number of problems.
fn report_candidate(
    candidate: CachedCandidate,
    rows: &mut Vec<(String, String)>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<usize, HostError> {
    match candidate {
        CachedCandidate::Available(candidate) => {
            rows.push(("Cached candidate".into(), candidate));
            Ok(0)
        }
        CachedCandidate::Unreadable => {
            report(
                output,
                Record::error(
                    "update_cache_unreadable",
                    "The cached update check is unreadable.",
                )
                .with_fields(DiagnosticFields {
                    subject: Some("update"),
                    remedy: Some("Run `ix update --check` to refresh it."),
                    ..DiagnosticFields::default()
                }),
            )?;
            Ok(1)
        }
        CachedCandidate::ClockUnavailable => {
            report(
                output,
                Record::error(
                    "update_clock_unusable",
                    "The system clock is before the Unix epoch.",
                )
                .with_fields(DiagnosticFields {
                    subject: Some("update"),
                    remedy: Some("Correct the system clock and run `ix update --check`."),
                    ..DiagnosticFields::default()
                }),
            )?;
            Ok(1)
        }
        CachedCandidate::Missing => Ok(0),
    }
}

/// Report the tools that the selected surfaces start. Returns the number of problems.
fn report_tools(
    owner: &Owner,
    selected: &[&str],
    rows: &mut Vec<(String, String)>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<usize, HostError> {
    let mut problems = 0;
    for tool in Tool::ALL {
        if (tool == Tool::Cargo && !matches!(owner, Owner::Cargo(_)))
            || (tool == Tool::Npm && !matches!(owner, Owner::Npm(_)))
        {
            continue;
        }
        let surfaces = SURFACES
            .iter()
            .filter(|(surface, tools)| {
                tools.contains(&tool) && (selected.is_empty() || selected.contains(surface))
            })
            .map(|(surface, _)| *surface)
            .collect::<Vec<_>>();
        if surfaces.is_empty() {
            continue;
        }
        let state = match inspect(tool) {
            Ok(state) => state,
            Err(problem) => {
                problems += 1;
                let message = format!("{} Needed by {}.", problem.message, surfaces.join(", "));
                let path = problem.path.map(|path| path.display().to_string());
                report(
                    output,
                    Record::error(problem.kind, &message).with_fields(DiagnosticFields {
                        subject: Some(tool.name()),
                        path: path.as_deref(),
                        remedy: Some(&tool.remedy()),
                        ..DiagnosticFields::default()
                    }),
                )?;
                problem.kind.replace("dependency_", "")
            }
        };
        rows.push((tool.name().into(), state));
    }
    Ok(problems)
}

fn installation(owner: &Owner, policy: &Policy) -> Vec<(String, String)> {
    let (owner, unsupported) = match owner {
        Owner::Cargo(install) => (format!("Cargo, in {}", install.root.display()), None),
        Owner::Pinned(install, pin) => (
            format!("Cargo, in {}, pinned to {pin}", install.root.display()),
            Some("inactive for a pinned installation"),
        ),
        Owner::Npm(install) => (
            format!("npm, in {}", install.prefix.display()),
            Some("inactive for an npm installation"),
        ),
        Owner::Unconfirmed(reason) => (
            format!("unconfirmed, because {reason}"),
            Some("inactive without a confirmed owner"),
        ),
    };
    let checks = match (unsupported, policy.checks) {
        (Some(reason), _) => reason.to_owned(),
        (None, Err(reason)) => reason.as_str().to_owned(),
        (None, Ok(interval)) => format!("every {} hours", interval / 3600),
    };
    let install = if !policy.opt_in {
        "off".to_owned()
    } else if !policy.operator_checks {
        "on, but the default settings disable checks".to_owned()
    } else if unsupported.is_none() && policy.checks.is_ok() {
        "on".to_owned()
    } else {
        format!("on, but {checks}")
    };
    vec![
        ("Owner".into(), owner),
        ("Automatic checks".into(), checks),
        ("Automatic installation".into(), install),
    ]
}

fn report(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    record: Record<'_>,
) -> Result<(), HostError> {
    output
        .terminal
        .diagnostic(record)
        .map_err(HostError::OutputWrite)
}

/// Describe a usable tool by its version and path, or a copy that ix can still download.
#[implements("FR-143-AC-2")]
fn inspect(tool: Tool) -> Result<String, Problem> {
    let name = tool.name();
    let installed = process_env("PATH").and_then(|path| find_program(name, &path));
    let path = match (installed, tool.supplied().and_then(supplied_tool)) {
        (Some(path), _) => path,
        (None, Some(copy)) if copy.path.is_file() => copy.path,
        (None, Some(copy)) => {
            return Ok(format!(
                "not installed; ix downloads {} when it is first needed",
                copy.version
            ));
        }
        (None, None) => {
            return Err(Problem {
                kind: "dependency_missing",
                message: format!("`{name}` is not in an absolute PATH directory."),
                path: None,
            });
        }
    };
    let output =
        version_output(&path, tool.version_args(), PROBE_LIMIT).map_err(|error| Problem {
            kind: "dependency_failed",
            message: format!("`{name}` failed its version check: {error}."),
            path: Some(path.clone()),
        })?;
    let version = output.lines().next().unwrap_or_default().trim();
    if let Some(minimum) = tool.minimum()
        && version_numbers(version).is_none_or(|found| found < minimum)
    {
        return Err(Problem {
            kind: "dependency_incompatible",
            message: format!("`{name}` reports an unsupported version: {version}."),
            path: Some(path),
        });
    }
    Ok(format!("{version} ({})", path.display()))
}

/// Read the first dotted version, with absent parts as zero.
fn version_numbers(text: &str) -> Option<[u64; 3]> {
    text.split_ascii_whitespace().find_map(|word| {
        let mut parts = word.trim_start_matches('v').split('.').map(|part| {
            let digits = part
                .find(|character: char| !character.is_ascii_digit())
                .map_or(part, |end| part.get(..end).unwrap_or_default());
            digits.parse::<u64>().ok()
        });
        let major = parts.next()??;
        let minor = parts.next()??;
        let patch = parts.next().flatten().unwrap_or_default();
        Some([major, minor, patch])
    })
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;

    use super::version_numbers;

    #[trace("FR-143-AC-2")]
    #[test]
    fn version_words_compare_by_number() {
        for (text, expected) in [
            ("git version 2.43.0", Some([2, 43, 0])),
            ("git version 2.38.1.windows.1", Some([2, 38, 1])),
            ("git version 2.39.5 (Apple Git-154)", Some([2, 39, 5])),
            (
                "cargo 1.100.0-nightly (5f94df478 2026-08-27)",
                Some([1, 100, 0]),
            ),
            ("v3.14", Some([3, 14, 0])),
            ("git version unknown", None),
            ("", None),
        ] {
            assert_eq!(version_numbers(text), expected, "{text}");
        }
    }
}

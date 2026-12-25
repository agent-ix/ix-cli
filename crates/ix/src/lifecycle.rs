// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Built-in module administration and the base distribution's admission boundary.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::Record;
use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    Admission, AdmissionContext, Admitted, ArtifactLimits, Authority, AuthorityRead, GenerationId,
    Installer, LifecycleCode, LifecycleError, LocalArtifacts, ModuleListing, Publication,
    ReceiptAction, ReceiptId, ReceiptPlan, Uninterrupted,
};
use ix_marketplace::{ArtifactIdentity, InstallScope};
use ix_trace_rs::implements;
use ix_ui::{Prompt, PromptAnswer, PromptKind};

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

pub(crate) fn selected(path: &[&str]) -> bool {
    matches!(
        path,
        ["modules" | "install" | "link" | "rollback" | "uninstall"] | ["modules", "repair"]
    )
}

#[implements(
    "FR-115-AC-1",
    "FR-117-AC-3",
    "FR-119-AC-1",
    "FR-119-AC-3",
    "FR-063-AC-8"
)]
pub(crate) fn run(
    path: &[&str],
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let roots = crate::config::invocation_roots(args)?;
    let project = project_directory(args, &roots)?;
    if matches!(path, ["install" | "link" | "rollback"]) {
        return Err(admission_unavailable().into());
    }
    let exists = roots.user().try_exists().map_err(|_| {
        LifecycleError::new(
            LifecycleCode::StorageUnavailable,
            "The module state root is inaccessible.",
        )
    })?;
    if matches!(path, ["modules"] | ["modules", "repair"]) && !exists {
        return if path.len() == 1 {
            listings(&[], args.get_flag("json"), output.stdout)
        } else {
            publication(
                &Publication {
                    generation: GenerationId::default(),
                    phase: ix_marketplace::lifecycle::CommitPhase::Unchanged,
                    receipts: Vec::new(),
                },
                args.get_flag("json"),
                output.stdout,
            )
        };
    }
    let scope = match project {
        Some(project) => InstallScope::project(roots.user(), project),
        None => InstallScope::user(roots.user()),
    }?;
    let artifacts = LocalArtifacts::new(&[]);
    let reservations = BTreeSet::new();
    let installer = Installer::<UnavailableAdmission>::new(
        scope,
        &artifacts,
        &UnavailableAuthority,
        None,
        &reservations,
        ArtifactLimits::default(),
    )?;
    let json = args.get_flag("json");
    match path {
        ["modules"] => listings(&installer.list()?, json, output.stdout),
        ["modules", "repair"] => {
            publication(&installer.repair(&Uninterrupted)?, json, output.stdout)
        }
        ["uninstall"] => {
            let ids = args
                .get_many::<String>("receipts")
                .into_iter()
                .flatten()
                .map(|value| {
                    value
                        .parse::<ReceiptId>()
                        .map_err(|_| HostError::InvalidInvocation("Invalid receipt ID."))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let plan = installer.receipt_plan(ReceiptAction::Uninstall, &ids)?;
            let confirmed = confirm_removal(output, &plan).map_err(HostError::OutputWrite)?;
            let approval = plan.authorize(|_| confirmed)?;
            let result = installer.uninstall(&plan, &approval, &Uninterrupted)?;
            publication(&result, json, output.stdout)
        }
        _ => Err(HostError::UnknownCommand),
    }
}

/// Returns the project whose installation scope `--project` selects.
pub(crate) fn project_directory<'a>(
    args: &ArgMatches,
    roots: &'a ConfigRoots,
) -> Result<Option<&'a Path>, HostError> {
    if !args.get_flag("project") {
        return Ok(None);
    }
    roots
        .project()
        .ok_or(HostError::InvalidInvocation(
            "Project scope is unavailable when project configuration is disabled.",
        ))?
        .parent()
        .map(Some)
        .ok_or(HostError::InvalidInvocation(
            "The project directory is unavailable.",
        ))
}

#[implements("FR-115-AC-5")]
fn confirm_removal(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    plan: &ReceiptPlan,
) -> io::Result<bool> {
    let scope = plan
        .scope()
        .scope()
        .project_root()
        .unwrap_or(plan.scope().scope().state_root());
    let mut report = format!(
        "Remove from {} at generation {}.",
        scope.display(),
        plan.scope().generation()
    );
    for effect in plan.effects() {
        let receipt = effect.receipt;
        let _ = match (&effect.artifact, effect.ends) {
            (Some(artifact), Some(activation)) => write!(
                report,
                " {} {} (receipt {receipt}) is active and ends activation {activation}.",
                artifact.module, artifact.version
            ),
            (Some(artifact), None) => write!(
                report,
                " {} {} (receipt {receipt}) is inactive.",
                artifact.module, artifact.version
            ),
            (None, _) => write!(report, " Receipt {receipt} is already absent."),
        };
    }
    output
        .terminal
        .diagnostic(Record::warning("module_removal_plan", &report))?;
    output
        .terminal
        .prompt(Prompt {
            message: "Remove the selected receipts?",
            hint: None,
            kind: PromptKind::Confirm(false),
        })
        .map(|answer| answer == PromptAnswer::Confirmed)
}

fn publication(
    value: &Publication,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    if json {
        return write_json(value, stdout);
    }
    write_output(
        stdout,
        format!(
            "Module scope generation {} ({:?})\n",
            value.generation, value.phase
        )
        .as_bytes(),
    )
}

fn listings(
    rows: &[ModuleListing],
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    if json {
        return write_json(&rows, stdout);
    }
    if rows.is_empty() {
        return write_output(stdout, b"No installed modules in the selected scope.\n");
    }
    let mut report = String::new();
    for row in rows {
        let status = row.activation.map_or_else(
            || "inactive".to_owned(),
            |activation| {
                row.ineligible.map_or_else(
                    || format!("active {activation}"),
                    |code| format!("selected {activation} ({})", code.as_str()),
                )
            },
        );
        let _ = writeln!(
            report,
            "{} {} {} {} {} {} {status}",
            row.artifact.module,
            row.artifact.version,
            row.artifact.source,
            row.artifact.platform.as_str(),
            row.artifact.digest.as_str(),
            row.receipt
        );
    }
    write_output(stdout, report.as_bytes())
}

pub(crate) fn write_json(
    value: &impl serde::Serialize,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let json =
        ix_cli_kit::json::encode_canonical(value, false).map_err(HostError::OutputEncoding)?;
    write_output(stdout, format!("{json}\n").as_bytes())
}

pub(crate) const fn outcome(code: LifecycleCode) -> Outcome {
    match code {
        LifecycleCode::StateInvalid
        | LifecycleCode::StorageUnavailable
        | LifecycleCode::PublicationUncertain
        | LifecycleCode::RetirementUnconfirmed
        | LifecycleCode::ArtifactMismatch => Outcome::Internal,
        _ => Outcome::Refused,
    }
}

const fn admission_unavailable() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::AdmissionUnavailable,
        "Canonical module admission is unavailable in this IX distribution.",
    )
}

pub(crate) struct UnavailableAdmission;

impl Admission for UnavailableAdmission {
    type Manifest = ();

    fn admit(
        &self,
        _context: AdmissionContext<'_>,
        _identity: &ArtifactIdentity,
        _sealed: &Path,
    ) -> Result<Admitted<Self::Manifest>, LifecycleError> {
        Err(admission_unavailable())
    }
}

pub(crate) struct UnavailableAuthority;

impl Authority for UnavailableAuthority {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>, LifecycleError> {
        Err(LifecycleError::new(
            LifecycleCode::TrustDenied,
            "Module trust policy is unavailable in this IX distribution.",
        ))
    }
}

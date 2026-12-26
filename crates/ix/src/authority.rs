// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator commands for module trust and operation grants (FR-133).

use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_marketplace::lifecycle::{
    AuthorityListing, AuthorityStore, CanonicalAdmission, GrantBinding, GrantDecision, GrantId,
    Installer, Revocation, TrustDecision,
};
use ix_marketplace::{
    ArtifactDigest, CatalogSourceId, ContributionKey, ContributionKind, ContributionName, ModuleId,
    PublisherId,
};
use ix_module::protocol::{Operation, OperationName};
use ix_trace_rs::implements;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::lifecycle::{approval_required, approve, write_json};

/// Return the recorded decisions.
#[implements("FR-133-AC-2")]
pub(crate) fn list(
    store: &AuthorityStore,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let listing = store.listing()?;
    if json {
        return write_json(&listing, stdout);
    }
    if listing.is_empty() {
        return write_output(stdout, b"No module trust decisions or operation grants.\n");
    }
    write_output(stdout, describe(&listing).as_bytes())
}

/// Record one approved grant for a command of an active module.
#[implements("FR-133-AC-2", "FR-133-AC-3", "FR-133-AC-4")]
pub(crate) fn grant(
    installer: &Installer<'_, CanonicalAdmission>,
    store: &AuthorityStore,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    store.check_approval()?;
    let binding = requested_grant(installer, args)?;
    let report = format!("Permit {}.", describe_grant(&binding));
    if !approve(
        output,
        "module_grant_plan",
        &report,
        "Permit this operation?",
    )? {
        return Err(approval_required().into());
    }
    let id = store.grant(binding.clone())?;
    if args.get_flag("json") {
        return write_json(&GrantDecision { id, binding }, output.stdout);
    }
    write_output(
        output.stdout,
        format!("Recorded grant {}\n", id.0).as_bytes(),
    )
}

fn requested_grant(
    installer: &Installer<'_, CanonicalAdmission>,
    args: &ArgMatches,
) -> Result<GrantBinding, HostError> {
    let invalid = HostError::InvalidInvocation;
    let text = |name| args.get_one::<String>(name).cloned();
    let module: ModuleId = text("module")
        .and_then(|value| value.parse().ok())
        .ok_or(invalid("Expected a module as publisher/name."))?;
    let command: Vec<_> = args
        .get_many::<String>("command")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let (root, path) = command
        .split_first()
        .ok_or(invalid("A command path is required."))?;
    let key = ContributionKey {
        kind: ContributionKind::Command,
        name: ContributionName::try_new(root)
            .map_err(|_| invalid("The command root is invalid."))?,
    };
    let operation = text("operation")
        .as_deref()
        .and_then(parse_operation)
        .ok_or(invalid("Expected an operation as name@version."))?;
    let audience = text("audience").ok_or(invalid("A service audience is required."))?;
    let secret = text("secret");

    let selected = installer.select(&module, &key)?;
    let manifest = installer.manifest(selected.receipt)?;
    if !manifest
        .commands
        .iter()
        .any(|item| item.root == *root && item.routes.iter().any(|route| route.path == path))
    {
        return Err(invalid("The module does not declare that command path."));
    }
    if secret
        .as_ref()
        .is_some_and(|name| !manifest.secrets.iter().any(|item| item.name == *name))
    {
        return Err(invalid("The module does not declare that secret."));
    }
    Ok(GrantBinding {
        project: selected.scope.project_root().map(Path::to_owned),
        module,
        receipt: selected.receipt,
        activation: selected.activation,
        command,
        operation,
        audience,
        secret,
    })
}

fn parse_operation(value: &str) -> Option<Operation> {
    let (name, version) = value.rsplit_once('@')?;
    Some(Operation {
        name: OperationName::try_new(name).ok()?,
        version: version.parse().ok()?,
    })
}

/// Withdraw the approved selection of decisions.
#[implements("FR-133-AC-2", "FR-133-AC-4")]
pub(crate) fn revoke(
    store: &AuthorityStore,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let selection = selection(args)?;
    let matching = store.matching(&selection)?;
    let removed = if matching.is_empty() {
        matching
    } else {
        store.check_approval()?;
        let report = format!("Withdraw these decisions.\n{}", describe(&matching));
        if !approve(
            output,
            "module_revocation_plan",
            &report,
            "Withdraw these decisions?",
        )? {
            return Err(approval_required().into());
        }
        store.revoke(&selection)?
    };
    if args.get_flag("json") {
        return write_json(&removed, output.stdout);
    }
    write_output(
        output.stdout,
        format!(
            "Withdrew {} trust decisions and {} grants\n",
            removed.trust.len(),
            removed.grants.len()
        )
        .as_bytes(),
    )
}

fn selection(args: &ArgMatches) -> Result<Revocation, HostError> {
    let text = |name| args.get_one::<String>(name).map(String::as_str);
    if let Some(source) = text("source") {
        return Ok(Revocation::Source(CatalogSourceId::try_new(source)?));
    }
    if let Some(publisher) = text("publisher") {
        return Ok(Revocation::Publisher(PublisherId::try_new(publisher)?));
    }
    if let Some(digest) = text("artifact") {
        return Ok(Revocation::Artifact(ArtifactDigest::try_new(digest)?));
    }
    text("grant")
        .and_then(|id| id.parse().ok())
        .map(|id| Revocation::Grant(GrantId(id)))
        .ok_or(HostError::InvalidInvocation("Expected a grant ID."))
}

fn describe(listing: &AuthorityListing) -> String {
    let mut report = String::new();
    for TrustDecision {
        id,
        project,
        artifact,
        ..
    } in &listing.trust
    {
        let _ = writeln!(
            report,
            "trust {}: {} {} from {} for {} ({}) in {}",
            id.0,
            artifact.module,
            artifact.version,
            artifact.source,
            artifact.platform.as_str(),
            artifact.digest.as_str(),
            scope_name(project.as_deref()),
        );
    }
    for GrantDecision { id, binding } in &listing.grants {
        let _ = writeln!(report, "grant {}: {}", id.0, describe_grant(binding));
    }
    report
}

fn describe_grant(binding: &GrantBinding) -> String {
    let secret = binding
        .secret
        .as_ref()
        .map_or_else(String::new, |name| format!(" with secret {name}"));
    format!(
        "{}@{} at {}{secret} for `{}` of {} (activation {}) in {}",
        binding.operation.name.as_str(),
        binding.operation.version,
        binding.audience,
        binding.command.join(" "),
        binding.module,
        binding.activation,
        scope_name(binding.project.as_deref()),
    )
}

fn scope_name(project: Option<&Path>) -> String {
    project.map_or_else(
        || "the user scope".to_owned(),
        |project| project.display().to_string(),
    )
}

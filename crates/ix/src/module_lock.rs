// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Write the resolution of module requests as a lockfile (FR-115).

use std::fmt::Write as _;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_marketplace::lifecycle::{AuthorityStore, LifecycleCode, LifecycleError};
use ix_marketplace::{InstallScope, Marketplace, NativeFetcher};
use ix_trace_rs::implements;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::lifecycle::{artifact_access, project_directory, resolve, write_json};
use crate::secrets::catalog::{CatalogCredentials, catalog_cache, configured_sources};

#[implements("FR-115-AC-8", "FR-133-AC-6")]
pub(crate) fn run(
    args: &ArgMatches,
    fetcher: fn() -> NativeFetcher<'static>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let file = args
        .get_one::<PathBuf>("output")
        .ok_or(HostError::InvalidInvocation("An output file is required."))?;
    let roots = crate::config::invocation_roots(args)?;
    let project = project_directory(args, &roots)?;
    std::fs::create_dir_all(roots.user()).map_err(|_| {
        LifecycleError::new(
            LifecycleCode::StorageUnavailable,
            "The module state root is inaccessible.",
        )
    })?;
    let scope = match project {
        Some(project) => InstallScope::project(roots.user(), project),
        None => InstallScope::user(roots.user()),
    }?;
    // Reading a catalog publishes to the same state and cannot name what is damaged.
    AuthorityStore::new(&scope).check_approval()?;
    let credentials = CatalogCredentials::new(&roots);
    let marketplace = Marketplace::try_new(
        configured_sources(roots.user())?,
        catalog_cache(&roots)?,
        fetcher().with_credentials(&credentials),
    )?;
    let admission = crate::installed::admission()?;
    let lock = resolve(
        args,
        &scope,
        admission.platform(),
        &marketplace,
        artifact_access(args.get_flag("offline")),
        output,
    )?;
    lock.write_file(file)?;
    if args.get_flag("json") {
        return write_json(&lock, output.stdout);
    }
    let mut report = format!("Wrote {}.\n", file.display());
    for artifact in lock.artifacts() {
        let identity = artifact.identity();
        let _ = writeln!(
            report,
            "{} {} {}",
            identity.module,
            identity.version,
            identity.digest.as_str()
        );
    }
    write_output(output.stdout, report.as_bytes())
}

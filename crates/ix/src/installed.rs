// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The base distribution's active modules, read from its installed receipts.

use std::collections::BTreeSet;
use std::env::consts::{ARCH, OS};
use std::ffi::{OsStr, OsString};
use std::path::Path;

use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    ArtifactLimits, AuthorityStore, CanonicalAdmission, InstalledModules, LifecycleCode,
    LifecycleError, ModuleHost, NoModuleSecrets,
};
use ix_marketplace::{InstallScope, TargetPlatform};
use ix_module::protocol::BrokerFailure;
use ix_trace_rs::implements;
use semver::Version;

use crate::routes;

/// Canonical admission for this build of the host.
pub(crate) fn admission() -> Result<CanonicalAdmission, LifecycleError> {
    let unavailable = || {
        LifecycleError::new(
            LifecycleCode::AdmissionUnavailable,
            "This IX build has no usable version or platform identity.",
        )
    };
    let version = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| unavailable())?;
    let platform = TargetPlatform::try_new(&format!("{OS}/{ARCH}")).map_err(|_| unavailable())?;
    Ok(CanonicalAdmission::new(version, platform, BTreeSet::new()))
}

/// Read the user scope and the invocation's project scope.
#[implements("FR-131-AC-2", "FR-131-AC-4")]
pub(crate) fn compose(args: &[OsString]) -> InstalledModules {
    let (config_root, no_project) = global_options(args);
    let Ok(roots) = crate::config::resolve_roots(config_root.as_deref(), no_project) else {
        return InstalledModules::unavailable(BrokerFailure::StorageUnavailable);
    };
    match roots.user().try_exists() {
        Ok(true) => {}
        Ok(false) => return InstalledModules::default(),
        Err(_) => return InstalledModules::unavailable(BrokerFailure::StorageUnavailable),
    }
    let (Ok(admission), Ok(scopes)) = (admission(), scopes(&roots)) else {
        return InstalledModules::unavailable(BrokerFailure::StateInvalid);
    };
    let Some(authority) = scopes.first().map(AuthorityStore::new) else {
        return InstalledModules::default();
    };
    InstalledModules::compose(
        ModuleHost {
            authority,
            admission,
            reserved_roots: routes::reserved_roots(),
            limits: ArtifactLimits::default(),
            secrets: Box::new(NoModuleSecrets),
        },
        &scopes,
    )
}

fn scopes(roots: &ConfigRoots) -> Result<Vec<InstallScope>, ix_marketplace::CatalogError> {
    let mut scopes = vec![InstallScope::user(roots.user())?];
    if let Some(project) = roots.project().and_then(Path::parent) {
        scopes.push(InstallScope::project(roots.user(), project)?);
    }
    Ok(scopes)
}

/// Read the host options that select state, before or without a complete parse.
///
/// Arguments after a module root belong to the module.
fn global_options(args: &[OsString]) -> (Option<OsString>, bool) {
    let reserved = routes::reserved_roots();
    let mut config_root = None;
    let mut no_project = false;
    let mut root_seen = false;
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            if !root_seen {
                break;
            }
            continue;
        };
        match text {
            "--" => break,
            "--config-root" => config_root = args.next().cloned(),
            "--diagnostics-format" => {
                args.next();
            }
            "--no-project-config" => no_project = true,
            _ => {
                if let Some(value) = text.strip_prefix("--config-root=") {
                    config_root = Some(OsStr::new(value).to_owned());
                } else if !text.starts_with('-') && !root_seen {
                    if !reserved.contains(text) {
                        break;
                    }
                    root_seen = true;
                }
            }
        }
    }
    (config_root, no_project)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use ix_trace_rs::trace;

    use super::global_options;

    #[trace("FR-131-AC-2")]
    #[test]
    fn state_options_after_a_module_root_belong_to_the_module() {
        let select = |args: &[&str]| {
            let args: Vec<_> = std::iter::once("ix")
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect();
            global_options(&args)
        };
        let root = |value: &str| Some(OsString::from(value));
        for (args, expected) in [
            (&["demo"][..], (None, false)),
            (&["--config-root", "/a", "demo"], (root("/a"), false)),
            (
                &["--no-project-config", "--config-root=/a", "demo"],
                (root("/a"), true),
            ),
            (&["demo", "--config-root", "/b"], (None, false)),
            (
                &["--config-root=/a", "demo", "--no-project-config"],
                (root("/a"), false),
            ),
            (
                &["completion", "bash", "--config-root", "/a"],
                (root("/a"), false),
            ),
            (&["--", "--config-root", "/a"], (None, false)),
        ] {
            assert_eq!(select(args), expected, "{args:?}");
        }
    }
}

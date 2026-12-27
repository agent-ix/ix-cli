// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The base distribution's active modules, read from its installed receipts.

use std::collections::BTreeSet;
use std::env::consts::{ARCH, OS};
use std::ffi::OsString;
use std::path::Path;

use clap_lex::RawArgs;
use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    ArtifactLimits, AuthorityStore, CanonicalAdmission, InstalledModules, LifecycleCode,
    LifecycleError, ModuleHost,
};
use ix_marketplace::{InstallScope, TargetPlatform};
use ix_module::protocol::BrokerFailure;
use ix_secrets::SystemKeyring;
use ix_trace_rs::implements;
use semver::Version;

use crate::optional;
use crate::routes;
use crate::secrets::module::ScopedModuleSecrets;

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
    Ok(CanonicalAdmission::new(version, platform, BTreeSet::new())
        .with_reserved_routes(optional::reserved_routes())
        .with_tool_roots(optional::tool_roots()))
}

/// Read the user scope and the invocation's project scope.
#[implements("FR-131-AC-2", "FR-131-AC-4", "FR-131-AC-5")]
pub(crate) fn compose(args: &[OsString]) -> InstalledModules {
    let (config_root, no_project) = global_options(args);
    let Ok(roots) = crate::config::resolve_roots(config_root.as_deref(), no_project) else {
        return InstalledModules::unavailable(BrokerFailure::StorageUnavailable);
    };
    compose_roots(&roots)
}

/// Read the scopes of already resolved roots.
pub(crate) fn compose_roots(roots: &ConfigRoots) -> InstalledModules {
    match roots.user().try_exists() {
        Ok(true) => {}
        Ok(false) => return InstalledModules::default(),
        Err(_) => return InstalledModules::unavailable(BrokerFailure::StorageUnavailable),
    }
    let (Ok(admission), Ok(scopes)) = (admission(), scopes(roots)) else {
        return InstalledModules::unavailable(BrokerFailure::StateInvalid);
    };
    let Some(authority) = scopes.first().map(AuthorityStore::new) else {
        return InstalledModules::default();
    };
    let assignments = crate::secrets::catalog::configured_sources(roots.user())
        .and_then(|sources| crate::secrets::catalog::catalog_cache(roots)?.assignments(&sources))
        .unwrap_or_default();
    InstalledModules::compose(
        ModuleHost {
            authority,
            admission,
            reserved_roots: routes::reserved_roots(),
            limits: ArtifactLimits::default(),
            secrets: Box::new(ScopedModuleSecrets::new(
                roots.clone(),
                SystemKeyring,
                std::env::var_os("IX_AGE_STORE"),
            )),
        },
        &scopes,
    )
    .with_assignments(assignments)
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
/// The parser's own definition supplies the options that take a value.
/// Arguments after a module root belong to the module.
#[implements("FR-131-AC-5")]
pub(crate) fn global_options(args: &[OsString]) -> (Option<OsString>, bool) {
    let definition = routes::command();
    let takes_value = |name: &str| {
        definition.get_arguments().any(|option| {
            option.is_global_set()
                && option.get_long() == Some(name)
                && option.get_action().takes_values()
        })
    };
    let reserved = routes::reserved_roots();
    let mut config_root = None;
    let mut no_project = false;
    let mut root_seen = false;
    let args = RawArgs::new(args.iter().skip(1));
    let mut cursor = args.cursor();
    while let Some(arg) = args.next(&mut cursor) {
        if arg.is_escape() {
            break;
        }
        if let Some((name, value)) = arg.to_long() {
            match name {
                Ok("no-project-config") => no_project = true,
                Ok(name) if takes_value(name) => {
                    let value = value.or_else(|| args.next_os(&mut cursor));
                    if name == "config-root" {
                        config_root = value.map(ToOwned::to_owned);
                    }
                }
                _ => {}
            }
        } else if !arg.is_short() && !root_seen {
            if !arg.to_value().is_ok_and(|root| reserved.contains(root)) {
                break;
            }
            root_seen = true;
        }
    }
    (config_root, no_project)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use ix_trace_rs::trace;

    use super::global_options;

    #[cfg(unix)]
    #[trace("FR-131-AC-5")]
    #[test]
    fn a_root_outside_utf_8_is_the_one_the_parser_accepts() {
        use std::os::unix::ffi::OsStringExt;

        let bytes = |value: &[u8]| OsString::from_vec(value.to_vec());
        let expected = Some(bytes(b"/state-\xff"));
        for root in [
            &[bytes(b"--config-root=/state-\xff")][..],
            &[bytes(b"--config-root"), bytes(b"/state-\xff")],
        ] {
            let args: Vec<_> = std::iter::once(bytes(b"ix"))
                .chain(root.iter().cloned())
                .chain([bytes(b"demo"), bytes(b"--config-root=/other")])
                .collect();
            assert_eq!(global_options(&args), (expected.clone(), false));
            let parsed = crate::routes::command().try_get_matches_from(&args);
            assert!(
                parsed.is_ok_and(|matches| matches.get_one("config-root") == expected.as_ref()),
                "{args:?}"
            );
        }
    }

    #[trace("FR-131-AC-2", "FR-131-AC-5")]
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
            (
                &[
                    "--diagnostics-format",
                    "json",
                    "--config-root",
                    "/a",
                    "demo",
                ],
                (root("/a"), false),
            ),
            (
                &["--diagnostics-format=json", "demo", "--config-root", "/a"],
                (None, false),
            ),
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

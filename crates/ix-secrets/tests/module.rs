// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Module secret addresses and their store against the real age backend (FR-182).

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use ix_secrets::{
    AgeStores, BackendMode, CredentialSource, Declaration, DeleteStatus, LegacyId, ModuleAddress,
    SecretValue, SecretsErrorCode as Code, Session, SystemKeyring,
};
use ix_trace_rs::trace;

const ID: &str = "mod-4-acme-tools.service-token";

fn address(root: &str, project: Option<&str>, id: &str) -> ModuleAddress {
    ModuleAddress::for_scope(
        Path::new(root),
        project.map(Path::new),
        &LegacyId::try_new(id).expect("qualified ID"),
    )
    .expect("module address")
}

#[test]
#[trace("FR-182-AC-1")]
fn every_identity_component_selects_its_own_address() {
    let base = address("/u", None, ID);
    assert_eq!(base, address("/u", None, ID));
    for other in [
        address("/v", None, ID),
        address("/u", Some("/p"), ID),
        address("/u", None, "mod-4-acme-other.service-token"),
        address("/u", None, "mod-4-acme-tools.other-token"),
    ] {
        assert_ne!(base, other);
    }
    assert_ne!(address("/u", Some("/p"), ID), address("/u", Some("/q"), ID));
    let long = format!("mod-{}.token", "a".repeat(61));
    for id in ["core.github-token", long.as_str()] {
        let id = LegacyId::try_new(id).expect("qualified ID");
        assert_eq!(
            ModuleAddress::for_scope(Path::new("/u"), None, &id)
                .expect_err("not a module ID")
                .code(),
            Code::IdInvalid
        );
    }
}

fn session(
    root: &Path,
    selector: Option<&str>,
) -> Session<SystemKeyring, fn(&str) -> Option<OsString>> {
    Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(root.to_owned(), selector.map(OsString::from), None),
        (|_| None) as fn(&str) -> Option<OsString>,
    )
}

#[test]
#[trace("FR-182-AC-2")]
fn isolated_age_keeps_each_scope_apart_and_shared_selection_holds_nothing()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let root = temp.path().canonicalize()?;
    let id = LegacyId::try_new(ID)?;
    let user = Declaration::module(ModuleAddress::for_scope(&root, None, &id)?);
    let project = Declaration::module(ModuleAddress::for_scope(&root, Some(&root), &id)?);
    let value = SecretValue::new("synthetic-module-value");

    let shared = session(&root, None);
    assert_eq!(shared.which(&user)?, CredentialSource::Unset);
    assert_eq!(
        shared
            .set(&user, &value, &|| false)
            .expect_err("shared selection")
            .code(),
        Code::SharedAgeReadOnly
    );
    assert!(fs::read_dir(&root)?.next().is_none());

    let isolated = session(&root, Some("isolated"));
    isolated.set(&user, &value, &|| false)?;
    assert_eq!(isolated.which(&user)?.as_str(), "age-file");
    assert_eq!(isolated.which(&project)?, CredentialSource::Unset);
    assert!(root.join("rust-state/age/module/secrets.key").is_file());
    assert!(!root.join("rust-state/age/legacy").exists());
    assert!(!root.join("rust-state/age/catalog").exists());
    assert!(!root.join("secrets.d").exists());
    assert_eq!(shared.which(&user)?, CredentialSource::Unset);
    assert_eq!(isolated.delete(&user, &|| false)?, DeleteStatus::Deleted);
    assert_eq!(
        isolated.delete(&user, &|| false)?,
        DeleteStatus::AlreadyAbsent
    );
    Ok(())
}

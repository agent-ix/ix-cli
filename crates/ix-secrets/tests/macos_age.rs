// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The macOS age adapter on the running volume (FR-080-AC-15).

#![cfg(all(target_os = "macos", feature = "macos-age"))]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use exacl::{AclEntry, Perm, setfacl};
use ix_secrets::{
    AgeStores, BackendMode, CredentialSource, Declaration, DeleteStatus, LegacyId, SecretValue,
    SecretsErrorCode as Code, Session, SystemKeyring,
};
use ix_trace_rs::trace;

const IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");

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

fn private(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).expect("fixture mode");
}

#[test]
#[trace("FR-080-AC-15")]
fn owner_only_stores_work_and_acl_grants_are_refused() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    private(temp.path(), 0o700);
    let root = temp.path().canonicalize()?;
    let blobs = root.join("secrets.d");
    fs::create_dir(&blobs)?;
    private(&blobs, 0o700);
    for (path, bytes) in [
        (root.join("secrets.key"), IDENTITY),
        (blobs.join("core.age"), BLOB),
    ] {
        fs::write(&path, bytes)?;
        private(&path, 0o600);
    }
    let declaration = Declaration::legacy(LegacyId::try_new("core.github-token")?, None)?;
    let shared = session(&root, None);
    assert_eq!(shared.which(&declaration)?.as_str(), "age-file");

    let isolated = session(&root, Some("isolated"));
    isolated.import_age(&|| false)?;
    isolated.set(&declaration, &SecretValue::new("synthetic"), &|| false)?;
    assert_eq!(isolated.which(&declaration)?.as_str(), "age-file");
    assert_eq!(
        isolated.delete(&declaration, &|| false)?,
        DeleteStatus::Deleted
    );
    assert_eq!(isolated.which(&declaration)?, CredentialSource::Unset);

    for target in [root.clone(), blobs.clone(), root.join("secrets.key")] {
        let deny = [AclEntry::deny_group("everyone", Perm::DELETE, None)];
        setfacl(&[&target], &deny, None)?;
        assert_eq!(shared.which(&declaration)?.as_str(), "age-file");
        let allow = [AclEntry::allow_group("everyone", Perm::READ, None)];
        setfacl(&[&target], &allow, None)?;
        assert_eq!(
            shared.which(&declaration).expect_err("ACL grant").code(),
            Code::PermissionsDenied
        );
        setfacl(&[&target], &[], None)?;
    }
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Non-Linux age refusal without accessing credential files.

#![cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))))]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs;

use ix_secrets::{
    AgeStores, BackendMode, Declaration, LegacyId, SecretValue, SecretsErrorCode, Session,
    SystemKeyring,
};
use ix_trace_rs::trace;

#[test]
#[trace("FR-080-AC-9", "FR-204-AC-7")]
fn age_operations_refuse_unverified_platforms_before_creating_state()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?.join("uncreated-user-root");
    let declaration = Declaration::legacy(LegacyId::try_new("core.github-token")?, None)?;
    let code = SecretsErrorCode::AgeUnavailable;
    for selector in [None, Some(OsString::from("isolated"))] {
        let isolated = selector.is_some();
        let session = Session::new(
            BackendMode::AgeFile,
            SystemKeyring,
            AgeStores::new(root.clone(), selector, None),
            |_: &str| None,
        );
        assert_eq!(
            session
                .which(&declaration)
                .expect_err("unverified platform read")
                .code(),
            code
        );
        if isolated {
            let value = SecretValue::new("synthetic-fixture");
            assert_eq!(
                session
                    .set(&declaration, &value, &|| false)
                    .expect_err("unverified platform set")
                    .code(),
                code
            );
            assert_eq!(
                session
                    .delete(&declaration, &|| false)
                    .expect_err("unverified platform delete")
                    .code(),
                code
            );
            assert_eq!(
                session
                    .import_age(&|| false)
                    .expect_err("unverified platform import")
                    .code(),
                code
            );
        }
    }
    let stores = AgeStores::new(root, None, None);
    for refused in [
        stores.check_takeover(&|| false),
        stores.take_over(&|| false).map(drop),
    ] {
        assert_eq!(
            refused.expect_err("unverified platform takeover").code(),
            code
        );
    }
    assert!(fs::read_dir(tmp.path())?.next().is_none());
    Ok(())
}

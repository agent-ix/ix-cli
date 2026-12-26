// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The operating-system keyring and the pinned npm binding on a provisioned store.
//!
//! These tests write to the real store of the account that runs them. They are
//! ignored by default. Run them only against a store provisioned for testing:
//!
//! ```text
//! IX_TEST_PLATFORM_KEYRING=disposable \
//! IX_TEST_NPM_KEYRING_MODULE=/path/to/node_modules/@napi-rs/keyring \
//! cargo test -p ix-secrets --test platform_keyring -- --ignored
//! ```

#![allow(clippy::expect_used)]

use std::process::Command;

use ix_secrets::{
    CredentialAddress, DeleteStatus, Keyring, LegacyId, Presence, SecretValue, SystemKeyring,
};
use ix_trace_rs::trace;

/// Calls one operation of the npm binding. It holds no test logic.
const NPM: &str = "const [m, account, op, value] = process.argv.slice(1);
const entry = new (require(m).Entry)('ix-cli', account);
if (op === 'set') entry.setPassword(value);
else if (op === 'delete') entry.deletePassword();
else {
  let found = null;
  try { found = entry.getPassword(); } catch {}
  process.stdout.write(found ?? '');
}";

fn require_disposable_store() {
    assert_eq!(
        std::env::var("IX_TEST_PLATFORM_KEYRING").as_deref(),
        Ok("disposable"),
        "set IX_TEST_PLATFORM_KEYRING=disposable on a provisioned test store"
    );
}

fn address(name: &str) -> (String, CredentialAddress) {
    let account = format!("ix-cli-interop.{name}-{}", std::process::id());
    let id = LegacyId::try_new(&account).expect("synthetic ID");
    (account, CredentialAddress::Legacy(id))
}

fn npm(account: &str, operation: &[&str]) -> String {
    let module =
        std::env::var("IX_TEST_NPM_KEYRING_MODULE").expect("installed @napi-rs/keyring directory");
    let output = Command::new("node")
        .args(["-e", NPM, &module, account])
        .args(operation)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 value")
}

fn read(address: &CredentialAddress) -> Option<String> {
    SystemKeyring
        .get(address)
        .expect("keyring read")
        .map(|value| value.expose_secret().to_owned())
}

#[test]
#[ignore = "writes to a provisioned operating-system keyring"]
#[trace("FR-079-AC-1", "FR-047-AC-4")]
fn npm_and_rust_operate_on_one_item() {
    require_disposable_store();
    let (account, item) = address("primary");
    let (other_account, other) = address("secondary");
    npm(&account, &["set", "from-npm"]);
    npm(&other_account, &["set", "retained"]);
    assert_eq!(read(&item).as_deref(), Some("from-npm"));
    SystemKeyring
        .set(&item, &SecretValue::new("from-rust"))
        .expect("Rust update");
    assert_eq!(npm(&account, &["get"]), "from-rust");
    assert_eq!(
        SystemKeyring.delete(&item).expect("Rust delete"),
        DeleteStatus::Deleted
    );
    assert_eq!(npm(&account, &["get"]), "");
    npm(&account, &["set", "again"]);
    npm(&account, &["delete"]);
    assert_eq!(read(&item), None);
    assert_eq!(read(&other).as_deref(), Some("retained"));
    npm(&other_account, &["delete"]);
}

#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
#[test]
#[ignore = "requires a provisioned disposable keyring and an admitted filesystem"]
#[trace("FR-204-AC-1")]
fn an_npm_keyring_credential_survives_taking_over_and_returning_age()
-> Result<(), Box<dyn std::error::Error>> {
    use ix_secrets::{AgeStores, Backend, BackendMode, CredentialSource, Declaration, Session};
    use std::ffi::OsString;

    require_disposable_store();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?.join("fixture-root");
    let stores = || AgeStores::new(root.clone(), None, None);
    let (account, _) = address("takeover");
    let declaration = Declaration::legacy(LegacyId::try_new(&account)?, None)?;
    let session = || {
        Session::new(BackendMode::Keyring, SystemKeyring, stores(), |_: &str| {
            None::<OsString>
        })
    };
    npm(&account, &["set", "from-npm"]);
    let read = || {
        let resolved = session()
            .resolve(&declaration, None)?
            .ok_or("npm keyring value is missing")?;
        assert_eq!(resolved.source, CredentialSource::Stored(Backend::Keyring));
        assert_eq!(resolved.value.expose_secret(), "from-npm");
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    read()?;
    let cancelled = || false;
    assert!(stores().take_over(&cancelled)?);
    read()?;
    assert!(stores().undo_takeover(&cancelled)?);
    read()?;
    assert_eq!(npm(&account, &["get"]), "from-npm");
    session().set(&declaration, &SecretValue::new("from-rust"), &cancelled)?;
    assert_eq!(npm(&account, &["get"]), "from-rust");
    assert_eq!(
        session().delete(&declaration, &cancelled)?,
        DeleteStatus::Deleted
    );
    assert_eq!(npm(&account, &["get"]), "");
    Ok(())
}

#[test]
#[ignore = "reads a provisioned operating-system keyring"]
#[trace("FR-079-AC-3")]
fn a_missing_item_is_absent_and_already_absent() {
    require_disposable_store();
    let (_, item) = address("missing");
    SystemKeyring.probe().expect("ready store");
    assert_eq!(
        SystemKeyring.status(&item).expect("status"),
        Presence::Absent
    );
    assert_eq!(
        SystemKeyring.delete(&item).expect("delete"),
        DeleteStatus::AlreadyAbsent
    );
}

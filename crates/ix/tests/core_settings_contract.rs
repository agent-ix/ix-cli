// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Retained FR-020 behavior at the Rust settings, credential and diagnostic boundaries.
//! The npm schema had no per-host map. The Rust schema also supplies empty auth.hosts.

#![allow(
    clippy::indexing_slicing,
    reason = "a missing member of a JSON report reads as null"
)]

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ix_cli_kit::Outcome;
use ix_config::{CORE, ConfigRoots, ConfigStore, Namespace, Origin};
use ix_secrets::{
    AgeStores, Backend, BackendMode, CredentialAddress, Declaration, DeleteStatus, Keyring,
    LegacyId, Presence, SecretValue, SecretsError, SecretsErrorCode, Session,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

type Test = Result<(), Box<dyn Error>>;

fn empty(_: &str) -> Option<OsString> {
    None
}

fn settings(directory: &Path) -> Result<ConfigStore<'static>, ix_config::ConfigError> {
    static REGISTRY: [Namespace; 1] = [CORE];
    let roots = ConfigRoots::resolve(directory, Some(OsStr::new(".config/ix")), true, &empty)?;
    ConfigStore::new(roots, &REGISTRY)
}

#[test]
#[trace("FR-075-AC-4", "FR-075-AC-5")]
fn absent_core_resolves_the_npm_defaults_without_creating_state() -> Test {
    let home = tempfile::tempdir()?;
    let store = settings(home.path())?;
    let snapshot = store.snapshot("core", &empty, &[])?;
    assert!(snapshot.incident().is_none());
    for (key, expected) in [
        ("logLevel", json!("info")),
        ("secretsBackend", json!("auto")),
        (
            "auth",
            json!({"serviceUrl": "https://auth.ix", "hosts": {}}),
        ),
        ("telemetry", json!({"enabled": false})),
        ("theme", json!("auto")),
        ("updateCheck", json!({"enabled": true, "intervalHours": 24})),
    ] {
        assert_eq!(snapshot.get(key), Some(&expected), "{key}");
        assert_eq!(snapshot.origins(key), [Origin::Default].into(), "{key}");
    }
    assert!(snapshot.get("auth.expiresAt").is_none());
    assert!(!store.roots().user().exists());
    Ok(())
}

#[test]
#[trace("FR-075-AC-4", "FR-075-AC-5")]
fn login_expiration_is_file_owned_even_when_the_service_url_is_overridden() -> Test {
    let home = tempfile::tempdir()?;
    let store = settings(home.path())?;
    let env = |name: &str| match name {
        "IX_AUTH_EXPIRES_AT" => Some(OsString::from("invalid-canary")),
        "IX_AUTH_URL" => Some(OsString::from("https://login.example.test")),
        _ => None,
    };
    let missing = store.snapshot("core", &env, &[])?;
    assert!(missing.get("auth.expiresAt").is_none());
    assert!(missing.incident().is_none());
    let expiry = "2026-12-26T08:45:00Z";
    let file = store.set("core", "auth.expiresAt", expiry)?;
    let before = fs::read(&file)?;
    let current = store.snapshot("core", &env, &[])?;
    assert_eq!(current.get("auth.expiresAt"), Some(&json!(expiry)));
    assert_eq!(current.origins("auth.expiresAt"), [Origin::User].into());
    assert_eq!(
        current.get("auth.serviceUrl"),
        Some(&json!("https://login.example.test"))
    );
    assert!(current.incident().is_none());
    assert_eq!(fs::read(file)?, before);
    Ok(())
}

#[test]
#[trace("FR-076-AC-2", "FR-077-AC-1")]
fn a_local_key_in_core_is_refused_with_a_redacted_repair_route() -> Test {
    let home = tempfile::tempdir()?;
    let store = settings(home.path())?;
    let file = store.set("core", "theme", "light")?;
    let before = fs::read(&file)?;
    let response = Command::new(env!("CARGO_BIN_EXE_ix"))
        .env_clear()
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("IX_CONFIG_ROOT", store.roots().user())
        .current_dir(home.path())
        .args([
            "--diagnostics-format=json",
            "config",
            "set",
            "core",
            "cluster.context",
            "credential-canary",
        ])
        .output()?;
    assert_eq!(fs::read(file)?, before);
    assert_eq!(
        response.status.code(),
        Some(i32::from(Outcome::Invalid.code()))
    );
    assert!(response.stdout.is_empty());
    let record: Value = serde_json::from_slice(&response.stderr)?;
    assert_eq!(record["kind"], "config_invalid");
    assert_eq!(record["reason"], "invalid_field");
    assert!(
        record["message"]
            .as_str()
            .is_some_and(|message| message.contains("cluster"))
    );
    assert!(
        record["remedy"]
            .as_str()
            .is_some_and(|hint| hint.contains("ix config edit"))
    );
    assert!(!record.to_string().contains("credential-canary"));
    Ok(())
}

/// A counting probe. Any credential access following rejection is a separate failure.
struct Probe<'a> {
    calls: &'a AtomicUsize,
    accesses: &'a AtomicUsize,
    usable: bool,
}

impl Probe<'_> {
    fn access<T>(&self) -> Result<T, SecretsError> {
        self.accesses.fetch_add(1, Ordering::Relaxed);
        Err(SecretsErrorCode::Interrupted.into())
    }
}

impl Keyring for Probe<'_> {
    fn probe(&self) -> Result<(), SecretsError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.usable {
            Ok(())
        } else {
            Err(SecretsErrorCode::KeyringUnavailable.into())
        }
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.access()
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        self.access()
    }

    fn set(&self, _: &CredentialAddress, _: &SecretValue) -> Result<(), SecretsError> {
        self.access()
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        self.access()
    }
}

#[test]
#[trace("FR-075-AC-4", "FR-078-AC-2", "FR-078-AC-7", "FR-078-AC-8")]
fn core_selection_carries_the_probe_result_through_each_storage_operation() -> Test {
    let home = tempfile::tempdir()?;
    let store = settings(home.path())?;
    let declaration = Declaration::legacy(LegacyId::try_new("core.fixture")?, None)?;
    let root = home.path().join("isolated");
    for (mode, ready) in [
        ("auto", true),
        ("auto", false),
        ("keyring", false),
        ("age-file", true),
    ] {
        let config = store.snapshot(
            "core",
            &|name: &str| (name == "IX_SECRETS_BACKEND").then(|| mode.into()),
            &[],
        )?;
        let selected = config
            .get("secretsBackend")
            .and_then(Value::as_str)
            .ok_or("missing backend")?;
        assert_eq!(selected, mode);
        let probes = AtomicUsize::new(0);
        let accesses = AtomicUsize::new(0);
        let session = Session::new(
            BackendMode::try_from(selected)?,
            Probe {
                calls: &probes,
                accesses: &accesses,
                usable: ready,
            },
            AgeStores::new(root.clone(), None),
            empty,
        );
        if mode == "keyring" {
            let value = SecretValue::new("disposable-fixture");
            for refusal in [
                session.resolve(&declaration, None).err(),
                session.which(&declaration).err(),
                session.set(&declaration, &value, &|| false).err(),
                session.replace(&declaration, &value, &|| false).err(),
                session.delete(&declaration, &|| false).err(),
            ] {
                assert_eq!(
                    refusal.map(|error| error.code()),
                    Some(SecretsErrorCode::KeyringUnavailable)
                );
            }
        } else {
            let decision = session.selected_backend()?;
            let expected = if mode == "auto" && ready {
                Backend::Keyring
            } else {
                Backend::AgeFile
            };
            assert_eq!(decision.backend(), expected);
            assert_eq!(
                decision.fallback(),
                (!ready).then_some(SecretsErrorCode::KeyringUnavailable)
            );
            if expected == Backend::Keyring {
                assert_eq!(
                    session.which(&declaration).err().map(|error| error.code()),
                    Some(SecretsErrorCode::Interrupted)
                );
            } else {
                // An isolated root without a shared-store takeover record must
                // refuse the write before looking up any operator credential.
                let value = SecretValue::new("disposable-fixture");
                let refusal = session.set(&declaration, &value, &|| false).err();
                assert_eq!(
                    refusal.map(|error| error.code()),
                    Some(SecretsErrorCode::SharedAgeReadOnly)
                );
            }
            assert_eq!(session.selected_backend()?.backend(), expected);
        }
        assert_eq!(
            accesses.load(Ordering::Relaxed),
            usize::from(mode == "auto" && ready)
        );
        assert_eq!(
            probes.load(Ordering::Relaxed),
            usize::from(mode != "age-file")
        );
        assert!(!root.exists());
    }
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bidirectional npm and Rust credential interoperability on an isolated macOS Keychain.

#![cfg(target_os = "macos")]

use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_secrets::{CredentialAddress, DeleteStatus, Keyring, LegacyId, SecretValue, SystemKeyring};
use ix_trace_rs::trace;
use serde_json::Value;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const SERVICE: &str = "ix-cli";
const SECURITY: &str = "/usr/bin/security";
const NAPI: &str = r#"
const [modulePath, service, account, op, value] = process.argv.slice(1);
const { Entry } = require(modulePath);
const entry = new Entry(service, account);
try {
  const result = op === 'set' ? entry.setPassword(value)
    : op === 'delete' ? entry.deletePassword() : entry.getPassword();
  process.stdout.write(JSON.stringify({ result: result ?? null }));
} catch (error) {
  process.stdout.write(JSON.stringify({ code: error.code ?? null, message: error.message }));
}
"#;

struct Fixture {
    keychain: PathBuf,
    node: PathBuf,
    npm: PathBuf,
    accounts: [String; 3],
    admitted: bool,
}

impl Fixture {
    fn open() -> Result<Self> {
        if std::env::var("IX_TEST_PLATFORM_KEYRING").as_deref() != Ok("disposable") {
            return Err(
                io::Error::other("This test requires a disposable Keychain session.").into(),
            );
        }
        let keychain = absolute_fixture("IX_TEST_KEYCHAIN_PATH")?;
        let metadata = keychain.metadata()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || !keychain
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"ix-test-"))
        {
            return Err(io::Error::other("Use a dedicated ix-test-*.keychain-db file.").into());
        }
        let node = absolute_fixture("IX_TEST_KEYCHAIN_NODE")?;
        let npm = absolute_fixture("IX_TEST_NPM_KEYRING_MODULE")?;
        let metadata: Value = serde_json::from_slice(&std::fs::read(npm.join("package.json"))?)?;
        if metadata["name"] != "@napi-rs/keyring" || metadata["version"] != "1.3.0" {
            return Err(io::Error::other(
                "The fixture requires the locked @napi-rs/keyring 1.3.0.",
            )
            .into());
        }
        let unique = tempfile::tempdir()?;
        let suffix = unique
            .path()
            .file_name()
            .ok_or_else(|| io::Error::other("No scratch name"))?
            .to_string_lossy()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let accounts =
            ["primary", "secondary", "control"].map(|role| format!("ix-keychain.{role}-{suffix}"));
        for account in &accounts {
            LegacyId::try_new(account)?;
        }
        let mut fixture = Self {
            keychain,
            node,
            npm,
            accounts,
            admitted: false,
        };
        fixture.verify_scope()?;
        fixture.admitted = true;
        Ok(fixture)
    }

    fn verify_scope(&self) -> Result<()> {
        for command in ["default-keychain", "list-keychains"] {
            let output = Command::new(SECURITY)
                .args([command, "-d", "user"])
                .output()?;
            let text = checked(&output, command)?;
            let mut paths = text.lines().map(str::trim).filter(|line| !line.is_empty());
            let path = paths
                .next()
                .and_then(|line| line.strip_prefix('"'))
                .and_then(|line| line.strip_suffix('"'));
            if paths.next().is_some()
                || path
                    .map(Path::new)
                    .and_then(|path| path.canonicalize().ok())
                    .as_deref()
                    != Some(self.keychain.as_path())
            {
                return Err(io::Error::other("The default and sole user search entry must both be the named disposable Keychain.").into());
            }
        }
        Ok(())
    }

    fn npm(&self, account: &str, operation: &str, value: &str) -> Result<Value> {
        self.verify_scope()?;
        let output = Command::new(&self.node)
            .args(["-e", NAPI, "--"])
            .arg(&self.npm)
            .args([SERVICE, account, operation, value])
            .output()?;
        Ok(serde_json::from_str(checked(&output, "NAPI process")?)?)
    }

    fn security(&self, operation: &str, account: &str, options: &[&str]) -> io::Result<Output> {
        Command::new(SECURITY)
            .args([operation, "-s", SERVICE, "-a", account])
            .args(options)
            .arg(&self.keychain)
            .output()
    }

    fn roundtrip(&self) -> Result<()> {
        let [account, sibling, control] = &self.accounts;
        let address = CredentialAddress::Legacy(LegacyId::try_new(account)?);
        let sibling_address = CredentialAddress::Legacy(LegacyId::try_new(sibling)?);

        // This one synthetic control item allows all readers so tool-generated ACLs cannot
        // obscure whether the binding is looking up the same item in the isolated store.
        let control_output = self.security(
            "add-generic-password",
            control,
            &["-A", "-w", "test-tool-control"],
        )?;
        checked(&control_output, "seed explicit control item")?;
        let control_address = CredentialAddress::Legacy(LegacyId::try_new(control)?);
        self.verify_scope()?;
        assert_eq!(
            SystemKeyring
                .get(&control_address)?
                .as_ref()
                .map(SecretValue::expose_secret),
            Some("test-tool-control")
        );
        let read_control = self.npm(control, "get", "")?;
        // Retain the ACL-relaxed control even when the primary direction fails earlier.
        eprintln!("NAPI explicit Keychain control: {read_control}");
        let missing = self.npm(account, "get", "")?;
        let set = self.npm(account, "set", "test-from-npm")?;
        assert!(set.get("result").is_some(), "NAPI create: {set}");
        let sibling_set = self.npm(sibling, "set", "test-sibling")?;
        assert!(
            sibling_set.get("result").is_some(),
            "NAPI sibling create: {sibling_set}"
        );
        let physical = self.security("find-generic-password", account, &[])?;
        assert!(
            physical.status.success(),
            "npm-created item is absent in the named Keychain: {}",
            String::from_utf8_lossy(&physical.stderr)
        );
        self.verify_scope()?;
        assert_eq!(
            SystemKeyring
                .get(&address)?
                .as_ref()
                .map(SecretValue::expose_secret),
            Some("test-from-npm")
        );
        self.verify_scope()?;
        SystemKeyring.set(&address, &SecretValue::new("test-from-rust"))?;
        let updated = self.npm(account, "get", "")?;
        assert_eq!(
            updated["result"], "test-from-rust",
            "NAPI read after Rust update: {updated}"
        );
        self.verify_scope()?;
        assert_eq!(SystemKeyring.delete(&address)?, DeleteStatus::Deleted);
        assert_eq!(
            self.npm(account, "get", "")?,
            missing,
            "NAPI lookup after Rust deletion"
        );
        let recreated = self.npm(account, "set", "test-recreated")?;
        assert!(
            recreated.get("result").is_some(),
            "NAPI recreate: {recreated}"
        );
        let deleted = self.npm(account, "delete", "")?;
        assert!(deleted.get("result").is_some(), "NAPI delete: {deleted}");
        self.verify_scope()?;
        assert!(SystemKeyring.get(&address)?.is_none());
        assert_eq!(
            SystemKeyring
                .get(&sibling_address)?
                .as_ref()
                .map(SecretValue::expose_secret),
            Some("test-sibling")
        );
        assert_eq!(
            read_control["result"], "test-tool-control",
            "npm/Rust roundtrip passed; NAPI explicit Keychain control: {read_control}"
        );
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.admitted {
            return;
        }
        for account in &self.accounts {
            // Explicitly scoped cleanup is safe even if the default has changed.
            let _ = self.security("delete-generic-password", account, &[]);
        }
    }
}

fn absolute_fixture(name: &str) -> Result<PathBuf> {
    let value =
        std::env::var_os(name).ok_or_else(|| io::Error::other(format!("Missing {name}")))?;
    let path = Path::new(&value);
    if !path.is_absolute() || path.file_name() == Some(OsStr::new("login.keychain-db")) {
        return Err(
            io::Error::other(format!("{name} must identify an absolute fixture path.")).into(),
        );
    }
    Ok(path.canonicalize()?)
}

fn checked<'a>(output: &'a Output, operation: &str) -> Result<&'a str> {
    if output.status.success() {
        Ok(std::str::from_utf8(&output.stdout)?)
    } else {
        Err(io::Error::other(format!(
            "{operation} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
        .into())
    }
}

#[test]
#[ignore = "requires pinned Node and npm Keychain binding and a disposable macOS Keychain session"]
#[trace("FR-079-AC-1", "FR-047-AC-4")]
fn macos_keychain_npm_rust_interop() -> Result<()> {
    Fixture::open()?.roundtrip()
}

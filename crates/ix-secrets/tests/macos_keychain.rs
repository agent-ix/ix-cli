// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bidirectional npm and Rust credential interoperability on an isolated macOS Keychain.
//!
//! The test runs in two processes. The first reads and prints the account's real
//! default Keychain and user search list. Before writing anything, it reads the
//! selection of a private `HOME` and refuses to continue if a real path appears there.
//! It then creates and selects a disposable Keychain under that `HOME` and checks that
//! the real settings are unchanged. The second process is this executable again under
//! the private `HOME`; it runs the credential roundtrip. The first process checks the
//! real settings again on exit and writes them back only if they differ or cannot be
//! read. A killed run does not reach that check; it relies on the private `HOME`
//! keeping every selection away from the real settings.
//!
//! macOS asks the user before a program reads an item that another one created. It checks
//! the item's trusted applications and its partition list. A person answers the dialogs
//! unless `IX_TEST_KEYCHAIN_HEADLESS=1` is set. Nothing but the dialog can add a trusted
//! application, so a headless run gives copies of Node and of this executable one shared
//! designated requirement before npm creates an item. The partition list still refuses
//! Rust, by code hash, until the test admits it with the Keychain password. Dialogs are
//! disabled in the Rust process, so a missing approval fails the test.

#![cfg(target_os = "macos")]

use std::error::Error;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ix_secrets::{
    CredentialAddress, DeleteStatus, Keyring, LegacyId, SecretValue, SecretsErrorCode,
    SystemKeyring,
};
use ix_trace_rs::trace;
use security_framework::os::macos::keychain::SecKeychain;
use serde_json::Value;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const SERVICE: &str = "ix-cli";
const SECURITY: &str = "/usr/bin/security";
const CODESIGN: &str = "/usr/bin/codesign";
const ID: &str = "/usr/bin/id";
const TEST_NAME: &str = "macos_keychain_npm_rust_interop";
/// Set only for the second process, to the private `HOME` the first one built.
const PRIVATE_HOME: &str = "IX_TEST_KEYCHAIN_HOME";
/// Set to `1` to run without a person who answers the access dialogs.
const HEADLESS: &str = "IX_TEST_KEYCHAIN_HEADLESS";
/// The code identity that the copies of a headless run share.
const IDENTIFIER: &str = "ix-keychain-interop-test";
/// Protects nothing: the Keychain holds synthetic items and is deleted after the run.
const PASSWORD: &str = "disposable";
const NAPI: &str = r"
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
";

/// The user-domain default Keychain and search list selected by one `HOME`.
#[derive(Debug, PartialEq, Eq)]
struct Selection {
    default: String,
    search: Vec<String>,
}

impl Selection {
    fn read(home: &Path) -> Result<Self> {
        let mut default = keychain_paths(home, "default-keychain")?;
        if default.len() != 1 {
            return Err(io::Error::other("There is no single default Keychain to restore.").into());
        }
        Ok(Self {
            default: default.remove(0),
            search: keychain_paths(home, "list-keychains")?,
        })
    }

    /// Writes this selection and reads it back. Both writes are attempted.
    fn restore(&self, home: &Path) -> Result<()> {
        let mut search = vec!["list-keychains", "-d", "user", "-s"];
        search.extend(self.search.iter().map(String::as_str));
        let listed = security_in(home, &search);
        let selected = security_in(
            home,
            &["default-keychain", "-d", "user", "-s", &self.default],
        );
        listed?;
        selected?;
        if Self::read(home)? != *self {
            return Err(io::Error::other(format!("Could not restore {self:?}")).into());
        }
        Ok(())
    }
}

/// Holds the real selection and puts it back if anything changed it.
struct RealSelection {
    home: PathBuf,
    saved: Selection,
}

impl RealSelection {
    fn record() -> Result<Self> {
        let home = account_home()?;
        if current_home()? != home {
            return Err(io::Error::other("Start this test with the account's own HOME.").into());
        }
        let saved = Selection::read(&home)?;
        eprintln!("Real Keychain selection to keep: {saved:?}");
        Ok(Self { home, saved })
    }

    /// Reads only. Refuses a private `HOME` whose selection names a real path.
    fn verify_isolated(&self, private_home: &Path) -> Result<()> {
        let mut seen = keychain_paths(private_home, "list-keychains")?;
        // A fresh HOME may have no default, which `security` reports as a failure.
        seen.extend(keychain_paths(private_home, "default-keychain").unwrap_or_default());
        if seen
            .iter()
            .any(|path| *path == self.saved.default || self.saved.search.contains(path))
        {
            return Err(io::Error::other(format!(
                "The private HOME does not isolate the real Keychain selection: {seen:?}"
            ))
            .into());
        }
        Ok(())
    }

    /// Restores if the selection differs or cannot be read, and reports either.
    fn verify_unchanged(&self) -> Result<()> {
        let found = match Selection::read(&self.home) {
            Ok(now) if now == self.saved => return Ok(()),
            Ok(now) => format!("changed to {now:?}"),
            Err(error) => format!("could not be read ({error})"),
        };
        self.saved.restore(&self.home)?;
        Err(io::Error::other(format!(
            "The real Keychain selection {found}; it has been restored."
        ))
        .into())
    }
}

impl Drop for RealSelection {
    fn drop(&mut self) {
        if let Err(error) = self.verify_unchanged() {
            eprintln!(
                "KEYCHAIN RESTORE CHECK FAILED: {error} Expected {:?}",
                self.saved
            );
        }
    }
}

fn security_in(home: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new(SECURITY)
        .args(arguments)
        .env("HOME", home)
        .output()?;
    Ok(checked(&output, &arguments.join(" "))?.to_owned())
}

fn keychain_paths(home: &Path, command: &str) -> Result<Vec<String>> {
    security_in(home, &[command, "-d", "user"])?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.strip_prefix('"')
                .and_then(|line| line.strip_suffix('"'))
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other(format!("Unreadable {command}: {line}")).into())
        })
        .collect()
}

/// The home directory in the account record, which `HOME` cannot redirect.
fn account_home() -> Result<PathBuf> {
    let output = Command::new(ID).arg("-P").output()?;
    let home = checked(&output, "id -P")?
        .trim()
        .split(':')
        .nth(8)
        .ok_or_else(|| io::Error::other("No home directory in the account record."))?;
    Ok(Path::new(home).canonicalize()?)
}

fn current_home() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set."))?;
    Ok(Path::new(&home).canonicalize()?)
}

fn headless() -> bool {
    std::env::var(HEADLESS).as_deref() == Ok("1")
}

/// Copies a program and signs the copy ad hoc with the shared designated requirement.
fn sign_copy(program: &Path, copy: &Path) -> Result<()> {
    std::fs::copy(program, copy)?;
    let requirement = format!("=designated => identifier \"{IDENTIFIER}\"");
    let output = Command::new(CODESIGN)
        .args(["--force", "--sign", "-", "--identifier", IDENTIFIER])
        .args(["--requirements", &requirement])
        .arg(copy)
        .output()?;
    checked(&output, "sign the program copy")?;
    Ok(())
}

/// The entry that stands for an ad-hoc signed program in a partition list.
fn partition(program: &Path) -> Result<String> {
    let output = Command::new(CODESIGN)
        .args(["-d", "-vvv"])
        .arg(program)
        .output()?;
    checked(&output, "read the program signature")?;
    // `codesign -d` reports on standard error.
    let hash = std::str::from_utf8(&output.stderr)?
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .ok_or_else(|| io::Error::other("The program has no code hash."))?;
    Ok(format!("cdhash:{hash}"))
}

/// Builds the disposable Keychain, proves isolation and runs the second process.
fn run_isolated() -> Result<()> {
    if std::env::var("IX_TEST_PLATFORM_KEYRING").as_deref() != Ok("disposable") {
        return Err(io::Error::other("This test requires a disposable Keychain session.").into());
    }
    // Refuse missing fixtures before any Keychain setting is read or written.
    let mut node = absolute_fixture("IX_TEST_KEYCHAIN_NODE")?;
    absolute_fixture("IX_TEST_NPM_KEYRING_MODULE")?;
    let real = RealSelection::record()?;
    let scratch = tempfile::Builder::new().prefix("ix-test-home-").tempdir()?;
    let home = scratch.path().canonicalize()?;
    std::fs::create_dir_all(home.join("Library/Preferences"))?;
    std::fs::create_dir_all(home.join("Library/Keychains"))?;
    let mut executable = std::env::current_exe()?;
    if headless() {
        for (program, name) in [(&mut node, "node"), (&mut executable, "interop")] {
            let copy = home.join(name);
            sign_copy(program, &copy)?;
            *program = copy;
        }
    }
    let keychain = home.join("Library/Keychains/ix-test-interop.keychain-db");
    let path = keychain
        .to_str()
        .ok_or_else(|| io::Error::other("The scratch path is not UTF-8."))?;

    real.verify_isolated(&home)?;
    security_in(&home, &["create-keychain", "-p", PASSWORD, path])?;
    security_in(&home, &["set-keychain-settings", path])?;
    security_in(&home, &["unlock-keychain", "-p", PASSWORD, path])?;
    security_in(&home, &["list-keychains", "-d", "user", "-s", path])?;
    security_in(&home, &["default-keychain", "-d", "user", "-s", path])?;
    // Fails, and restores, if the private HOME did not contain those selections.
    real.verify_unchanged()?;

    let status = Command::new(executable)
        .args(["--ignored", "--exact", TEST_NAME, "--nocapture"])
        .env("HOME", &home)
        .env(PRIVATE_HOME, &home)
        .env("IX_TEST_KEYCHAIN_NODE", &node)
        .env("IX_TEST_KEYCHAIN_PATH", &keychain)
        .status();
    let deleted = security_in(&home, &["delete-keychain", path]);
    real.verify_unchanged()?;
    deleted?;
    let status = status?;
    if !status.success() {
        return Err(io::Error::other(format!("The isolated roundtrip failed: {status}")).into());
    }
    Ok(())
}

struct Fixture {
    keychain: PathBuf,
    node: PathBuf,
    npm: PathBuf,
    headless: bool,
    accounts: [String; 3],
    admitted: bool,
}

impl Fixture {
    fn open() -> Result<Self> {
        let home = absolute_fixture(PRIVATE_HOME)?;
        if home == account_home()? || current_home()? != home {
            return Err(io::Error::other("The roundtrip runs only under a private HOME.").into());
        }
        let keychain = absolute_fixture("IX_TEST_KEYCHAIN_PATH")?;
        let metadata = keychain.metadata()?;
        if !keychain.starts_with(&home)
            || !metadata.is_file()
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
        if metadata.get("name").and_then(Value::as_str) != Some("@napi-rs/keyring")
            || metadata.get("version").and_then(Value::as_str) != Some("1.3.0")
        {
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
            headless: headless(),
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

    /// Checks that macOS refuses Rust each use of another program's item, then admits it.
    /// The caller reads the item afterwards and so checks that it kept its value.
    /// Outside a headless run the next read asks the person instead.
    fn approve_rust(&self, account: &str) -> Result<()> {
        if !self.headless {
            return Ok(());
        }
        let address = CredentialAddress::Legacy(LegacyId::try_new(account)?);
        let read = SystemKeyring.get(&address).map(drop);
        let update = SystemKeyring.set(&address, &SecretValue::new("test-refused"));
        let deletion = SystemKeyring.delete(&address).map(drop);
        assert_eq!(
            [read, update, deletion].map(|result| result.map_err(|error| error.code())),
            [Err(SecretsErrorCode::KeyringLocked); 3],
            "macOS must refuse Rust a read, an update and a deletion before approval"
        );
        self.admit(account)
    }

    /// Adds Rust and Node to the partition list of one item, in place of a person.
    fn admit(&self, account: &str) -> Result<()> {
        if !self.headless {
            return Ok(());
        }
        let partitions = format!(
            "{},{}",
            partition(&self.node)?,
            partition(&std::env::current_exe()?)?
        );
        let output = self.security(
            "set-generic-password-partition-list",
            account,
            &["-S", &partitions, "-k", PASSWORD],
        )?;
        checked(&output, "admit Rust and Node")?;
        eprintln!("{account}: admitted {partitions}");
        Ok(())
    }

    /// Checks an item that Rust may use, in a Keychain that nobody can change.
    fn check_read_only(&self, address: &CredentialAddress, value: &str) -> Result<()> {
        let folder = self
            .keychain
            .parent()
            .ok_or_else(|| io::Error::other("The Keychain has no folder."))?;
        // macOS replaces the file at each change, so the folder counts as well.
        let set_modes = |file: u32, directory: u32| -> io::Result<()> {
            std::fs::set_permissions(&self.keychain, Permissions::from_mode(file))?;
            std::fs::set_permissions(folder, Permissions::from_mode(directory))
        };
        set_modes(0o400, 0o500)?;
        let read = SystemKeyring.get(address);
        let update = SystemKeyring.set(address, &SecretValue::new("test-read-only"));
        let deletion = SystemKeyring.delete(address);
        // Restored before any check can fail, so that the scratch folder can be deleted.
        set_modes(0o600, 0o700)?;
        let kept = SystemKeyring.get(address)?;
        assert_eq!(kept.as_ref().map(SecretValue::expose_secret), Some(value));
        assert_eq!(read?.as_ref().map(SecretValue::expose_secret), Some(value));
        assert_eq!(
            [update, deletion.map(drop)].map(|result| result.map_err(|error| error.code())),
            [Err(SecretsErrorCode::KeyringUnavailable); 2],
            "Rust must report an update and a deletion that a read-only Keychain rejects"
        );
        assert_eq!(SystemKeyring.delete(address)?, DeleteStatus::Deleted);
        assert_eq!(SystemKeyring.delete(address)?, DeleteStatus::AlreadyAbsent);
        Ok(())
    }

    fn roundtrip(&self) -> Result<()> {
        // Held to the end: no read of a headless run may wait for a person.
        let _dialogs_disabled = self
            .headless
            .then(SecKeychain::disable_user_interaction)
            .transpose()?;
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
        // Its partition list still admits only Apple tools.
        self.approve_rust(control)?;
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
        self.approve_rust(account)?;
        self.approve_rust(sibling)?;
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
        // An update resets the partition list to the program that made it.
        self.admit(account)?;
        let updated = self.npm(account, "get", "")?;
        assert_eq!(
            updated.get("result").and_then(Value::as_str),
            Some("test-from-rust"),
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
        SystemKeyring.set(&address, &SecretValue::new("test-created-by-rust"))?;
        assert_eq!(
            SystemKeyring
                .get(&address)?
                .as_ref()
                .map(SecretValue::expose_secret),
            Some("test-created-by-rust")
        );
        self.check_read_only(&address, "test-created-by-rust")?;
        assert_eq!(
            SystemKeyring
                .get(&sibling_address)?
                .as_ref()
                .map(SecretValue::expose_secret),
            Some("test-sibling")
        );
        assert_eq!(
            read_control.get("result").and_then(Value::as_str),
            Some("test-tool-control"),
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
#[ignore = "requires pinned Node and npm Keychain binding and a macOS account; creates its own disposable Keychain"]
#[trace("FR-079-AC-1", "FR-079-AC-4", "FR-047-AC-4")]
fn macos_keychain_npm_rust_interop() -> Result<()> {
    if std::env::var_os(PRIVATE_HOME).is_some() {
        Fixture::open()?.roundtrip()
    } else {
        run_isolated()
    }
}

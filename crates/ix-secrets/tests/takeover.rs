// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Takeover of the shared age store on disposable copies of the npm layout (FR-204).

#![cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
#![allow(clippy::expect_used)]

use std::cell::Cell;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use age::{secrecy::ExposeSecret as _, x25519::Identity};
use ix_secrets::{
    AgeStores, BackendMode, Declaration, DeleteStatus, LegacyId, ModuleAddress, SecretValue,
    SecretsError, SecretsErrorCode as Code, Session, SystemKeyring,
};
use ix_trace_rs::trace;

const IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
const RECORD: &str = "rust-state/age/shared-writer.json";
const CORE: &str = "secrets.d/core.age";
const LOCAL: &str = "secrets.d/local.age";
const GITHUB: &str = "core.github-token";
const GHCR: &str = "local.ghcr-token";

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
type Credentials = Session<SystemKeyring, fn(&str) -> Option<OsString>>;

struct Home {
    _temp: tempfile::TempDir,
    root: PathBuf,
    /// The operator's `PATH`.
    programs: OsString,
}

impl Home {
    fn empty() -> Result<Self> {
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let base = temp.path().canonicalize()?;
        Ok(Self {
            _temp: temp,
            root: base.join("ix"),
            programs: std::env::join_paths([base.join("first"), base.join("second")])?,
        })
    }

    /// A home with the age store that the npm `ix` wrote.
    fn npm() -> Result<Self> {
        let home = Self::empty()?;
        for directory in [home.root.clone(), home.root.join("secrets.d")] {
            fs::create_dir(&directory)?;
            fs::set_permissions(&directory, Permissions::from_mode(0o700))?;
        }
        home.write("secrets.key", IDENTITY)?;
        home.write(CORE, BLOB)?;
        Ok(home)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.root.join(name);
        fs::write(&path, bytes)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))
    }

    fn stores(&self) -> AgeStores {
        AgeStores::new(self.root.clone(), None).with_program_path(Some(self.programs.clone()))
    }

    fn session(&self) -> Credentials {
        Session::new(
            BackendMode::AgeFile,
            SystemKeyring,
            self.stores(),
            (|_| None) as fn(&str) -> Option<OsString>,
        )
    }

    /// Every file below the root with its contents, without the writer's lock and record.
    fn store(&self) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let mut files = Vec::new();
        for directory in [self.root.clone(), self.root.join("secrets.d")] {
            for entry in fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_file() {
                    let contents = fs::read(&path)?;
                    files.push((path, contents));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    /// Decrypts a blob without the code under test.
    fn plaintext(&self, name: &str) -> Result<String> {
        let ciphertext = fs::read(self.root.join(name))?;
        let mut text = String::new();
        age::Decryptor::new(ciphertext.as_slice())?
            .decrypt(std::iter::once(&self.identity()? as &dyn age::Identity))?
            .read_to_string(&mut text)?;
        Ok(text)
    }

    /// Encrypts entries as another writer of the store does.
    fn other_writer(&self, yaml: &str) -> Result<Vec<u8>> {
        let recipient = self.identity()?.to_public();
        let encryptor =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))?;
        let mut ciphertext = Vec::new();
        let mut writer = encryptor.wrap_output(&mut ciphertext)?;
        writer.write_all(yaml.as_bytes())?;
        writer.finish()?;
        Ok(ciphertext)
    }

    fn identity(&self) -> Result<Identity> {
        let text = fs::read_to_string(self.root.join("secrets.key"))?;
        Ok(text.trim().parse::<Identity>()?)
    }

    /// Installs a package of this name behind the `ix` of a `PATH` directory.
    fn install(&self, directory: &str, manifest: &str) -> Result<PathBuf> {
        let base = self.root.parent().ok_or("fixture directory")?;
        let package = base
            .join("lib")
            .join(directory)
            .join("node_modules/@agent-ix/ix");
        fs::create_dir_all(package.join("bin"))?;
        fs::write(package.join("package.json"), manifest)?;
        let script = package.join("bin/ix.js");
        fs::write(&script, "#!/usr/bin/env node\n")?;
        fs::set_permissions(&script, Permissions::from_mode(0o755))?;
        fs::create_dir_all(base.join(directory))?;
        let program = base.join(directory).join("ix");
        symlink(&script, &program)?;
        Ok(program)
    }
}

fn declaration(id: &str) -> Declaration {
    Declaration::legacy(LegacyId::try_new(id).expect("synthetic ID"), None).expect("declaration")
}

fn token(value: &str) -> SecretValue {
    SecretValue::new(value)
}

fn code<T>(result: std::result::Result<T, SecretsError>) -> Option<Code> {
    result.err().map(|error| error.code())
}

const NEVER: &dyn Fn() -> bool = &|| false;

#[trace("FR-204-AC-1", "FR-204-AC-5", "FR-204-AC-6")]
#[test]
fn only_a_takeover_lets_rust_write_the_npm_store() -> Result {
    let home = Home::npm()?;
    let original = home.store()?;
    let refused = |home: &Home| -> Result {
        let before = home.store()?;
        for result in [
            home.session()
                .set(&declaration(GITHUB), &token("other"), NEVER),
            home.session().preflight_write(&declaration(GITHUB)),
            home.session().delete(&declaration(GITHUB), NEVER).map(drop),
        ] {
            assert_eq!(code(result), Some(Code::SharedAgeReadOnly));
        }
        assert_eq!(home.store()?, before);
        Ok(())
    };
    refused(&home)?;
    home.stores().check_takeover(NEVER)?;
    assert!(!home.root.join("rust-state").exists());

    assert!(home.stores().take_over(NEVER)?);
    assert!(!home.stores().take_over(NEVER)?);
    assert_eq!(home.store()?, original);
    let session = home.session();
    session.preflight_write(&declaration(GITHUB))?;
    session.set(&declaration(GITHUB), &token("replaced: \"x\"\n"), NEVER)?;
    session.set(&declaration("core.other"), &token("added"), NEVER)?;
    session.set(&declaration(GHCR), &token("first"), NEVER)?;
    let core = home.plaintext(CORE)?;
    assert!(
        core.contains(r#""github-token": "replaced: \"x\"\n""#),
        "{core}"
    );
    assert!(core.contains(r#""other": "added""#), "{core}");
    assert_eq!(home.plaintext(LOCAL)?, "\"ghcr-token\": \"first\"\n");
    assert_eq!(fs::read(home.root.join("secrets.key"))?, IDENTITY);

    assert_eq!(
        session.delete(&declaration("core.other"), NEVER)?,
        DeleteStatus::Deleted
    );
    assert!(!home.plaintext(CORE)?.contains("other"));
    for status in [DeleteStatus::Deleted, DeleteStatus::AlreadyAbsent] {
        assert_eq!(session.delete(&declaration(GHCR), NEVER)?, status);
        assert!(!home.root.join(LOCAL).exists());
    }
    for (path, _) in home.store()? {
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o7777, 0o600);
        assert!(path.ends_with("secrets.key") || path.ends_with(CORE));
    }

    assert!(home.stores().undo_takeover(NEVER)?);
    assert!(!home.stores().undo_takeover(NEVER)?);
    refused(&home)?;
    assert_eq!(
        home.session().which(&declaration(GITHUB))?.as_str(),
        "age-file"
    );
    Ok(())
}

#[trace("FR-204-AC-1")]
#[test]
fn a_taken_over_root_without_a_store_gets_one_in_the_npm_layout() -> Result {
    let home = Home::empty()?;
    home.stores().check_takeover(NEVER)?;
    assert!(!home.root.exists());
    assert!(home.stores().take_over(NEVER)?);
    let session = home.session();
    session.preflight_write(&declaration(GITHUB))?;
    assert_eq!(
        session.delete(&declaration(GITHUB), NEVER)?,
        DeleteStatus::AlreadyAbsent
    );
    session.set(&declaration(GITHUB), &token("value"), NEVER)?;
    session.set(&declaration(GHCR), &token("value"), NEVER)?;
    let identity = fs::read_to_string(home.root.join("secrets.key"))?;
    assert!(identity.starts_with("AGE-SECRET-KEY-1") && identity.ends_with('\n'));
    assert_eq!(home.plaintext(CORE)?, "\"github-token\": \"value\"\n");
    assert_eq!(home.store()?.len(), 3);
    assert_eq!(
        fs::metadata(home.root.join("secrets.d"))?
            .permissions()
            .mode()
            & 0o7777,
        0o700
    );

    // Ciphertext without its identity is not given a new one.
    fs::remove_file(home.root.join("secrets.key"))?;
    assert_eq!(
        code(session.set(&declaration(GITHUB), &token("new"), NEVER)),
        Some(Code::IdentityMissing)
    );
    assert!(!home.root.join("secrets.key").exists());
    Ok(())
}

#[trace("FR-204-AC-2")]
#[test]
fn an_interrupted_or_outdated_write_keeps_the_stored_bytes() -> Result {
    const OTHER: &str = "github-token: from-another-writer\nother: kept\n";
    type Write = fn(&Credentials, &dyn Fn() -> bool) -> std::result::Result<(), SecretsError>;
    let replace: Write =
        |session, check| session.set(&declaration(GITHUB), &token("replaced"), check);
    let create: Write = |session, check| session.set(&declaration(GHCR), &token("first"), check);
    let remove: Write =
        |session, check| session.delete(&declaration("core.other"), check).map(drop);
    let empty: Write = |session, check| session.delete(&declaration(GITHUB), check).map(drop);
    // Each write checks for cancellation last after it read the store, at this call.
    for (write, start, file, last) in [
        (replace, OTHER, CORE, 3),
        (create, OTHER, LOCAL, 3),
        (remove, OTHER, CORE, 2),
        (empty, "github-token: only\n", CORE, 2),
    ] {
        let home = Home::npm()?;
        home.write(CORE, &home.other_writer(start)?)?;
        home.stores().take_over(NEVER)?;
        let before = home.store()?;
        for cancelled in 1..=last {
            let calls = Cell::new(0);
            let check = || {
                calls.set(calls.get() + 1);
                calls.get() == cancelled
            };
            assert_eq!(
                code(write(&home.session(), &check)),
                Some(Code::AgeInterrupted),
                "{file} {cancelled}"
            );
            assert_eq!(home.store()?, before, "{file} {cancelled}");
        }

        let newer = home.other_writer("github-token: newer\nother: newer\n")?;
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() == last {
                home.write(file, &newer).expect("another writer");
            }
            false
        };
        assert_eq!(
            code(write(&home.session(), &check)),
            Some(Code::AgeBusy),
            "{file}"
        );
        assert_eq!(calls.get(), last, "{file}");
        assert_eq!(fs::read(home.root.join(file))?, newer);
        assert!(!home.root.join("secrets.d/.write").exists());
        // The next attempt starts from the newer contents.
        write(&home.session(), NEVER)?;
    }

    // A file that an interrupted writer left does not block the next one.
    let home = Home::npm()?;
    home.stores().take_over(NEVER)?;
    home.write("secrets.d/.write", b"partial")?;
    replace(&home.session(), NEVER)?;
    assert!(home.plaintext(CORE)?.contains("replaced"));
    assert_eq!(home.store()?.len(), 2);

    let before = home.store()?;
    let pending = home.root.join("secrets.d/.write");
    let fail_publish = || {
        if pending.exists() {
            fs::remove_file(&pending).expect("remove the staged namespace before rename");
        }
        false
    };
    assert_eq!(
        code(replace(&home.session(), &fail_publish)),
        Some(Code::AgeWriteFailed)
    );
    assert_eq!(home.store()?, before);
    Ok(())
}

#[trace("FR-204-AC-2")]
#[test]
fn a_changed_identity_is_busy_only_after_a_valid_read() -> Result {
    let replacement = Identity::generate().to_string();
    for (changed, initial_error) in [
        (None, Some(Code::IdentityMissing)),
        (Some("not an age identity"), Some(Code::IdentityInvalid)),
        (
            Some(replacement.expose_secret()),
            Some(Code::CiphertextInvalid),
        ),
    ] {
        let home = Home::npm()?;
        let before = fs::read(home.root.join(CORE))?;
        home.stores().take_over(NEVER)?;
        let pending = home.root.join("secrets.d/.write");
        let change_identity = || {
            if pending.exists() {
                match changed {
                    Some(content) => home.write("secrets.key", content.as_bytes()),
                    None => fs::remove_file(home.root.join("secrets.key")),
                }
                .expect("identity change before publication");
            }
            false
        };
        let write = |check: &dyn Fn() -> bool| {
            home.session()
                .set(&declaration(GITHUB), &token("after"), check)
        };
        assert_eq!(code(write(&change_identity)), Some(Code::AgeBusy));
        assert_eq!(fs::read(home.root.join(CORE))?, before);
        assert!(!pending.exists());
        match changed {
            Some(content) => {
                assert_eq!(fs::read(home.root.join("secrets.key"))?, content.as_bytes());
            }
            None => assert!(!home.root.join("secrets.key").exists()),
        }
        assert_eq!(code(write(NEVER)), initial_error);
        assert_eq!(fs::read(home.root.join(CORE))?, before);
    }
    Ok(())
}

#[trace("FR-204-AC-2")]
#[test]
fn a_namespace_that_becomes_structurally_invalid_is_busy_only_after_observation() -> Result {
    type Change = fn(&Path) -> io::Result<()>;
    let changes: [(Code, Change); 3] = [
        (Code::AgeAlias, |path| {
            fs::remove_file(path)?;
            fs::create_dir(path)
        }),
        (Code::PermissionsDenied, |path| {
            fs::set_permissions(path, Permissions::from_mode(0o644))
        }),
        (Code::AgeLimit, |path| {
            fs::File::options()
                .write(true)
                .open(path)?
                .set_len(16 * 1024 * 1024 + 1)
        }),
    ];
    for (initial_error, change) in changes {
        let home = Home::npm()?;
        home.stores().take_over(NEVER)?;
        let namespace = home.root.join(CORE);
        let pending = home.root.join("secrets.d/.write");
        let mode_and_size = || -> io::Result<(u32, u64)> {
            let metadata = fs::symlink_metadata(&namespace)?;
            Ok((metadata.permissions().mode(), metadata.len()))
        };
        let changed_state = Cell::new(None);
        let change_namespace = || {
            if pending.exists() {
                change(&namespace).expect("namespace change before publication");
                changed_state.set(Some(mode_and_size().expect("changed namespace")));
            }
            false
        };
        let write = |check: &dyn Fn() -> bool| {
            home.session()
                .set(&declaration(GITHUB), &token("after"), check)
        };
        assert_eq!(code(write(&change_namespace)), Some(Code::AgeBusy));
        assert_eq!(Some(mode_and_size()?), changed_state.get());
        assert!(!pending.exists());
        assert_eq!(code(write(NEVER)), Some(initial_error));
        assert_eq!(Some(mode_and_size()?), changed_state.get());
    }
    Ok(())
}

#[trace("FR-204-AC-6")]
#[test]
fn a_typescript_ix_on_the_path_blocks_takeover_and_each_write() -> Result {
    const TYPESCRIPT: &str = r#"{"name":"@agent-ix/ix","version":"0.10.3","oclif":{"bin":"ix"}}"#;
    const RUST: &str = r#"{"name":"@agent-ix/ix","version":"0.11.0"}"#;
    let home = Home::npm()?;
    let original = home.store()?;
    // The Rust package comes first on the path and is no obstacle.
    home.install("first", RUST)?;
    home.stores().check_takeover(NEVER)?;
    let program = home.install("second", TYPESCRIPT)?;
    let refusal = |result: std::result::Result<(), SecretsError>| {
        let error = result.expect_err("TypeScript ix on PATH");
        assert_eq!(error.code(), Code::TypeScriptIxPresent);
        assert_eq!(error.path(), Some(program.as_path()));
    };
    refusal(home.stores().check_takeover(NEVER));
    refusal(home.stores().take_over(NEVER).map(drop));
    assert!(!home.root.join("rust-state").exists());

    fs::remove_file(&program)?;
    assert!(home.stores().take_over(NEVER)?);
    symlink(
        home.root
            .with_file_name("lib/second/node_modules/@agent-ix/ix/bin/ix.js"),
        &program,
    )?;
    refusal(home.session().preflight_write(&declaration(GITHUB)));
    refusal(
        home.session()
            .set(&declaration(GITHUB), &token("other"), NEVER),
    );
    refusal(home.session().delete(&declaration(GITHUB), NEVER).map(drop));
    assert_eq!(home.store()?, original);
    assert_eq!(
        home.session().which(&declaration(GITHUB))?.as_str(),
        "age-file"
    );

    // Undo needs no search, and its refusal does not depend on one.
    assert!(home.stores().undo_takeover(NEVER)?);
    fs::remove_file(&program)?;
    assert_eq!(
        code(home.session().preflight_write(&declaration(GITHUB))),
        Some(Code::SharedAgeReadOnly)
    );
    Ok(())
}

#[trace("FR-204-AC-5", "FR-204-AC-6")]
#[test]
fn only_the_exact_private_record_gives_authority() -> Result {
    let home = Home::npm()?;
    home.stores().take_over(NEVER)?;
    let record = home.root.join(RECORD);
    let valid = fs::read(&record)?;
    let write = || home.session().preflight_write(&declaration(GITHUB));
    let restore = || -> Result {
        assert_eq!(code(write()), Some(Code::SharedAgeReadOnly));
        assert!(home.stores().take_over(NEVER)?);
        assert_eq!(fs::read(&record)?, valid);
        write()?;
        Ok(())
    };
    for contents in [&b""[..], b"{}\n", b"{\"version\":2,\"writer\":\"rust\"}\n"] {
        home.write(RECORD, contents)?;
        restore()?;
    }
    fs::set_permissions(&record, Permissions::from_mode(0o644))?;
    restore()?;
    let copy = home.root.join("copied-record");
    fs::rename(&record, &copy)?;
    symlink(&copy, &record)?;
    restore()?;
    assert!(fs::symlink_metadata(&record)?.is_file());
    Ok(())
}

#[trace("FR-080-AC-5", "FR-182-AC-2")]
#[test]
fn a_takeover_covers_no_module_secret_and_no_import() -> Result {
    let home = Home::npm()?;
    let id = LegacyId::try_new("mod-4-acme-tools.service-token")?;
    let module = Declaration::module(ModuleAddress::for_scope(&home.root, None, &id)?);
    let write = || home.session().set(&module, &token("value"), NEVER);
    assert_eq!(code(write()), Some(Code::SharedAgeReadOnly));
    home.stores().take_over(NEVER)?;
    let before = home.store()?;
    assert_eq!(code(write()), Some(Code::AgeSelectionInvalid));
    assert_eq!(
        code(home.session().import_age(NEVER)),
        Some(Code::AgeSelectionInvalid)
    );
    assert_eq!(home.store()?, before);
    Ok(())
}

#[trace("FR-204-AC-7")]
#[test]
fn a_store_that_rust_cannot_read_is_not_taken_over() -> Result {
    let home = Home::npm()?;
    home.write(LOCAL, b"not an age file")?;
    let before = home.store()?;
    let refused = |expected| -> Result {
        for result in [
            home.stores().check_takeover(NEVER),
            home.stores().take_over(NEVER).map(drop),
        ] {
            assert_eq!(code(result), Some(expected));
        }
        assert!(!home.root.join("rust-state").exists());
        Ok(())
    };
    refused(Code::CiphertextInvalid)?;
    assert_eq!(home.store()?, before);
    fs::remove_file(home.root.join(LOCAL))?;
    fs::set_permissions(home.root.join(CORE), Permissions::from_mode(0o640))?;
    refused(Code::PermissionsDenied)?;
    fs::set_permissions(home.root.join(CORE), Permissions::from_mode(0o600))?;
    home.stores().check_takeover(NEVER)?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[trace("FR-204-AC-7")]
#[test]
fn an_access_control_grant_refuses_takeover_and_names_the_path() -> Result {
    use exacl::{AclEntry, Perm, setfacl};

    let home = Home::npm()?;
    let before = home.store()?;
    let target = home.root.join(CORE);
    let allow = [AclEntry::allow_group("everyone", Perm::READ, None)];
    setfacl(&[&target], &allow, None)?;
    let error = home
        .stores()
        .take_over(NEVER)
        .expect_err("access control grant");
    assert_eq!(error.code(), Code::PermissionsDenied);
    assert_eq!(error.path(), Some(target.as_path()));
    assert_eq!(home.store()?, before);
    assert!(!home.root.join("rust-state").exists());
    setfacl(&[&target], &[], None)?;
    assert!(home.stores().take_over(NEVER)?);
    Ok(())
}

/// Takeover on a filesystem that the age store does not admit. `TMPDIR` selects it.
#[ignore = "requires a disposable TMPDIR on XFS, OverlayFS or an unadmitted macOS volume"]
#[trace("FR-204-AC-7")]
#[test]
fn an_unadmitted_filesystem_refuses_takeover_and_keeps_the_store() -> Result {
    let home = Home::npm()?;
    let before = home.store()?;
    for result in [
        home.stores().check_takeover(NEVER),
        home.stores().take_over(NEVER).map(drop),
    ] {
        let error = result.expect_err("unadmitted filesystem");
        assert_eq!(error.code(), Code::AgeUnavailable);
        assert!(
            error
                .path()
                .is_some_and(|refused| home.root.starts_with(refused))
        );
    }
    assert_eq!(home.store()?, before);
    assert!(!home.root.join("rust-state").exists());
    Ok(())
}

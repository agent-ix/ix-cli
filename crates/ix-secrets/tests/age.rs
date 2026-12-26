// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic verified-file and transaction tests against the real age backend.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use age::secrecy::ExposeSecret;
use age::x25519::Identity;
use ix_secrets::{
    AgeStores, BackendMode, CatalogAddress, CredentialSource, Declaration, DeleteStatus, LegacyId,
    SecretValue, SecretsErrorCode as Code, Session, SystemKeyring,
};
use ix_trace_rs::trace;
use rustix::fs::{self as native_fs, IFlags, Mode, XattrFlags};

const NPM_IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const NPM_BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
/// Written by `AgeFileBackend` of `@agent-ix/ix-cli-core` 0.12.0 from [`NPM_SCALARS`].
const NPM_SCALAR_BLOB: &[u8] =
    include_bytes!("../../../tests/compatibility/age-fixture/scalars.age");
/// JavaScript replaces a lone surrogate with U+FFFD when it encodes the value as UTF-8.
const NPM_SCALARS: &[(&str, &str)] = &[
    ("binary", "0b1010"),
    ("signed-hex", "-0x1f"),
    ("plus-hex", "+0x1"),
    ("underscore", "1_000"),
    ("date", "2024-01-01"),
    ("line-separator", "\u{2028}starts"),
    ("paragraph-separator", "\u{2029}p"),
    ("next-line", "\u{85}n"),
    ("lone-surrogate", "a\u{fffd}b"),
    ("leading-mark", "\u{feff}x"),
    ("embedded-mark", "a\u{feff}b"),
    ("only-mark", "\u{feff}"),
    ("block-mark", "one\n\u{feff}two"),
    ("low-surrogate", "\u{fffd}"),
    ("surrogate-quote", "\u{fffd}\"\\\u{fffd}: x"),
    ("literal-escape", "\\ud800"),
    ("pair", "\u{1f600}x"),
    ("integer", "9"),
    ("octal", "0o17"),
    ("float", "1.5"),
    ("infinity", ".inf"),
    ("null-word", "null"),
    ("tilde", "~"),
    ("boolean", "true"),
    ("quote", "\"x\""),
    ("backslash", "a\\b"),
    ("lead-tab", "\tb"),
    ("space", " padded "),
    ("newline", "one\ntwo\n"),
    ("newlines", "one\n\ntwo"),
    ("trail-newlines", "one\n\n"),
    ("indent-first", "  one\ntwo"),
    ("crlf", "a\r\nb\n"),
    ("nul", "a\0b"),
    ("empty", ""),
    ("jwt", "eyJhbGciOiJIUzI1NiJ9.e30.abc-_"),
];
const ISOLATED: &str = "rust-state/age/legacy";

fn age(root: &Path, isolated: bool) -> Session<SystemKeyring, fn(&str) -> Option<OsString>> {
    let store = AgeStores::new(root.to_owned(), isolated.then(|| "isolated".into()), None);
    Session::new(BackendMode::AgeFile, SystemKeyring, store, |_| None)
}

fn declaration(id: &str) -> Declaration {
    Declaration::legacy(LegacyId::try_new(id).expect("synthetic legacy ID"), None)
        .expect("declaration")
}

fn root(tmp: &tempfile::TempDir) -> PathBuf {
    tmp.path().canonicalize().expect("canonical test root")
}

fn private_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("private fixture root")
}

fn protected(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("fixture protection");
}

fn fixture_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("synthetic fixture file");
    protected(path, 0o600);
}

fn seed_npm(root: &Path) {
    fs::create_dir_all(root.join("secrets.d")).expect("legacy layout");
    protected(root, 0o700);
    protected(&root.join("secrets.d"), 0o700);
    fixture_file(&root.join("secrets.key"), NPM_IDENTITY);
    fixture_file(&root.join("secrets.d/core.age"), NPM_BLOB);
}

fn encrypt_fixture(identity: &Identity, yaml: &[u8]) -> Vec<u8> {
    let recipient = identity.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .expect("fixture recipient");
    let mut result = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut result)
        .expect("fixture encryption");
    writer.write_all(yaml).expect("fixture write");
    writer.finish().expect("fixture finish");
    result
}

#[test]
#[trace("FR-081-AC-1", "FR-080-AC-6")]
fn reserved_age_root_spelling_variants_refuse_before_creation() {
    let tmp = private_tempdir();
    let path = root(&tmp);
    let secret = declaration("core.github-token");
    let token = SecretValue::new("synthetic-fixture");
    for reserved in ["rust-state/age", "Rust-State/AGE", "RUST-STATE/age"] {
        let scoped = path.join(reserved).join("nested");
        let session = age(&scoped, true);
        assert_eq!(
            session
                .which(&secret)
                .expect_err("reserved reader root")
                .code(),
            Code::AgeAlias
        );
        assert_eq!(
            session
                .set(&secret, &token, &|| false)
                .expect_err("reserved writer root")
                .code(),
            Code::AgeAlias
        );
        assert_eq!(
            session
                .import_age(&|| false)
                .expect_err("reserved import root")
                .code(),
            Code::AgeAlias
        );
        assert!(
            fs::read_dir(&path)
                .expect("untouched fixture")
                .next()
                .is_none()
        );
    }
}

#[test]
#[trace("FR-080-AC-6")]
fn effective_posix_acl_grants_are_checked_as_part_of_the_file_mode() {
    let tmp = private_tempdir();
    let path = root(&tmp);
    seed_npm(&path);
    let session = age(&path, false);
    let secret = declaration("core.github-token");
    for (object, owner_mode) in [("secrets.key", 0o600), ("secrets.d", 0o700)] {
        let file = File::open(path.join(object)).expect("synthetic ACL object");
        apply_access_acl(
            &file,
            u16::try_from(owner_mode >> 6).expect("owner mode"),
            0,
        );
        assert_eq!(
            file.metadata()
                .expect("masked ACL mode")
                .permissions()
                .mode()
                & 0o777,
            owner_mode
        );
        assert!(matches!(
            session.which(&secret),
            Ok(CredentialSource::Stored(_))
        ));

        apply_access_acl(
            &file,
            u16::try_from(owner_mode >> 6).expect("owner mode"),
            0o6,
        );
        assert_eq!(
            file.metadata()
                .expect("effective ACL mode")
                .permissions()
                .mode()
                & 0o777,
            owner_mode | 0o60
        );
        assert_eq!(
            session
                .which(&secret)
                .expect_err("effective group mask grants access")
                .code(),
            Code::PermissionsDenied
        );
        apply_access_acl(
            &file,
            u16::try_from(owner_mode >> 6).expect("owner mode"),
            0,
        );
    }
}

fn apply_access_acl(file: &File, owner: u16, mask: u16) {
    let current = rustix::process::geteuid().as_raw();
    let unrelated = if current == 65_534 { 65_533 } else { 65_534 };
    let none = u32::MAX;
    let mut encoded = 2_u32.to_le_bytes().to_vec();
    for (tag, permissions, id) in [
        (0x01_u16, owner, none),
        (0x02, 0o6, unrelated),
        (0x04, 0, none),
        (0x10, mask, none),
        (0x20, 0, none),
    ] {
        encoded.extend(tag.to_le_bytes());
        encoded.extend(permissions.to_le_bytes());
        encoded.extend(id.to_le_bytes());
    }
    native_fs::fsetxattr(
        file,
        "system.posix_acl_access",
        &encoded,
        XattrFlags::empty(),
    )
    .expect("set fixture ACL");
}

#[test]
#[ignore = "requires a disposable TMPDIR on a casefold-enabled Linux filesystem"]
#[trace("FR-080-AC-8")]
fn native_casefolded_directory_refuses_before_state_creation() {
    let tmp = private_tempdir();
    let directory = File::open(root(&tmp)).expect("synthetic casefold parent");
    let flags = native_fs::ioctl_getflags(&directory).expect("native filesystem flags");
    native_fs::ioctl_setflags(&directory, flags | IFlags::from_bits_retain(0x4000_0000))
        .expect("enable casefold on empty fixture only");
    let path = root(&tmp);
    let scoped = path.join("new-root");
    let session = age(&scoped, true);
    let secret = declaration("core.github-token");
    let token = SecretValue::new("synthetic-fixture");
    assert_eq!(
        session
            .which(&secret)
            .expect_err("casefolded ancestor read")
            .code(),
        Code::AgeAlias
    );
    assert_eq!(
        session
            .set(&secret, &token, &|| false)
            .expect_err("casefolded ancestor write")
            .code(),
        Code::AgeAlias
    );
    assert!(
        fs::read_dir(&path)
            .expect("untouched fixture")
            .next()
            .is_none()
    );

    fs::create_dir(&scoped).expect("existing root in a casefolded parent");
    // A new directory inherits folding. Without it, only the parent is ineligible.
    let child = File::open(&scoped).expect("synthetic root");
    let inherited = native_fs::ioctl_getflags(&child).expect("inherited flags");
    native_fs::ioctl_setflags(&child, inherited - IFlags::from_bits_retain(0x4000_0000))
        .expect("disable casefold on the empty root");
    protected(&scoped, 0o700);
    protected(&path, 0o300);
    let listing = File::open(&path).err().map(|error| error.kind());
    let refused = session.set(&secret, &token, &|| false);
    protected(&path, 0o700);
    assert_eq!(
        listing,
        Some(std::io::ErrorKind::PermissionDenied),
        "fixture requires an unprivileged user"
    );
    let refused = refused.expect_err("unlistable casefolded ancestor");
    assert_eq!(refused.code(), Code::AgeAlias);
    assert_eq!(refused.path(), Some(&*path));
    assert!(
        fs::read_dir(scoped)
            .expect("untouched root")
            .next()
            .is_none()
    );
}

#[test]
#[ignore = "requires a disposable TMPDIR on an XFS filesystem"]
#[trace("FR-080-AC-7")]
fn native_xfs_directory_refuses_before_state_creation() {
    refuses_filesystem(0x5846_5342, "xfs");
}

#[test]
#[ignore = "requires a disposable TMPDIR on an OverlayFS filesystem"]
#[trace("FR-080-AC-10")]
fn native_overlay_directory_refuses_before_state_creation() {
    refuses_filesystem(0x794c_7630, "overlayfs");
}

fn refuses_filesystem(magic: i64, name: &str) {
    let tmp = private_tempdir();
    let path = root(&tmp);
    let dir = File::open(&path).expect("synthetic parent");
    let stat = native_fs::fstatfs(&dir).expect("native filesystem type");
    assert_eq!(stat.f_type, magic, "fixture requires {name}");
    let session = age(&path.join("new-root"), true);
    let secret = declaration("core.github-token");
    let token = SecretValue::new("synthetic-fixture");
    for error in [
        session.which(&secret).expect_err("read"),
        session.set(&secret, &token, &|| false).expect_err("write"),
        session.import_age(&|| false).expect_err("import"),
    ] {
        assert_eq!(error.code(), Code::AgeUnavailable);
        assert_eq!(error.filesystem(), Some(name));
        assert!(
            error
                .path()
                .is_some_and(|refused| path.starts_with(refused)),
            "{error}"
        );
    }
    assert!(
        fs::read_dir(path)
            .expect("untouched fixture")
            .next()
            .is_none()
    );
}

#[test]
#[trace("FR-080-AC-14")]
fn every_npm_scalar_form_survives_reading_and_import() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    fixture_file(&root.join("secrets.d/scalars.age"), NPM_SCALAR_BLOB);
    let isolated = age(&root, true);
    isolated.import_age(&|| false).expect("isolated import");
    let extra = declaration("scalars.added");
    isolated
        .set(&extra, &SecretValue::new("fixture-added"), &|| false)
        .expect("rewrite the imported namespace");
    for session in [age(&root, false), isolated] {
        for (name, value) in NPM_SCALARS {
            let resolved = session
                .resolve(&declaration(&format!("scalars.{name}")), None)
                .expect("readable npm value")
                .expect("npm entry");
            assert_eq!(resolved.value.expose_secret(), *value, "{name}");
        }
    }
}

#[test]
#[trace("FR-080-AC-2", "FR-080-AC-11")]
fn refusals_name_the_path_and_preserve_its_mode() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let secret = declaration("core.github-token");
    let token = SecretValue::new("synthetic-fixture");
    for (object, weak, strict) in [
        ("", 0o775, 0o700),
        ("", 0o702, 0o700),
        ("secrets.d", 0o750, 0o700),
        ("secrets.key", 0o000, 0o600),
        ("secrets.key", 0o640, 0o600),
        ("secrets.d/core.age", 0o604, 0o600),
    ] {
        let path = root.join(object);
        // Joining an empty name would add a trailing separator.
        let path: PathBuf = path.components().collect();
        protected(&path, weak);
        let mut refusals = vec![
            age(&root, false).which(&secret).expect_err("shared read"),
            age(&root, true)
                .import_age(&|| false)
                .expect_err("isolated import"),
        ];
        if object.is_empty() {
            refusals.push(
                age(&root, true)
                    .set(&secret, &token, &|| false)
                    .expect_err("isolated write"),
            );
        }
        for error in refusals {
            assert_eq!(error.code(), Code::PermissionsDenied, "{object}");
            assert_eq!(error.path(), Some(&*path));
            assert!(error.to_string().contains(&path.display().to_string()));
        }
        assert_eq!(
            fs::metadata(&path)
                .expect("refused object")
                .permissions()
                .mode()
                & 0o7777,
            weak
        );
        protected(&path, strict);
    }
}

#[test]
#[trace("FR-080-AC-13")]
fn search_only_ancestors_and_inherited_setgid_are_admitted() {
    let tmp = private_tempdir();
    let parent = root(&tmp);
    let ancestor = parent.join("home");
    let selected = ancestor.join("config");
    fs::create_dir(&ancestor).expect("fixture ancestor");
    fs::create_dir(&selected).expect("fixture root");
    seed_npm(&selected);
    for directory in [selected.clone(), selected.join("secrets.d")] {
        protected(&directory, 0o2700);
    }
    protected(&ancestor, 0o311);
    let secret = declaration("core.github-token");
    let shared = age(&selected, false).which(&secret);
    let isolated = age(&selected, true);
    let imported = isolated.import_age(&|| false);
    let written = isolated.set(
        &declaration("core.added"),
        &SecretValue::new("fixture-added"),
        &|| false,
    );
    let absent = age(&ancestor.join("absent"), false).which(&secret);
    protected(&ancestor, 0o700);

    assert_eq!(shared.expect("shared read").as_str(), "age-file");
    imported.expect("isolated import");
    written.expect("isolated write");
    let absent = absent.expect_err("absent child of an unlistable directory");
    assert_eq!(absent.code(), Code::PermissionsDenied);
    assert_eq!(absent.path(), Some(&*ancestor));

    // A caseless name leaves the parent's case sensitivity unproven.
    let caseless = ancestor.join("1234");
    fs::create_dir(&caseless).expect("caseless fixture root");
    protected(&caseless, 0o700);
    protected(&ancestor, 0o300);
    let refused = age(&caseless, false).which(&secret);
    protected(&ancestor, 0o700);
    let refused = refused.expect_err("unproven case sensitivity");
    assert_eq!(refused.code(), Code::PermissionsDenied);
    assert_eq!(refused.path(), Some(&*ancestor));

    // Listing the selected root itself is required.
    protected(&selected, 0o300);
    let refused = age(&selected, false).which(&secret);
    protected(&selected, 0o700);
    assert_eq!(
        refused.expect_err("unlistable root").path(),
        Some(&*selected)
    );
}

#[test]
#[trace("FR-080-AC-2", "FR-080-AC-12")]
fn links_and_special_files_in_the_store_are_aliases() {
    let tmp = private_tempdir();
    let parent = root(&tmp);
    let root = parent.join("config");
    fs::create_dir(&root).expect("fixture root");
    seed_npm(&root);
    let secret = declaration("core.github-token");
    let refuses = |selected: &Path, path: &Path| {
        let error = age(selected, false)
            .which(&secret)
            .expect_err("aliased object");
        assert_eq!(error.code(), Code::AgeAlias, "{}", path.display());
        assert_eq!(error.path(), Some(path));
    };
    let link = parent.join("link");
    symlink(&root, &link).expect("root link");
    refuses(&link, &link);

    let moved = parent.join("moved");
    for object in ["secrets.key", "secrets.d", "secrets.d/core.age"] {
        let path = root.join(object);
        fs::rename(&path, &moved).expect("displace the object");
        symlink(&moved, &path).expect("object link");
        refuses(&root, &path);
        fs::remove_file(&path).expect("remove the link");
        if object != "secrets.d" {
            native_fs::mkfifoat(native_fs::CWD, &path, Mode::RUSR | Mode::WUSR)
                .expect("fixture FIFO");
            refuses(&root, &path);
            fs::remove_file(&path).expect("remove the FIFO");
            fs::create_dir(&path).expect("directory in place of a file");
            refuses(&root, &path);
            fs::remove_dir(&path).expect("remove the directory");
        }
        fs::rename(&moved, &path).expect("restore the object");
    }
    assert_eq!(
        age(&root, false)
            .which(&secret)
            .expect("restored store")
            .as_str(),
        "age-file"
    );
}

#[test]
#[trace("FR-080-AC-1", "FR-080-AC-3", "FR-047-AC-4")]
fn npm_format_is_readable_but_shared_age_rejects_mutations() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    let secret = declaration("core.github-token");
    for subdir in ["selected", "override"] {
        let selected = root.join(subdir);
        let session = age(&selected, false);
        assert_eq!(
            session.which(&secret).expect("empty store"),
            CredentialSource::Unset
        );
        assert!(!selected.exists());
        seed_npm(&selected);
        let resolved = session
            .resolve(&secret, None)
            .expect("legacy fixture")
            .expect("fixture value");
        assert_eq!(resolved.source.as_str(), "age-file");
        assert_ne!(resolved.value.expose_secret(), "");
        assert_eq!(
            session
                .set(&secret, &SecretValue::new("fixture-replacement"), &|| false)
                .expect_err("shared set refused")
                .code(),
            Code::SharedAgeReadOnly
        );
        assert_eq!(
            session
                .delete(&secret, &|| false)
                .expect_err("shared remove refused")
                .code(),
            Code::SharedAgeReadOnly
        );
        assert_eq!(
            fs::read(selected.join("secrets.key")).expect("unchanged source identity"),
            NPM_IDENTITY
        );
        assert_eq!(
            fs::read(selected.join("secrets.d/core.age")).expect("unchanged source blob"),
            NPM_BLOB
        );
        assert!(!selected.join("rust-state").exists());
    }
}

#[test]
#[trace("FR-080-AC-2")]
fn invalid_identity_ciphertext_yaml_and_aliases_remain_typed() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let secret = declaration("core.github-token");
    let key = root.join("secrets.key");
    let blob = root.join("secrets.d/core.age");
    let session = age(&root, false);
    protected(&key, 0o644);
    assert_eq!(
        session.which(&secret).expect_err("weak permissions").code(),
        Code::PermissionsDenied
    );
    assert_eq!(
        fs::metadata(&key)
            .expect("permissions")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    fs::remove_file(&key).expect("remove fixture identity");
    assert_eq!(
        session.which(&secret).expect_err("missing identity").code(),
        Code::IdentityMissing
    );
    assert!(!key.exists());
    fixture_file(&key, b"malformed-identity");
    assert_eq!(
        session.which(&secret).expect_err("invalid identity").code(),
        Code::IdentityInvalid
    );
    assert_eq!(
        fs::read(&key).expect("uncorrected identity"),
        b"malformed-identity"
    );

    let identity = Identity::generate();
    fixture_file(&key, identity.to_string().expose_secret().as_bytes());
    assert_eq!(
        session
            .which(&secret)
            .expect_err("different identity")
            .code(),
        Code::CiphertextInvalid
    );
    for yaml in [
        b"github-token: 9\n".as_slice(),
        b"github-token: first\ngithub-token: second\n",
        b"[first, second]\n",
    ] {
        let encrypted = encrypt_fixture(&identity, yaml);
        fixture_file(&blob, &encrypted);
        assert_eq!(
            session
                .which(&secret)
                .expect_err("invalid secret map")
                .code(),
            Code::CiphertextInvalid
        );
        assert_eq!(fs::read(&blob).expect("uncorrected blob"), encrypted);
    }
    let linked = root.join("duplicate.age");
    fs::hard_link(&blob, &linked).expect("fixture alias");
    assert_eq!(
        session.which(&secret).expect_err("hardlink").code(),
        Code::AgeAlias
    );
    fs::remove_file(&blob).expect("remove one alias");
    symlink(&linked, &blob).expect("fixture symlink");
    assert_eq!(
        session.which(&secret).expect_err("symlink").code(),
        Code::AgeAlias
    );
}

#[test]
#[trace("FR-081-AC-1", "FR-081-AC-3", "FR-081-AC-4", "FR-047-AC-4")]
fn import_keeps_all_namespaces_but_creates_separate_owner_only_state() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let identity: Identity = std::str::from_utf8(NPM_IDENTITY)
        .expect("fixture text")
        .trim()
        .parse()
        .expect("fixture identity");
    let other = encrypt_fixture(&identity, b"token: fixture-unregistered-value\n");
    fixture_file(&root.join("secrets.d/unregistered.age"), &other);
    let shared = age(&root, false);
    assert_eq!(
        shared
            .import_age(&|| false)
            .expect_err("explicit selection required")
            .code(),
        Code::AgeSelectionInvalid
    );
    let isolated = age(&root, true);
    let absent = declaration("core.absent");
    assert_eq!(
        isolated.delete(&absent, &|| false).expect("absent delete"),
        DeleteStatus::AlreadyAbsent
    );
    assert!(!root.join("rust-state").exists());
    isolated.import_age(&|| false).expect("isolated import");
    assert_eq!(
        isolated
            .import_age(&|| false)
            .expect_err("cannot overwrite initialized store")
            .code(),
        Code::AgeDestinationOccupied
    );
    let imported = declaration("unregistered.token");
    assert_eq!(
        isolated
            .resolve(&imported, None)
            .expect("lookup")
            .expect("present")
            .value
            .expose_secret(),
        "fixture-unregistered-value"
    );
    for (file, original) in [
        ("secrets.key", NPM_IDENTITY),
        ("secrets.d/core.age", NPM_BLOB),
        ("secrets.d/unregistered.age", other.as_slice()),
    ] {
        assert_eq!(
            fs::read(root.join(file)).expect("unchanged legacy material"),
            original
        );
        assert_ne!(
            fs::read(root.join(ISOLATED).join(file)).expect("fresh isolated material"),
            original
        );
        assert_eq!(
            fs::metadata(root.join(ISOLATED).join(file))
                .expect("private file")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::metadata(root.join(ISOLATED).join("secrets.d"))
            .expect("private directory")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        isolated
            .delete(&imported, &|| false)
            .expect("delete last value"),
        DeleteStatus::Deleted
    );
    assert!(
        !root
            .join(ISOLATED)
            .join("secrets.d/unregistered.age")
            .exists()
    );
    assert!(root.join(ISOLATED).join("secrets.key").exists());
}

#[test]
#[trace("FR-083-AC-4")]
fn legacy_import_cannot_populate_the_isolated_catalog_store() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let isolated = age(&root, true);
    isolated.import_age(&|| false).expect("isolated import");
    let catalog = Declaration::catalog(
        CatalogAddress::for_verified_source(
            &root,
            "test-source",
            "test-publisher",
            "https://example.test/index.json",
            "core/github-token",
        )
        .expect("catalog address"),
    );
    assert!(
        isolated
            .resolve(&catalog, None)
            .expect("catalog not imported")
            .is_none()
    );
    isolated
        .set(&catalog, &SecretValue::new("fixture-catalog"), &|| false)
        .expect("separate catalog store");
    assert!(
        root.join("rust-state/age/catalog/secrets.d/catalog.age")
            .is_file()
    );
    assert!(
        age(&root, false)
            .resolve(&catalog, None)
            .expect("shared catalog lookup")
            .is_none()
    );
}

#[test]
#[trace("FR-081-AC-1", "FR-081-AC-2", "FR-081-AC-3")]
fn refused_initial_publication_leaves_recoverable_private_staging() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let session = age(&root, true);
    let staged = root.join("rust-state/age/.legacy-stage/secrets.d/core.age");
    let fail_at_publish = || staged.is_file();
    assert_eq!(
        session
            .set(
                &declaration("core.token"),
                &SecretValue::new("fixture-first"),
                &fail_at_publish
            )
            .expect_err("interrupted first write")
            .code(),
        Code::AgeInterrupted
    );
    assert!(!root.join(ISOLATED).exists());
    assert_eq!(
        session
            .which(&declaration("core.token"))
            .expect("unpublished stage is ineligible"),
        CredentialSource::Unset
    );

    let blob = root.join("secrets.d/core.age");
    fixture_file(&blob, b"corrupt encrypted fixture");
    assert_eq!(
        session
            .import_age(&|| false)
            .expect_err("corrupt import")
            .code(),
        Code::CiphertextInvalid
    );
    assert!(!root.join(ISOLATED).exists());
    assert_eq!(
        fs::read(&blob).expect("preserved corrupt source"),
        b"corrupt encrypted fixture"
    );
    fixture_file(&blob, NPM_BLOB);
    session
        .import_age(&|| false)
        .expect("retry can recover abandoned stage");
    assert!(root.join(ISOLATED).join("secrets.key").exists());
    assert!(!staged.exists());
    let aliased = age(&root.join(ISOLATED), true);
    assert_eq!(
        aliased
            .preflight_set(&declaration("core.token"))
            .expect_err("isolated path as user root")
            .code(),
        Code::AgeAlias
    );
}

#[test]
#[trace("FR-081-AC-3")]
fn an_observed_legacy_write_refuses_import_before_publication() {
    use std::cell::Cell;

    let tmp = private_tempdir();
    let root = root(&tmp);
    seed_npm(&root);
    let identity: Identity = std::str::from_utf8(NPM_IDENTITY)
        .expect("fixture text")
        .trim()
        .parse()
        .expect("fixture identity");
    let updated_blob = encrypt_fixture(&identity, b"github-token: fixture-updated-by-npm\n");
    let source = root.join("secrets.d/core.age");
    let staged = root.join("rust-state/age/.legacy-stage/secrets.d/core.age");
    let updated = Cell::new(false);
    let simulate_legacy_write = || {
        if staged.is_file() && !updated.replace(true) {
            fixture_file(&source, &updated_blob);
        }
        false
    };
    let session = age(&root, true);
    assert_eq!(
        session
            .import_age(&simulate_legacy_write)
            .expect_err("source changed during validation")
            .code(),
        Code::AgeSourceChanged
    );
    assert!(updated.get());
    assert_eq!(fs::read(&source).expect("source bytes"), updated_blob);
    assert!(!root.join(ISOLATED).exists());
    session.import_age(&|| false).expect("quiescent retry");
    assert_eq!(
        session
            .resolve(&declaration("core.github-token"), None)
            .expect("lookup")
            .expect("newly imported value")
            .value
            .expose_secret(),
        "fixture-updated-by-npm"
    );
}

#[test]
#[trace("FR-081-AC-2")]
fn a_busy_store_refuses_then_recovers_when_the_writer_releases() {
    use rustix::fs::{self as sys, FlockOperation, OFlags};

    let tmp = private_tempdir();
    let root = root(&tmp);
    let parent = root.join("rust-state/age");
    fs::create_dir_all(&parent).expect("fixture state parent");
    protected(&root.join("rust-state"), 0o700);
    protected(&parent, 0o700);
    let lock = sys::open(
        parent.join(".legacy.lock"),
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .expect("fixture lock");
    sys::flock(&lock, FlockOperation::LockExclusive).expect("held by another open description");
    let session = age(&root, true);
    let declaration = declaration("core.token");
    let value = SecretValue::new("fixture-locked-value");
    assert_eq!(
        session
            .set(&declaration, &value, &|| false)
            .expect_err("bounded wait")
            .code(),
        Code::AgeBusy
    );
    assert!(!root.join(ISOLATED).exists());
    drop(lock);
    session
        .set(&declaration, &value, &|| false)
        .expect("write allowed after release");
    assert_eq!(
        session
            .which(&declaration)
            .expect("published credentials")
            .as_str(),
        "age-file"
    );
}

#[test]
#[trace("FR-081-AC-2")]
fn a_new_namespace_cannot_exceed_the_persisted_inventory_limit() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    let session = age(&root, true);
    let existing = declaration("core.token");
    let value = SecretValue::new("fixture-kept");
    session
        .set(&existing, &value, &|| false)
        .expect("initial store");
    let blobs = root.join(ISOLATED).join("secrets.d");
    let ciphertext = fs::read(blobs.join("core.age")).expect("synthetic blob");
    for index in 0..1023 {
        fixture_file(&blobs.join(format!("fixture-{index}.age")), &ciphertext);
    }
    let extra = declaration("extra.token");
    assert_eq!(
        session
            .set(&extra, &value, &|| false)
            .expect_err("namespace limit reached")
            .code(),
        Code::AgeLimit
    );
    assert!(!blobs.join("extra.age").exists());
    assert_eq!(
        session.which(&existing).expect("preserved store").as_str(),
        "age-file"
    );
}

#[test]
#[trace("FR-081-AC-2", "FR-081-AC-4")]
fn simultaneous_first_writes_and_edits_preserve_all_entries() {
    let tmp = private_tempdir();
    let root = root(&tmp);
    for ids in [["core.first", "core.second"], ["core.third", "core.fourth"]] {
        let barrier = Arc::new(Barrier::new(2));
        std::thread::scope(|scope| {
            for id in ids {
                let barrier = Arc::clone(&barrier);
                let root = &root;
                scope.spawn(move || {
                    let session = age(root, true);
                    barrier.wait();
                    session
                        .set(&declaration(id), &SecretValue::new(id), &|| false)
                        .expect("serialized write");
                });
            }
        });
    }
    let session = age(&root, true);
    for id in ["core.first", "core.second", "core.third", "core.fourth"] {
        assert_eq!(
            session
                .resolve(&declaration(id), None)
                .expect("lookup")
                .expect("retained entry")
                .value
                .expose_secret(),
            id
        );
    }
    assert_eq!(
        fs::read_dir(root.join(ISOLATED))
            .expect("published directory")
            .count(),
        2
    );
}

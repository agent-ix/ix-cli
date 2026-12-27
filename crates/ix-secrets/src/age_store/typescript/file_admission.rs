// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::symlink;

use ix_trace_rs::trace;
use rustix::fs::{CWD, Mode, mkfifoat};

use super::{MANIFEST, MAX_MANIFEST, Package, manifest, read_bounded};

#[test]
#[trace("FR-204-AC-6")]
fn nonregular_package_manifests_preserve_the_conservative_fallback() -> io::Result<()> {
    let scratch = tempfile::tempdir()?;
    let package = scratch.path().join("@agent-ix/ix");
    fs::create_dir_all(&package)?;
    let path = package.join(MANIFEST);

    mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR)?;
    assert!(
        matches!(read_bounded(&path, MAX_MANIFEST), Err(error) if error.kind() == ErrorKind::InvalidData)
    );
    assert!(matches!(manifest(&package), Some(Package::TypeScript)));
    Ok(())
}

#[test]
#[trace("FR-204-AC-6")]
fn a_linked_manifest_in_an_ordinary_checkout_still_identifies_the_package() -> io::Result<()> {
    let scratch = tempfile::tempdir()?;
    let checkout = scratch.path().join("checkout");
    fs::create_dir(&checkout)?;
    let target = scratch.path().join("real.json");
    symlink(&target, checkout.join(MANIFEST))?;

    fs::write(&target, br#"{"name":"@agent-ix/ix","oclif":{}}"#)?;
    assert!(matches!(manifest(&checkout), Some(Package::TypeScript)));
    fs::write(&target, br#"{"name":"@agent-ix/ix"}"#)?;
    assert!(matches!(manifest(&checkout), Some(Package::Rust)));
    Ok(())
}

#[test]
#[trace("FR-204-AC-6")]
fn only_complete_manifests_within_the_read_limit_are_classified() -> io::Result<()> {
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join(MANIFEST);
    fs::write(&path, b"12345")?;

    assert_eq!(read_bounded(&path, 5)?, b"12345");
    assert!(
        matches!(read_bounded(&path, 4), Err(error) if error.kind() == ErrorKind::FileTooLarge)
    );
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Rejected Cargo replacements restore both executable and ownership receipt.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use ix_marketplace::GitRevision;
use ix_trace_rs::trace;

use super::{PreviousInstall, Rejection, UpdateError, rollback_error};
use crate::update::owner::{self, CargoInstall, Evidence, Owner};

const OLD_REVISION: &str = "1111111111111111111111111111111111111111";
const NEW_REVISION: &str = "2222222222222222222222222222222222222222";

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    executable: PathBuf,
    install: CargoInstall,
    original_receipt: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let executable = root
            .join("bin")
            .join(format!("ix{}", std::env::consts::EXE_SUFFIX));
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"old executable").unwrap();
        let original_receipt = receipt(OLD_REVISION);
        fs::write(root.join(".crates.toml"), &original_receipt).unwrap();
        Self {
            _directory: directory,
            install: CargoInstall {
                executable: executable.clone(),
                root: root.clone(),
                revision: GitRevision::try_new(OLD_REVISION).unwrap(),
            },
            root,
            executable,
            original_receipt,
        }
    }

    fn classify(&self) -> Owner {
        let root = self.root.clone();
        let env = move |name: &str| {
            (name == "CARGO_INSTALL_ROOT").then(|| OsString::from(root.as_os_str()))
        };
        owner::classify(&Evidence {
            executable: &self.executable,
            revision: OLD_REVISION,
            env: &env,
        })
    }
}

fn receipt(revision: &str) -> Vec<u8> {
    format!(
        "[v1]\n\"ix 1.0.0 (git+{}#{revision})\" = [\"ix{}\"]\n",
        super::super::owner::REPOSITORY,
        std::env::consts::EXE_SUFFIX
    )
    .into_bytes()
}

#[trace("FR-141-AC-3")]
#[test]
fn rejected_candidate_restores_binary_and_receipt_so_cargo_ownership_still_proves() {
    let fixture = Fixture::new();
    assert!(matches!(fixture.classify(), Owner::Cargo(_)));

    let previous = PreviousInstall::capture(&fixture.install).unwrap();
    fs::write(&fixture.executable, b"unverified replacement").unwrap();
    fs::write(fixture.root.join(".crates.toml"), receipt(NEW_REVISION)).unwrap();

    let error = rollback_error(&fixture.install, previous, Rejection::Revision);

    assert!(matches!(error, UpdateError::RolledBack { .. }));
    assert_eq!(fs::read(&fixture.executable).unwrap(), b"old executable");
    assert_eq!(
        fs::read(fixture.root.join(".crates.toml")).unwrap(),
        fixture.original_receipt
    );
    let Owner::Cargo(install) = fixture.classify() else {
        panic!("restored executable and receipt must prove Cargo ownership");
    };
    assert_eq!(install.revision.as_str(), OLD_REVISION);
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The catalog of the standard download, copied from an official catalog in memory.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ix_dist::{Code, bundled_catalog};
use ix_marketplace::{
    CatalogError, CatalogErrorCode, CatalogFetcher, CatalogIndex, CatalogSource, PackageFetcher,
    PackageLocation, PackageRelease,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

type TestResult = Result<(), Box<dyn Error>>;

const PLATFORMS: [&str; 3] = ["linux/aarch64", "linux/x86_64", "macos/aarch64"];

/// A Quoin that installs one specification module, and other files as the real one does. It
/// refuses a caller's variable, because it must see only `PATH` and its own home.
const QUOIN: &str = r#"#!/bin/sh
set -eu
[ "$*" = "module ensure-defaults" ]
[ -z "${CARGO_MANIFEST_DIR+set}" ]
modules="$IX_HOME/filament/modules"
mkdir -p "$modules/spec-artifacts-iso/schemas" "$HOME/other"
echo "name: iso" > "$modules/spec-artifacts-iso/manifest.yaml"
echo "{}" > "$modules/spec-artifacts-iso/schemas/FR.json"
echo done > "$modules/spec-artifacts-iso/.quoin-extract-complete"
echo "{}" > "$IX_HOME/filament/registry.json"
"#;

/// The files of a module package with this program.
fn package(program: &str) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_size(program.len() as u64);
    header.set_mode(0o755);
    archive
        .append_data(&mut header, "bin/quoin", program.as_bytes())
        .and_then(|()| archive.into_inner())
        .unwrap_or_default()
}

struct Official {
    quoin: String,
    index: Value,
    assets: BTreeMap<String, Vec<u8>>,
    requested: RefCell<Vec<String>>,
}

impl Official {
    /// Two starter sets, of which only the newer one can be the bundled one, and a module
    /// outside both.
    fn new() -> Self {
        Self::with_quoin(QUOIN)
    }

    fn with_quoin(program: &str) -> Self {
        let mut official = Self {
            quoin: program.to_owned(),
            index: json!({"schema_version": 1, "publisher": "agent-ix", "entries": []}),
            assets: BTreeMap::new(),
            requested: RefCell::default(),
        };
        official.list("flow", "0.3.0", &[]);
        official.list("flow", "0.4.1", &[]);
        official.list("quire", "0.60.0", &[]);
        official.list(
            "quoin",
            "0.54.1",
            &[("flow", ">=0.1.0"), ("quire", ">=0.59.0")],
        );
        official.list("signet", "0.1.0", &[]);
        let quire = ("quire", "=0.60.0");
        let quoin = ("quoin", "=0.54.1");
        official.list("starter", "0.9.0", &[("flow", "=0.3.0"), quire, quoin]);
        official.list("starter", "0.10.0", &[("flow", "=0.4.1"), quire, quoin]);
        official
    }

    fn list(&mut self, name: &str, version: &str, needs: &[(&str, &str)]) {
        self.list_on(&PLATFORMS, name, version, needs);
    }

    fn list_on(&mut self, on: &[&str], name: &str, version: &str, needs: &[(&str, &str)]) {
        let mut artifacts = Vec::new();
        for platform in on {
            let file = format!("{name}-{version}-{}.tar", platform.replace('/', "-"));
            let bytes = if name == "quoin" {
                package(&self.quoin)
            } else {
                format!("package {file}").into_bytes()
            };
            artifacts.push(json!({
                "platform": platform,
                "digest": format!("sha256:{}", hex::encode(Sha256::digest(&bytes))),
                "location": file,
            }));
            self.assets.insert(format!("v{version}/{file}"), bytes);
        }
        let needs: Vec<_> = needs
            .iter()
            .map(
                |(name, version)| json!({"module": format!("agent-ix/{name}"), "version": version}),
            )
            .collect();
        let entry = json!({
            "name": name, "version": version, "contributions": ["command"],
            "release": {
                "packages": {"repository": "agent-ix/tools", "tag": format!("v{version}")},
                "artifacts": artifacts,
                "dependencies": needs,
                "contributions": [{"key": {"kind": "command", "name": name}, "members": []}],
            },
        });
        if let Some(entries) = self.index.get_mut("entries").and_then(Value::as_array_mut) {
            entries.push(entry);
        }
    }

    /// Turns the last listed release into a bundle of one command of `member`.
    fn bundle(&mut self, member: &str) -> TestResult {
        let entries = self.index.get_mut("entries").and_then(Value::as_array_mut);
        let last = entries.and_then(|entries| entries.last_mut());
        let entry = last.ok_or("no entries")?;
        let name = entry.get("name").cloned().ok_or("no name")?;
        *entry.get_mut("contributions").ok_or("no kinds")? = json!(["bundle"]);
        *entry
            .pointer_mut("/release/contributions")
            .ok_or("no contributions")? = json!([{
            "key": {"kind": "bundle", "name": name},
            "members": [{
                "module": format!("agent-ix/{member}"), "kind": "command", "name": member,
            }],
        }]);
        Ok(())
    }

    fn unlist(&mut self, name: &str) {
        if let Some(entries) = self.index.get_mut("entries").and_then(Value::as_array_mut) {
            entries.retain(|entry| entry.get("name") != Some(&json!(name)));
        }
    }

    fn withdraw(&mut self, name: &str, version: &str, status: &str) -> TestResult {
        let digests: Vec<_> = PLATFORMS
            .iter()
            .filter_map(|platform| {
                let file = format!("{name}-{version}-{}.tar", platform.replace('/', "-"));
                self.assets.get(&format!("v{version}/{file}"))
            })
            .map(|bytes| format!("sha256:{}", hex::encode(Sha256::digest(bytes))))
            .collect();
        self.index.as_object_mut().ok_or("no index")?.insert(
            "withdrawals".into(),
            json!([{
                "module": format!("agent-ix/{name}"), "version": version, "digests": digests,
                "status": status, "reason": "test", "revision": 1,
            }]),
        );
        Ok(())
    }
}

impl CatalogFetcher for Official {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        assert_eq!(source, &CatalogSource::official()?);
        Ok(self.index.to_string().into_bytes())
    }
}

impl PackageFetcher for Official {
    fn fetch_package(
        &self,
        _: &CatalogSource,
        location: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        Err(CatalogError::new(
            CatalogErrorCode::FetchFailed,
            format!("{} is not beside the index", location.as_str()),
        ))
    }

    fn fetch_release_asset(
        &self,
        release: &PackageRelease,
        name: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        assert_eq!(release.repository(), "agent-ix/tools");
        let asset = format!("{}/{}", release.tag(), name.as_str());
        self.requested.borrow_mut().push(asset.clone());
        self.assets
            .get(&asset)
            .cloned()
            .ok_or_else(|| CatalogError::new(CatalogErrorCode::FetchFailed, "no such asset"))
    }
}

fn listed(directory: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let index = CatalogIndex::read_file(&directory.join("ix-index.json"))?;
    let entries = index.entries().iter();
    Ok(entries
        .map(|entry| format!("{} {}", entry.name().as_str(), entry.version()))
        .collect())
}

fn names(directory: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

#[test]
#[trace("FR-214-AC-16")]
fn the_bundled_catalog_is_the_newest_starter_set_and_nothing_else() -> TestResult {
    let mut official = Official::new();
    official.withdraw("flow", "0.3.0", "blocked")?;
    let directory = tempfile::tempdir()?;
    let packages = bundled_catalog(&official, directory.path())?;

    let index = CatalogIndex::read_file(&directory.path().join("ix-index.json"))?;
    assert_eq!(
        listed(directory.path())?,
        [
            "flow 0.4.1",
            "quire 0.60.0",
            "quoin 0.54.1",
            "starter 0.10.0"
        ]
    );
    // Each entry keeps its published metadata, and the decisions of the catalog stay.
    let official_index = CatalogIndex::decode(official.index.to_string().as_bytes())?;
    for entry in index.entries() {
        assert!(official_index.entries().contains(entry));
    }
    assert_eq!(index.declarations(), official_index.declarations());

    assert_eq!(packages.len(), 4 * PLATFORMS.len());
    assert_eq!(official.requested.borrow().len(), packages.len());
    let mut expected: Vec<_> = packages.iter().map(|file| file.file.clone()).collect();
    expected.push("ix-index.json".into());
    expected.push("spec-modules".into());
    expected.sort();
    assert_eq!(names(directory.path())?, expected);
    for package in &packages {
        let bytes = fs::read(directory.path().join(&package.file))?;
        assert!(
            official
                .assets
                .iter()
                .any(|(asset, published)| asset.ends_with(&package.file) && *published == bytes)
        );
        assert_eq!(package.sha256, hex::encode(Sha256::digest(&bytes)));
    }
    Ok(())
}

#[test]
#[trace("FR-214-AC-16")]
fn the_bundled_catalog_is_what_an_install_of_the_starter_selects() -> TestResult {
    // The bundle names a command of `signet` and gives no version for that module.
    let mut official = Official::new();
    official.list("starter", "0.11.0", &[("quoin", "=0.54.1")]);
    official.bundle("signet")?;
    let directory = tempfile::tempdir()?;
    bundled_catalog(&official, directory.path())?;
    let expected = [
        "flow 0.4.1",
        "quire 0.60.0",
        "quoin 0.54.1",
        "signet 0.1.0",
        "starter 0.11.0",
    ];
    assert_eq!(listed(directory.path())?, expected);

    // `ix install agent-ix/starter` selects no pre-release.
    let mut official = Official::new();
    official.list("starter", "1.0.0-rc.1", &[("flow", "=0.4.1")]);
    let directory = tempfile::tempdir()?;
    bundled_catalog(&official, directory.path())?;
    assert!(listed(directory.path())?.contains(&"starter 0.10.0".to_owned()));
    Ok(())
}

#[test]
#[trace("FR-214-AC-16")]
fn an_incomplete_withdrawn_or_changed_set_gives_no_catalog() -> TestResult {
    let refused = |official: &Official| -> Result<Option<Code>, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let result = bundled_catalog(official, directory.path());
        assert!(!directory.path().join("ix-index.json").exists());
        Ok(result.err().map(|error| error.code()))
    };
    for missing in ["starter", "quire"] {
        let mut official = Official::new();
        official.unlist(missing);
        assert_eq!(refused(&official)?, Some(Code::Inputs), "{missing}");
        assert!(official.requested.borrow().is_empty(), "{missing}");
    }

    // The newest bundle pins a release that one of its members does not accept.
    let mut official = Official::new();
    official.list(
        "starter",
        "0.11.0",
        &[("quire", "<0.60.0"), ("quoin", "=0.54.1")],
    );
    assert_eq!(refused(&official)?, Some(Code::Inputs));
    // The bundle names a command of a module that is not listed.
    let mut official = Official::new();
    official.list("starter", "0.11.0", &[("flow", "=0.4.1")]);
    official.bundle("relay")?;
    assert_eq!(refused(&official)?, Some(Code::Inputs));
    // One platform of the bundle has no package of a member.
    let mut official = Official::new();
    official.list_on(&["linux/x86_64"], "flow", "0.5.0", &[]);
    official.list("starter", "0.11.0", &[("flow", "=0.5.0")]);
    assert_eq!(refused(&official)?, Some(Code::Inputs));
    assert!(official.requested.borrow().is_empty());

    for (status, expected) in [
        ("advisory", Some(Code::Inputs)),
        ("blocked", Some(Code::Inputs)),
        ("lifted", None),
    ] {
        let mut official = Official::new();
        official.withdraw("quire", "0.60.0", status)?;
        let directory = tempfile::tempdir()?;
        let result = bundled_catalog(&official, directory.path());
        assert_eq!(result.err().map(|error| error.code()), expected, "{status}");
    }

    let mut official = Official::new();
    let package = "v0.54.1/quoin-0.54.1-macos-aarch64.tar";
    official.assets.insert(package.into(), b"other".to_vec());
    assert_eq!(refused(&official)?, Some(Code::Mismatch));
    official.assets.remove(package);
    assert_eq!(refused(&official)?, Some(Code::Inputs));

    let directory = tempfile::tempdir()?;
    fs::write(directory.path().join("stray"), "")?;
    let Err(stray) = bundled_catalog(&Official::new(), directory.path()) else {
        return Err("a directory with a file is refused".into());
    };
    assert_eq!(stray.code(), Code::Inputs);
    assert_eq!(names(directory.path())?, ["stray"]);
    Ok(())
}

#[test]
#[trace("FR-214-AC-17")]
fn the_bundled_catalog_holds_the_specification_modules_that_its_quoin_installs() -> TestResult {
    let directory = tempfile::tempdir()?;
    bundled_catalog(&Official::new(), directory.path())?;
    let modules = directory.path().join("spec-modules");
    assert_eq!(names(&modules)?, ["spec-artifacts-iso"]);
    let module = modules.join("spec-artifacts-iso");
    assert_eq!(
        names(&module)?,
        [".quoin-extract-complete", "manifest.yaml", "schemas"]
    );
    assert_eq!(fs::read(module.join("manifest.yaml"))?, b"name: iso\n");
    assert_eq!(fs::read(module.join("schemas/FR.json"))?, b"{}\n");
    Ok(())
}

#[test]
#[trace("FR-214-AC-17")]
fn a_set_whose_quoin_installs_no_specification_modules_gives_no_catalog() -> TestResult {
    let refused = |official: &Official, reason: &str| -> TestResult {
        let directory = tempfile::tempdir()?;
        let Err(error) = bundled_catalog(official, directory.path()) else {
            return Err(format!("a catalog although: {reason}").into());
        };
        assert_eq!(error.code(), Code::Inputs, "{reason}");
        assert!(error.to_string().contains(reason), "{error}");
        assert!(!directory.path().join("ix-index.json").exists(), "{reason}");
        Ok(())
    };
    let link = format!("{QUOIN}ln -s manifest.yaml \"$modules/spec-artifacts-iso/alias\"\n");
    for (program, reason) in [
        ("#!/bin/sh\necho no network >&2\nexit 1\n", "no network"),
        ("#!/bin/sh\nexit 0\n", "installed no specification module"),
        (&link, "alias is not a regular file"),
    ] {
        refused(&Official::with_quoin(program), reason)?;
    }

    // The set runs on this platform, but its Quoin does not.
    let mut official = Official::new();
    official.list("starter", "0.11.0", &[("flow", "=0.4.1")]);
    refused(&official, "has no quoin package")
}

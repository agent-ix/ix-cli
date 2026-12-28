// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic module packages in a local catalog of the `agent-ix` publisher.

use std::env::consts::{ARCH, OS};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use ix_marketplace::{ArtifactDigest, CatalogSource, manifest_contributions};
use ix_module::manifest::{MANIFEST_FILE, ModuleManifest};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One published package as a lock node.
#[allow(
    dead_code,
    reason = "the command tests resolve packages through the catalog"
)]
pub(crate) struct Published {
    pub(crate) node: Value,
    pub(crate) digest: ArtifactDigest,
    pub(crate) file: PathBuf,
}

/// Unpack a published package as a module directory that an operator can link.
#[allow(dead_code, reason = "most tests link a directory that they wrote")]
pub(crate) fn unpack(package: &Published, directory: &Path) -> Result<(), Box<dyn Error>> {
    tar::Archive::new(fs::File::open(&package.file)?).unpack(directory)?;
    Ok(())
}

/// The catalog source that lists every package published in `directory`.
#[allow(
    dead_code,
    reason = "the official source needs no registration in its test"
)]
pub(crate) fn source(directory: &Path) -> Result<CatalogSource, serde_json::Error> {
    serde_json::from_value(json!({
        "id": "fixture", "publisher": "agent-ix",
        "location": {"kind": "local", "path": directory.join("ix-index.json")},
    }))
}

#[allow(
    dead_code,
    reason = "the deployment tests publish modules without a program"
)]
/// Package `executable` as `bin/demo` and release it for this platform.
pub(crate) fn publish(
    directory: &Path,
    executable: &Path,
    manifest: &str,
    dependencies: &[&str],
) -> Result<Published, Box<dyn Error>> {
    let program = fs::read(executable).map_err(|error| {
        format!(
            "run `cargo test -p ix` without a test name to build {}: {error}",
            executable.display()
        )
    })?;
    publish_files(
        directory,
        manifest,
        &[("bin/demo", &program, 0o500)],
        dependencies,
    )
}

/// Package `files` with their modes next to the manifest and release them.
///
/// A dependency is `publisher/name`, or `publisher/name@requirement`.
pub(crate) fn publish_files(
    directory: &Path,
    manifest: &str,
    files: &[(&str, &[u8], u32)],
    dependencies: &[&str],
) -> Result<Published, Box<dyn Error>> {
    let mut archive = tar::Builder::new(Vec::new());
    let manifest_file = [(MANIFEST_FILE, manifest.as_bytes(), 0o400)];
    for &(path, bytes, mode) in manifest_file.iter().chain(files) {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len().try_into()?);
        header.set_mode(mode);
        archive.append_data(&mut header, path, bytes)?;
    }
    let bytes = archive.into_inner()?;
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));

    let parsed = ModuleManifest::parse(manifest)?;
    let contributions = manifest_contributions(&parsed)?;
    let mut kinds: Vec<_> = contributions.iter().map(|item| item.key.kind).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let location = format!("{}-{}.tar", parsed.id.name(), parsed.version);
    let file = directory.join(&location);
    fs::write(&file, bytes)?;

    let platform = format!("{OS}/{ARCH}");
    let dependencies: Vec<_> = dependencies
        .iter()
        .map(|value| value.split_once('@').unwrap_or((value, "*")))
        .collect();
    let requirements: Vec<_> = dependencies
        .iter()
        .map(|(id, version)| json!({"module": id, "version": version}))
        .collect();
    let dependencies: Vec<_> = dependencies.iter().map(|(id, _)| id).collect();
    let index = directory.join("ix-index.json");
    let mut catalog: Value = if index.exists() {
        serde_json::from_slice(&fs::read(&index)?)?
    } else {
        json!({"schema_version": 1, "publisher": "agent-ix", "entries": []})
    };
    catalog
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or("the index has no entries")?
        .push(json!({
            "name": parsed.id.name(), "version": parsed.version, "contributions": kinds,
            "release": {
                "host": parsed.compatibility.host,
                "artifacts": [{"platform": platform, "digest": digest, "location": location}],
                "dependencies": requirements, "contributions": contributions,
            },
        }));
    fs::write(index, catalog.to_string())?;
    Ok(Published {
        node: json!({
            "artifact": {
                "source": "fixture", "module": parsed.id, "version": parsed.version,
                "platform": platform, "digest": digest,
            },
            "dependencies": dependencies, "contributions": contributions,
        }),
        digest: ArtifactDigest::try_new(&digest)?,
        file,
    })
}

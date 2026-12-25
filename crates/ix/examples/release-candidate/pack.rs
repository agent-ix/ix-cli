// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Package one built binary as a native archive and an npm candidate (FR-190).

use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::Compression;
use flate2::write::GzEncoder;
use ix_trace_rs::implements;
use serde_json::json;

use crate::candidate::{
    Artifact, NpmArtifact, Previous, Publication, RECORD, Record, Refusal, Source, Target, Version,
    digest, file_digest, succeed, write_json,
};

/// State formats that a candidate writes and the previous binary has to read.
const PERSISTENCE: [&str; 2] = [
    "module-lifecycle/v1: receipts, generations and operator authority",
    "config: unversioned YAML namespaces that refuse unknown fields",
];

pub(crate) struct Request {
    pub(crate) binary: PathBuf,
    pub(crate) previous: PathBuf,
    pub(crate) source: PathBuf,
    pub(crate) out: PathBuf,
    pub(crate) source_availability: Option<String>,
}

#[implements("FR-190-AC-4")]
pub(crate) fn pack(request: &Request) -> Result<(), Refusal> {
    if request.out.symlink_metadata().is_ok() {
        return Err(Refusal::StagingExists(request.out.display().to_string()));
    }
    fs::create_dir_all(&request.out).map_err(Refusal::io(&request.out))?;
    let result = stage(request);
    if result.is_err() {
        // The directory did not exist before, so all of it is this run's partial output.
        let _ = fs::remove_dir_all(&request.out);
    }
    result
}

#[implements("FR-190-AC-1", "FR-190-AC-2", "FR-190-AC-3")]
fn stage(request: &Request) -> Result<(), Refusal> {
    let out = request
        .out
        .canonicalize()
        .map_err(Refusal::io(&request.out))?;
    let work = tempfile::tempdir().map_err(Refusal::io(&out))?;
    // Ask the copy that is packaged, so that the reported facts belong to its bytes.
    let bytes = fs::read(&request.binary).map_err(Refusal::io(&request.binary))?;
    let binary = work.path().join("ix");
    write_executable(&binary, &bytes)?;
    let version = Version::of(&binary)?;
    if version.source_state != "clean" {
        let binary = request.binary.display().to_string();
        return Err(Refusal::NotClean(binary));
    }
    // `cargo install` adds a file to its checkout, so its builds report a modified tree.
    let previous_sha256 = file_digest(&request.previous)?;
    let previous = Version::of(&request.previous)?;
    // A build directory shared between checkouts can stamp one revision into both builds.
    if previous.revision == version.revision {
        return Err(Refusal::PreviousIsCandidate(previous.revision));
    }

    let lock = at_revision(&request.source, &version.revision, "Cargo.lock")?;
    let license_text = at_revision(&request.source, &version.revision, "LICENSE")?;
    let manifest = at_revision(&request.source, &version.revision, "Cargo.toml")?;
    let license = table(&manifest, "Cargo.toml")?
        .get("workspace")
        .and_then(|value| value.get("package")?.get("license")?.as_str())
        .map(str::to_owned)
        .ok_or_else(|| Refusal::CheckFailed("the workspace names no license".to_owned()))?;

    let target = Target {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
    };
    let stem = format!("ix-{}-{}-{}", version.version, target.os, target.arch);
    let native = format!("{stem}.tar.gz");
    archive(&out.join(&native), &stem, &bytes, &license_text)?;
    let package = npm_package(work.path(), &out, &version, &license, &bytes, &license_text)?;
    let npm_file = format!(
        "{}-{}.tgz",
        package.trim_start_matches('@').replace('/', "-"),
        version.version
    );

    let toolchain = {
        let mut command = Command::new("rustc");
        command.arg("--version");
        String::from_utf8_lossy(&succeed(command)?.stdout)
            .trim()
            .to_owned()
    };
    let record = Record {
        schema_version: 1,
        version: version.version,
        target,
        license,
        source: Source {
            revision: version.revision,
            cargo_lock_sha256: digest(&lock),
            git_dependencies: git_dependencies(&lock)?,
            toolchain,
        },
        binary_sha256: digest(&bytes),
        native: Artifact {
            sha256: file_digest(&out.join(&native))?,
            file: native,
        },
        npm: NpmArtifact {
            package,
            sha256: file_digest(&out.join(&npm_file))?,
            file: npm_file,
        },
        previous: Previous {
            version: previous.version,
            revision: previous.revision,
            binary_sha256: previous_sha256,
        },
        persistence: PERSISTENCE.map(str::to_owned).to_vec(),
        staging: request.out.display().to_string(),
        publication: Publication {
            state: "private-staging".to_owned(),
            source_availability: request.source_availability.clone(),
        },
    };
    write_json(&out.join(RECORD), &record)
}

fn write_executable(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    fs::write(path, bytes).map_err(Refusal::io(path))?;
    fs::set_permissions(path, Permissions::from_mode(0o755)).map_err(Refusal::io(path))
}

fn at_revision(source: &Path, revision: &str, file: &str) -> Result<Vec<u8>, Refusal> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(source)
        .args(["show", &format!("{revision}:{file}")]);
    succeed(command)
        .map(|output| output.stdout)
        .map_err(|_| Refusal::UnknownRevision(revision.to_owned()))
}

fn table(bytes: &[u8], context: &str) -> Result<toml::Table, Refusal> {
    let text = std::str::from_utf8(bytes).map_err(Refusal::data(context))?;
    toml::from_str(text).map_err(Refusal::data(context))
}

fn git_dependencies(lock: &[u8]) -> Result<Vec<String>, Refusal> {
    let lock = table(lock, "Cargo.lock")?;
    let sources: BTreeSet<String> = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|package| package.get("source")?.as_str())
        .filter(|source| source.starts_with("git+"))
        .map(str::to_owned)
        .collect();
    Ok(sources.into_iter().collect())
}

/// Write `<stem>/ix` and `<stem>/LICENSE` with fixed ownership and times.
fn archive(path: &Path, stem: &str, binary: &[u8], license: &[u8]) -> Result<(), Refusal> {
    let file = File::create(path).map_err(Refusal::io(path))?;
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::default()));
    for (name, mode, bytes) in [("LICENSE", 0o644, license), ("ix", 0o755, binary)] {
        let mut header = tar::Header::new_ustar();
        header.set_mode(mode);
        header.set_mtime(0);
        header.set_size(u64::try_from(bytes.len()).map_err(Refusal::data(name))?);
        tar.append_data(&mut header, format!("{stem}/{name}"), bytes)
            .map_err(Refusal::io(path))?;
    }
    tar.into_inner()
        .and_then(GzEncoder::finish)
        .map(drop)
        .map_err(Refusal::io(path))
}

/// Pack a private, launcher-free npm package and return its name.
fn npm_package(
    work: &Path,
    out: &Path,
    version: &Version,
    license: &str,
    binary: &[u8],
    license_text: &[u8],
) -> Result<String, Refusal> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let cpu = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let name = format!("@agent-ix/ix-native-{os}-{cpu}");
    let root = work.join("package");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).map_err(Refusal::io(&bin))?;
    write_executable(&bin.join("ix"), binary)?;
    let license_path = root.join("LICENSE");
    fs::write(&license_path, license_text).map_err(Refusal::io(&license_path))?;
    write_json(
        &root.join("package.json"),
        &json!({
            "name": name,
            "version": version.version,
            "description": "Private native candidate of the Agent IX command-line host",
            "license": license,
            "private": true,
            "os": [os],
            "cpu": [cpu],
            "bin": {"ix": "bin/ix"},
            "files": ["bin/ix", "LICENSE"],
        }),
    )?;
    let mut command = Command::new("npm");
    command
        .args(["pack", "--ignore-scripts", "--pack-destination"])
        .arg(out)
        .current_dir(&root);
    succeed(command)?;
    Ok(name)
}

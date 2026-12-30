// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! npm packages with the archived binaries.

use std::collections::BTreeSet;
use std::path::Path;

use ix_trace_rs::implements;
use serde_json::{Map, Value, json};

use crate::archive::git;
use crate::record::Platform;
use crate::release::{Decision, SourceAvailability, admit};
use crate::{Artifact, Candidate, Code, Error, Previous, Record, Result, digest, pack, publish};

const LAUNCHER: &[u8] = include_bytes!("../npm/ix.js");
const README: &[u8] = include_bytes!("../npm/README.md");
const PREINSTALL: &[u8] = include_bytes!("../npm/preinstall.js");
const PACKAGE: &str = "@agent-ix/ix";
pub(crate) const CANDIDATE: &str = "candidate.json";

/// Makes npm packages and the candidate manifest from every archive in `directory`.
///
/// `previous` is the tag of the release before this candidate.
///
/// # Errors
/// Refuses records that disagree with each other or with their archives, an unknown tag,
/// and a directory that already has a candidate.
#[implements(
    "FR-214-AC-2",
    "FR-214-AC-3",
    "FR-214-AC-6",
    "FR-214-AC-7",
    "FR-214-AC-8",
    "FR-205-AC-2",
    "FR-057-AC-4"
)]
pub fn assemble(repository: &Path, directory: &Path, previous: &str) -> Result<Candidate> {
    assemble_as(repository, directory, previous, SourceAvailability::Pending)
}

/// Does what [`assemble`] does and lets npm publish the packages, as the owner decided.
///
/// # Errors
/// Refuses what [`assemble`] refuses, a version that is not a release above the last
/// TypeScript version, and a checkout that is not the commit of the archives.
#[implements("FR-214-AC-13", "FR-057-AC-4")]
pub fn assemble_approved(
    repository: &Path,
    directory: &Path,
    previous: &str,
    decision: Decision,
) -> Result<Candidate> {
    let availability = SourceAvailability::Approved(decision);
    assemble_as(repository, directory, previous, availability)
}

fn assemble_as(
    repository: &Path,
    directory: &Path,
    previous: &str,
    source_availability: SourceAvailability,
) -> Result<Candidate> {
    let platforms = Record::read_all(directory)?;
    let Some((first, rest)) = platforms.split_first() else {
        return Err(Error::new(Code::Platform, "the directory has no archives"));
    };
    if let Some(other) = rest.iter().find(|record| !same_source(first, record)) {
        let message = format!("{} and {} differ in source", first.target, other.target);
        return Err(Error::new(Code::Mismatch, message));
    }
    admit_platforms(&platforms)?;
    let private = source_availability == SourceAvailability::Pending;
    if !private {
        admit(repository, first)?;
    }
    let tag = format!("refs/tags/{previous}^{{commit}}");
    let commit = git(repository, &["rev-parse", "--verify", &tag]).map_err(|_| {
        let message = format!("this repository has no release tag {previous}");
        Error::new(Code::Inputs, message)
    })?;
    let previous = Previous {
        tag: previous.to_owned(),
        revision: String::from_utf8_lossy(&commit).trim().to_owned(),
    };
    let license = git(
        repository,
        &["show", &format!("{}:LICENSE", first.revision)],
    )?;
    let mut packages = Vec::new();
    let mut dependencies = Map::new();
    let (mut systems, mut processors) = (BTreeSet::new(), BTreeSet::new());
    for record in &platforms {
        let platform = Platform::of(record)?;
        let contents = record.contents(directory)?;
        let name = format!("{PACKAGE}-{}-{}", platform.npm_os, platform.npm_cpu);
        let mut manifest = manifest(record, &name, private);
        manifest.insert("os".into(), json!([platform.npm_os]));
        manifest.insert("cpu".into(), json!([platform.npm_cpu]));
        if let Some(glibc) = &record.glibc {
            manifest.insert("libc".into(), json!(["glibc"]));
            manifest.insert("ix".into(), json!({"glibc": glibc}));
        }
        let beside: Vec<_> = contents
            .catalog
            .iter()
            .map(|(name, bytes)| (format!("package/bin/{name}"), bytes))
            .collect();
        let mut files: Vec<(&str, &[u8], u32)> = vec![("package/bin/ix", &contents.binary, 0o755)];
        files.extend(
            beside
                .iter()
                .map(|(name, bytes)| (name.as_str(), bytes.as_slice(), 0o644)),
        );
        packages.push(package(record, &name, manifest, &files, &license)?);
        dependencies.insert(name, json!(record.version));
        systems.insert(platform.npm_os);
        processors.insert(platform.npm_cpu);
    }
    let mut launcher = manifest(first, PACKAGE, private);
    launcher.insert("bin".into(), json!({"ix": "bin/ix.js"}));
    launcher.insert(
        "scripts".into(),
        json!({"preinstall": "node bin/preinstall.js"}),
    );
    launcher.insert("engines".into(), json!({"node": ">=18"}));
    launcher.insert("os".into(), json!(systems));
    launcher.insert("cpu".into(), json!(processors));
    launcher.insert("optionalDependencies".into(), Value::Object(dependencies));
    packages.push(package(
        first,
        PACKAGE,
        launcher,
        &[
            ("package/bin/ix.js", LAUNCHER, 0o755),
            ("package/bin/preinstall.js", PREINSTALL, 0o644),
            ("package/README.md", README, 0o644),
        ],
        &license,
    )?);

    let candidate = Candidate {
        source_availability,
        previous,
        npm: packages
            .iter()
            .map(|(artifact, _)| artifact.clone())
            .collect(),
        platforms,
    };
    for (artifact, bytes) in &packages {
        publish(&directory.join(&artifact.file), bytes)?;
    }
    let json = serde_json::to_vec_pretty(&candidate)
        .map_err(|error| Error::new(Code::Storage, error.to_string()))?;
    publish(&directory.join(CANDIDATE), &json)?;
    Ok(candidate)
}

/// Refuses a set for which npm would admit the launcher on a platform without a binary.
///
/// npm checks `os` and `cpu` separately, so it admits every combination of the two. macOS
/// on Intel is admitted without a binary: the launcher's preinstall script refuses it.
#[implements("FR-214-AC-7")]
fn admit_platforms(records: &[Record]) -> Result<()> {
    let pairs: BTreeSet<_> = records
        .iter()
        .map(|record| Platform::of(record).map(|platform| (platform.npm_os, platform.npm_cpu)))
        .collect::<Result<_>>()?;
    for (os, _) in &pairs {
        for (_, cpu) in &pairs {
            if !pairs.contains(&(*os, *cpu)) && (*os, *cpu) != ("darwin", "x64") {
                let message = format!(
                    "npm would also install these packages on {os}-{cpu}, which has no archive; add it or assemble fewer platforms"
                );
                return Err(Error::new(Code::Platform, message));
            }
        }
    }
    Ok(())
}

fn same_source(one: &Record, other: &Record) -> bool {
    let source = |record: &Record| {
        (
            record.version.clone(),
            record.revision.clone(),
            record.license.clone(),
            record.inputs.clone(),
            record.state_formats.clone(),
            record.inventory.clone(),
            record.catalog.clone(),
        )
    };
    source(one) == source(other)
}

/// Members that all packages have. `private` makes npm refuse to publish them.
fn manifest(record: &Record, name: &str, private: bool) -> Map<String, Value> {
    let mut members: Map<String, Value> = [
        ("name", json!(name)),
        ("version", json!(record.version)),
        ("description", json!("The Agent IX command-line tool")),
        ("license", json!(record.license)),
        (
            "repository",
            json!({"type": "git", "url": "git+https://github.com/agent-ix/ix-cli.git"}),
        ),
        ("gitHead", json!(record.revision)),
    ]
    .into_iter()
    .map(|(member, value)| (member.to_owned(), value))
    .collect();
    if private {
        members.insert("private".into(), json!(true));
    }
    members
}

fn package(
    record: &Record,
    name: &str,
    manifest: Map<String, Value>,
    files: &[(&str, &[u8], u32)],
    license: &[u8],
) -> Result<(Artifact, Vec<u8>)> {
    let file = format!(
        "{}-{}.tgz",
        name.trim_start_matches('@').replace('/', "-"),
        record.version
    );
    let manifest = Value::Object(manifest).to_string();
    let common: [(&str, &[u8], u32); 2] = [
        ("package/package.json", manifest.as_bytes(), 0o644),
        ("package/LICENSE", license, 0o644),
    ];
    let bytes = pack(&[&common[..], files].concat()).map_err(Error::storage(Path::new(&file)))?;
    let sha256 = digest(&bytes);
    Ok((Artifact { file, sha256 }, bytes))
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The candidate record, its refusals and the child processes that produce its facts.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// File name of the candidate record inside a staging directory.
pub(crate) const RECORD: &str = "candidate.json";

/// Why the tool refused an operation.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    #[error("{0} does not come from a clean source tree")]
    NotClean(String),
    #[error("the source repository has no revision {0}")]
    UnknownRevision(String),
    #[error("{0} already exists")]
    StagingExists(String),
    #[error("{0} does not match its recorded digest")]
    DigestMismatch(String),
    #[error("the previous binary reports the candidate's own revision {0}")]
    PreviousIsCandidate(String),
    #[error("{0} is not a configuration directory")]
    NoConfigRoot(String),
    #[error("{0} is not the candidate binary")]
    NotCandidate(String),
    #[error("{0} is not the previous binary that the candidate records")]
    WrongPrevious(String),
    #[error("the previous binary cannot read the current state: `ix {command}` failed: {detail}")]
    Incompatible { command: String, detail: String },
    #[error("{0}")]
    CheckFailed(String),
    #[error("`{program}` failed: {detail}")]
    Program { program: String, detail: String },
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("invalid data in {context}: {detail}")]
    Data { context: String, detail: String },
}

impl Refusal {
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::NotClean(_) => "source_not_clean",
            Self::UnknownRevision(_) => "unknown_revision",
            Self::StagingExists(_) => "staging_exists",
            Self::DigestMismatch(_) => "digest_mismatch",
            Self::PreviousIsCandidate(_) => "previous_is_candidate",
            Self::NoConfigRoot(_) => "no_config_root",
            Self::NotCandidate(_) => "not_candidate",
            Self::WrongPrevious(_) => "wrong_previous",
            Self::Incompatible { .. } => "incompatible_state",
            Self::CheckFailed(_) => "check_failed",
            Self::Program { .. } => "program_failed",
            Self::Io { .. } => "io_failed",
            Self::Data { .. } => "invalid_data",
        }
    }

    pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Self {
        let context = path.display().to_string();
        move |source| Self::Io { context, source }
    }

    pub(crate) fn data<E: std::fmt::Display>(context: &str) -> impl FnOnce(E) -> Self {
        let context = context.to_owned();
        move |error| Self::Data {
            context,
            detail: error.to_string(),
        }
    }
}

/// The facts `ix version --json` reports about a binary.
#[allow(
    clippy::struct_field_names,
    reason = "the fields are the report's names"
)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Version {
    pub(crate) version: String,
    pub(crate) revision: String,
    pub(crate) source_state: String,
}

impl Version {
    /// Ask a binary for its version.
    pub(crate) fn of(binary: &Path) -> Result<Self, Refusal> {
        let mut command = Command::new(binary);
        command.env_clear().args(["version", "--json"]);
        let output = succeed(command)?;
        serde_json::from_slice(&output.stdout).map_err(Refusal::data("version output"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Record {
    pub(crate) schema_version: u8,
    pub(crate) version: String,
    pub(crate) target: Target,
    pub(crate) license: String,
    pub(crate) source: Source,
    pub(crate) binary_sha256: String,
    pub(crate) native: Artifact,
    pub(crate) npm: NpmArtifact,
    pub(crate) previous: Previous,
    pub(crate) persistence: Vec<String>,
    pub(crate) staging: String,
    pub(crate) publication: Publication,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Target {
    pub(crate) os: String,
    pub(crate) arch: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Source {
    pub(crate) revision: String,
    pub(crate) cargo_lock_sha256: String,
    pub(crate) git_dependencies: Vec<String>,
    pub(crate) toolchain: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Artifact {
    pub(crate) file: String,
    pub(crate) sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct NpmArtifact {
    pub(crate) package: String,
    pub(crate) file: String,
    pub(crate) sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Previous {
    pub(crate) version: String,
    pub(crate) revision: String,
    /// The rollback accepts this exact file, whatever tree state it reports.
    pub(crate) binary_sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Publication {
    pub(crate) state: String,
    pub(crate) source_availability: Option<String>,
}

impl Record {
    pub(crate) fn read(staging: &Path) -> Result<Self, Refusal> {
        let path = staging.join(RECORD);
        let bytes = fs::read(&path).map_err(Refusal::io(&path))?;
        serde_json::from_slice(&bytes).map_err(Refusal::data(RECORD))
    }
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn file_digest(path: &Path) -> Result<String, Refusal> {
    fs::read(path)
        .map(|bytes| digest(&bytes))
        .map_err(Refusal::io(path))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), Refusal> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(Refusal::data("report"))?;
    bytes.push(b'\n');
    fs::write(path, bytes).map_err(Refusal::io(path))
}

/// Run a command to completion without input.
pub(crate) fn output(mut command: Command) -> Result<Output, Refusal> {
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .output()
        .map_err(|source| Refusal::Io {
            context: program,
            source,
        })
}

/// Run a command that must succeed.
pub(crate) fn succeed(command: Command) -> Result<Output, Refusal> {
    let program = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(std::ffi::OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ");
    let output = output(command)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(Refusal::Program {
            program,
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! External programs used to read templates and prepare repositories.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};

use crate::{ElementError, ElementErrorCode};

/// Variables that would redirect Git to a repository selected by the caller's process.
const REPOSITORY_VARIABLES: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
];

/// The installed programs and the environment they receive.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    environment: Vec<(OsString, OsString)>,
}

impl Tools {
    /// Uses the programs on the process search path.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets one variable for every program started through this value.
    #[must_use]
    pub fn with_environment(
        mut self,
        name: impl Into<OsString>,
        value: impl Into<OsString>,
    ) -> Self {
        self.environment.push((name.into(), value.into()));
        self
    }

    /// Git with the operator's configuration and credentials, bound to no repository.
    pub(crate) fn git(&self) -> Command {
        let mut command = self.command("git");
        for variable in REPOSITORY_VARIABLES {
            command.env_remove(variable);
        }
        command
    }

    /// Git with no operator or system configuration, for reading and writing the cache.
    pub(crate) fn isolated_git(&self) -> Command {
        let mut command = self.git();
        command
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1");
        command
    }

    pub(crate) fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.envs(self.environment.iter().map(|(name, value)| (name, value)));
        command
    }
}

/// Runs a program whose output belongs to the operator. Results use stdout, so the
/// program's stdout goes to stderr.
pub(crate) fn run_visible(command: &mut Command) -> Result<ExitStatus, ElementError> {
    command
        .stdout(io::stderr())
        .status()
        .map_err(|error| unavailable(command.get_program(), &error))
}

/// Runs a program without input and collects its output.
pub(crate) fn run_captured(command: &mut Command) -> Result<Output, ElementError> {
    command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| unavailable(command.get_program(), &error))
}

fn unavailable(program: &OsStr, error: &io::Error) -> ElementError {
    let program = Path::new(program).display().to_string();
    let message = if error.kind() == io::ErrorKind::NotFound {
        format!("`{program}` is required and was not found on the search path.")
    } else {
        format!("`{program}` could not be started.")
    };
    ElementError::new(ElementErrorCode::ToolUnavailable, message)
        .with_context("io", error.kind().to_string())
        .with_context("tool", program)
}

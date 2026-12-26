// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Author-declared fixture cases and the authority they run under (FR-137).

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use ix_marketplace::ModuleOrigin;
use ix_marketplace::execution::{OperationGrant, RetainedArtifact, RouteAuthority};
use ix_module::manifest::{CommandRoute, DispatchMode, ModuleManifest};
use ix_module::protocol::{BrokerFailure, Operation, TerminalReport};
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::inspect::read_text;
use crate::{AuthoringError, InspectedModule};

/// Name of the fixture file at the root of a module directory.
pub const FIXTURE_FILE: &str = "ix-module-test.toml";
const MAX_FIXTURE_BYTES: usize = 256 * 1024;
const MAX_TIMEOUT_SECONDS: u16 = 600;

/// Fixture cases of one module, in execution order.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureSuite {
    /// Cases that run one at a time.
    pub cases: Vec<FixtureCase>,
}

/// One command invocation and the outcome that its author expects.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureCase {
    /// Name shown in results.
    pub name: String,
    /// Command root followed by the route path.
    pub command: Vec<String>,
    /// Arguments after the route path.
    #[serde(default)]
    pub arguments: Vec<String>,
    /// Time after which the case fails.
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u16,
    /// Expected outcome.
    pub expect: Expectation,
}

const fn default_timeout() -> u16 {
    30
}

impl FixtureCase {
    /// Creates a case with no arguments and the default time limit.
    #[must_use]
    pub fn new(name: String, command: Vec<String>, expect: Expectation) -> Self {
        Self {
            name,
            command,
            arguments: Vec::new(),
            timeout_seconds: default_timeout(),
            expect,
        }
    }

    /// Returns the time after which the case fails.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds.into())
    }

    /// Builds the refusal of this case.
    #[must_use]
    pub fn invalid(&self, reason: &str) -> AuthoringError {
        AuthoringError::FixtureInvalid {
            case: Some(self.name.clone()),
            reason: format!("Fixture case `{}`: {reason}", self.name.escape_debug()),
        }
    }

    /// Builds the failure of this case after its child started.
    #[must_use]
    pub fn failed(&self, reason: impl Into<String>) -> AuthoringError {
        AuthoringError::FixtureFailed {
            case: self.name.clone(),
            reason: reason.into(),
        }
    }

    fn check(&self, manifest: &ModuleManifest) -> Result<(), AuthoringError> {
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(self.invalid("the name must be nonempty single-line text."));
        }
        if !(1..=MAX_TIMEOUT_SECONDS).contains(&self.timeout_seconds) {
            return Err(self.invalid("`timeout_seconds` must be from 1 to 600."));
        }
        let mode = routes(manifest)
            .find(|(command, _)| *command == self.command)
            .map(|(_, route)| route.executable.mode)
            .ok_or_else(|| self.invalid("the module declares no such command route."))?;
        match (mode, self.expect) {
            (DispatchMode::Passthrough, Expectation::Exit(_))
            | (DispatchMode::Structured, Expectation::Report(_)) => Ok(()),
            (DispatchMode::Passthrough, Expectation::Report(_)) => {
                Err(self.invalid("a passthrough route needs an `exit` expectation."))
            }
            (DispatchMode::Structured, Expectation::Exit(_)) => {
                Err(self.invalid("a structured route needs a `report` expectation."))
            }
        }
    }
}

/// Outcome that a case must produce.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Expectation {
    /// Exit status of a passthrough executable.
    Exit(u8),
    /// Status of a structured executable's completed report.
    Report(ReportStatus),
}

/// Status of a completed structured report, without its payload or message.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportStatus {
    /// Successful result.
    Ok,
    /// Complete result with a qualified outcome.
    Partial,
    /// Request refused by a rule.
    Refused,
    /// Invalid arguments.
    Invalid,
    /// Failure in the command.
    Internal,
}

impl ReportStatus {
    /// Returns the protocol spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Refused => "refused",
            Self::Invalid => "invalid",
            Self::Internal => "internal",
        }
    }
}

impl From<&TerminalReport> for ReportStatus {
    fn from(report: &TerminalReport) -> Self {
        match report {
            TerminalReport::Ok { .. } => Self::Ok,
            TerminalReport::Partial { .. } => Self::Partial,
            TerminalReport::Refused { .. } => Self::Refused,
            TerminalReport::Invalid { .. } => Self::Invalid,
            TerminalReport::Internal { .. } => Self::Internal,
        }
    }
}

impl InspectedModule {
    /// Reads the module's fixture cases and checks them against its routes.
    ///
    /// A module without command routes needs no fixture file.
    ///
    /// # Errors
    /// Returns `fixture_invalid` for a malformed file or case and
    /// `fixture_missing` for a command route that no case covers.
    #[implements("FR-137-AC-2")]
    pub fn fixtures(&self) -> Result<FixtureSuite, AuthoringError> {
        let path = self.content().join(FIXTURE_FILE);
        let suite = if path.symlink_metadata().is_ok() {
            decode(&path)?
        } else {
            FixtureSuite::default()
        };
        let manifest = self.admitted().manifest();
        let mut names = BTreeSet::new();
        for case in &suite.cases {
            case.check(manifest)?;
            if !names.insert(&case.name) {
                return Err(case.invalid("the name is repeated."));
            }
        }
        for (command, _) in routes(manifest) {
            if !suite.cases.iter().any(|case| case.command == command) {
                return Err(AuthoringError::FixtureMissing(command.join(" ")));
            }
        }
        Ok(suite)
    }
}

fn decode(path: &Path) -> Result<FixtureSuite, AuthoringError> {
    let invalid = |reason: String| AuthoringError::FixtureInvalid { case: None, reason };
    let source = read_text(path, MAX_FIXTURE_BYTES).ok_or_else(|| {
        invalid(format!(
            "`{FIXTURE_FILE}` must be a UTF-8 file of at most 256 KiB."
        ))
    })?;
    toml::from_str(&source).map_err(|error| {
        let line = error.span().map_or(1, |span| {
            source
                .bytes()
                .take(span.start)
                .filter(|byte| *byte == b'\n')
                .count()
                + 1
        });
        invalid(format!("`{FIXTURE_FILE}` line {line}: {}", error.message()))
    })
}

fn routes(manifest: &ModuleManifest) -> impl Iterator<Item = (Vec<String>, &CommandRoute)> {
    manifest.commands.iter().flat_map(|command| {
        command.routes.iter().map(|route| {
            let path = std::iter::once(&command.root)
                .chain(&route.path)
                .cloned()
                .collect();
            (path, route)
        })
    })
}

struct Retained;

impl RetainedArtifact for Retained {}

/// Starts fixtures from the module's private copy and denies every operation.
impl RouteAuthority for InspectedModule {
    /// The author selected the directory, as an operator does for a link.
    fn origin(&self) -> ModuleOrigin {
        ModuleOrigin::Linked
    }

    #[implements("FR-137-AC-1")]
    fn launch(
        &self,
        _route: &CommandRoute,
        start: &mut dyn FnMut(&Path),
    ) -> Result<Box<dyn RetainedArtifact>, BrokerFailure> {
        // The borrowed module keeps the copy until every child has stopped.
        start(&self.content());
        Ok(Box::new(Retained))
    }

    #[implements("FR-137-AC-4")]
    fn operate(
        &self,
        _command_path: &[String],
        _operation: &Operation,
        _start: &mut dyn FnMut(&OperationGrant),
    ) -> Result<(), BrokerFailure> {
        Err(BrokerFailure::CapabilityDenied)
    }
}

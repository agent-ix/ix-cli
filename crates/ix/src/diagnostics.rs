// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host diagnostics and their process outcomes (FR-047).

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::error::ErrorKind;
use ix_authoring::{AuthoringError, AuthoringErrorCode};
use ix_cli_kit::Outcome;
use ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND;
use ix_cli_kit::streams::{DiagnosticFields, DiagnosticsFormat, Record};
use ix_config::{ConfigError, ErrorCode as ConfigErrorCode};
use ix_elements::{ElementError, ElementErrorCode};
use ix_marketplace::lifecycle::{LifecycleCause, LifecycleCode, LifecycleError};
use ix_marketplace::{CatalogError, CatalogErrorCode};
use ix_secrets::{SecretsError, SecretsErrorCode};
use ix_trace_rs::implements;
use ix_ui::{Severity, TerminalSession};

use crate::elements;
use crate::marketplace;
use crate::modules::ModuleError;
use crate::update::UpdateError;

#[derive(Clone, Copy)]
enum ErrorCode {
    CommandNotFound,
    InvalidInvocation,
    ProviderUnavailable,
    OutputFailed,
    Configuration(ConfigErrorCode),
    Cluster(ix_cluster::ErrorCode),
    Deployment(ix_deploy::DeployErrorCode),
    Discovery(ix_discovery::DiscoveryErrorCode),
    Identity(crate::identity::Code),
    Tunnel(ix_tunnel::ErrorCode),
    Element(ElementErrorCode),
    Marketplace(CatalogErrorCode),
    Secrets(SecretsErrorCode),
    Lifecycle(LifecycleCode),
    Module(&'static str),
    Update(&'static str),
    Authoring(AuthoringErrorCode),
}

impl ErrorCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::CommandNotFound => "command_not_found",
            Self::InvalidInvocation => "invalid_invocation",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::OutputFailed => "output_failed",
            Self::Configuration(reason) => configuration_kind(reason),
            Self::Cluster(reason) => cluster_kind(reason),
            Self::Deployment(reason) => reason.as_str(),
            Self::Discovery(reason) => reason.as_str(),
            Self::Identity(reason) => reason.as_str(),
            Self::Tunnel(reason) => reason.as_str(),
            Self::Element(reason) => reason.as_str(),
            Self::Marketplace(reason) => reason.as_str(),
            Self::Secrets(reason) => reason.as_str(),
            Self::Lifecycle(reason) => reason.as_str(),
            Self::Module(kind) | Self::Update(kind) => kind,
            Self::Authoring(reason) => reason.as_str(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum HostError {
    #[error("Unknown command.")]
    UnknownCommand,
    #[error("`ix local cluster up` is unavailable.")]
    RemovedClusterUp,
    #[error("{0}")]
    InvalidInvocation(&'static str),
    #[error("`ix update --registry` requires an npm distribution of Rust IX.")]
    UnsupportedRegistry,
    #[error("`ix {route}` is unavailable.")]
    OptionalUnavailable {
        route: &'static str,
        activation: &'static str,
    },
    #[error("`ix {0}` requires a built-in command provider in this Rust installation.")]
    BuiltinUnavailable(String),
    #[error("Could not encode the IX result.")]
    OutputEncoding(#[source] ix_cli_kit::json::JsonError),
    #[error("Could not write the IX result.")]
    OutputWrite(#[source] io::Error),
    #[error(transparent)]
    Configuration(#[from] ConfigError),
    #[error(transparent)]
    Cluster(#[from] ix_cluster::Error),
    #[error(transparent)]
    Deployment(#[from] ix_deploy::DeployError),
    #[error(transparent)]
    Discovery(#[from] ix_discovery::DiscoveryError),
    #[error(transparent)]
    Identity(#[from] crate::identity::Failure),
    #[error(transparent)]
    Tunnel(#[from] ix_tunnel::Error),
    #[error(transparent)]
    Element(#[from] ElementError),
    #[error(transparent)]
    Marketplace(#[from] CatalogError),
    #[error("{error}")]
    Secrets {
        error: SecretsError,
        store: Option<std::path::PathBuf>,
    },
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
    #[error(transparent)]
    Module(#[from] ModuleError),
    #[error(transparent)]
    Update(#[from] UpdateError),
    #[error(transparent)]
    Authoring(#[from] AuthoringError),
}

impl From<SecretsError> for HostError {
    fn from(error: SecretsError) -> Self {
        Self::Secrets { error, store: None }
    }
}

impl From<ix_deploy::ModulePlanError> for HostError {
    fn from(error: ix_deploy::ModulePlanError) -> Self {
        match error {
            ix_deploy::ModulePlanError::Lifecycle(error) => error.into(),
            ix_deploy::ModulePlanError::Deployment(error) => error.into(),
        }
    }
}

impl HostError {
    pub(crate) fn invalid_invocation(kind: ErrorKind) -> Self {
        // Parser text can repeat values, including credentials and malformed secret arguments.
        let message = match kind {
            ErrorKind::UnknownArgument => "Unrecognized option or extra argument.",
            ErrorKind::MissingRequiredArgument => "A required argument or option is missing.",
            ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
                "An argument or option has an invalid value."
            }
            ErrorKind::InvalidUtf8 => "An argument must be valid UTF-8.",
            ErrorKind::ArgumentConflict => "Two options cannot be combined.",
            _ => "The command arguments are invalid.",
        };
        Self::InvalidInvocation(message)
    }

    fn code(&self) -> ErrorCode {
        match self {
            Self::UnknownCommand | Self::RemovedClusterUp => ErrorCode::CommandNotFound,
            Self::InvalidInvocation(_) | Self::UnsupportedRegistry => ErrorCode::InvalidInvocation,
            Self::OptionalUnavailable { .. } | Self::BuiltinUnavailable(_) => {
                ErrorCode::ProviderUnavailable
            }
            Self::OutputEncoding(_) | Self::OutputWrite(_) => ErrorCode::OutputFailed,
            Self::Configuration(error) => ErrorCode::Configuration(error.code()),
            Self::Cluster(error) => ErrorCode::Cluster(error.code()),
            Self::Deployment(error) => ErrorCode::Deployment(error.code()),
            Self::Discovery(error) => ErrorCode::Discovery(error.code()),
            Self::Identity(error) => ErrorCode::Identity(error.code),
            Self::Tunnel(error) => ErrorCode::Tunnel(error.code()),
            Self::Element(error) => ErrorCode::Element(error.code()),
            Self::Marketplace(error) => ErrorCode::Marketplace(error.code()),
            Self::Secrets { error, .. } => ErrorCode::Secrets(error.code()),
            Self::Lifecycle(error) => ErrorCode::Lifecycle(error.code()),
            Self::Module(error) => ErrorCode::Module(error.kind()),
            Self::Update(error) => ErrorCode::Update(error.kind()),
            Self::Authoring(error) => ErrorCode::Authoring(error.code()),
        }
    }

    /// Whether the operator or the host stopped the operation.
    pub(crate) fn is_interrupted(&self) -> bool {
        matches!(
            self.code(),
            ErrorCode::Tunnel(ix_tunnel::ErrorCode::Interrupted)
                | ErrorCode::Secrets(SecretsErrorCode::Interrupted)
                | ErrorCode::Cluster(ix_cluster::ErrorCode::Interrupted)
                | ErrorCode::Deployment(ix_deploy::DeployErrorCode::Interrupted)
        )
    }

    #[implements("FR-047-AC-2", "FR-047-AC-14")]
    pub(crate) fn exit_code(&self) -> ExitCode {
        if let Self::Module(error) = self {
            return error.exit_code();
        }
        if let Self::Update(error) = self {
            return error.outcome().into();
        }
        match self.code() {
            ErrorCode::CommandNotFound => ExitCode::from(RESERVED_COMMAND_NOT_FOUND),
            ErrorCode::InvalidInvocation
            | ErrorCode::Deployment(ix_deploy::DeployErrorCode::Invalid) => Outcome::Invalid.into(),
            ErrorCode::ProviderUnavailable | ErrorCode::Tunnel(ix_tunnel::ErrorCode::Invalid) => {
                Outcome::Refused.into()
            }
            ErrorCode::OutputFailed | ErrorCode::Module(_) | ErrorCode::Update(_) => {
                Outcome::Internal.into()
            }
            ErrorCode::Configuration(reason) => configuration_outcome(reason).into(),
            ErrorCode::Cluster(ix_cluster::ErrorCode::Interrupted)
            | ErrorCode::Deployment(ix_deploy::DeployErrorCode::Interrupted)
            | ErrorCode::Tunnel(ix_tunnel::ErrorCode::Interrupted) => ExitCode::from(130),
            ErrorCode::Cluster(_)
            | ErrorCode::Deployment(_)
            | ErrorCode::Discovery(_)
            | ErrorCode::Tunnel(_) => ExitCode::from(1),
            ErrorCode::Identity(reason) => reason.exit(),
            ErrorCode::Element(reason) => elements::outcome(reason).into(),
            ErrorCode::Marketplace(reason) => marketplace::outcome(reason).into(),
            ErrorCode::Secrets(reason) => secrets_outcome(reason).into(),
            ErrorCode::Lifecycle(reason) => crate::lifecycle::outcome(reason).into(),
            ErrorCode::Authoring(reason) => crate::authoring::outcome(reason).into(),
        }
    }

    #[implements("FR-047-AC-5", "FR-048-AC-6")]
    pub(crate) fn write(&self, terminal: &mut TerminalSession<'_, impl Write>) -> io::Result<()> {
        self.with_record(|record| terminal.final_diagnostic(record))
    }

    pub(crate) fn with_record<T>(&self, write: impl FnOnce(Record<'_>) -> T) -> T {
        let fields = match self {
            Self::Configuration(error) => {
                return write(configuration_record(
                    error,
                    "configuration",
                    &error.to_string(),
                ));
            }
            Self::Element(error) => return write(elements::record(error, &error.to_string())),
            Self::Marketplace(error) => {
                return write(marketplace::record(error, &error.to_string()));
            }
            Self::Secrets { error, store } => {
                let subject = store.as_ref().map(|path| path.display().to_string());
                let path = error.path().map(|path| path.display().to_string());
                return write(
                    Record::error(error.code().as_str(), &error.to_string()).with_fields(
                        DiagnosticFields {
                            subject: subject.as_deref(),
                            path: path.as_deref(),
                            reason: error.filesystem(),
                            ..DiagnosticFields::default()
                        },
                    ),
                );
            }
            Self::Lifecycle(error) => {
                let message = error.committed().map_or_else(
                    || error.to_string(),
                    |phase| {
                        let receipts = phase
                            .receipts
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>();
                        format!(
                            "{error} Committed {:?} in generation {}. Receipts {}.",
                            phase.phase,
                            phase.generation,
                            receipts.join(", ")
                        )
                    },
                );
                let remedy = matches!(
                    error.code(),
                    LifecycleCode::PublicationUncertain | LifecycleCode::RetirementUnconfirmed
                )
                .then_some("Run ix modules repair for the affected scope.");
                return write(Record::error(error.code().as_str(), &message).with_fields(
                    DiagnosticFields {
                        subject: Some("modules"),
                        reason: error.cause().map(LifecycleCause::as_str),
                        remedy,
                        ..DiagnosticFields::default()
                    },
                ));
            }
            Self::Module(error) => return error.with_record(write),
            Self::Update(error) => return error.with_record(Severity::Error, write),
            Self::Authoring(error) => DiagnosticFields {
                subject: error.subject(),
                reason: error.reason(),
                ..DiagnosticFields::default()
            },
            Self::OptionalUnavailable { route, activation } => DiagnosticFields {
                subject: Some(route),
                remedy: Some(activation),
                ..DiagnosticFields::default()
            },
            Self::BuiltinUnavailable(route) => DiagnosticFields {
                subject: Some(route),
                ..DiagnosticFields::default()
            },
            Self::RemovedClusterUp => DiagnosticFields {
                subject: Some("local cluster up"),
                remedy: Some("ix local init"),
                ..DiagnosticFields::default()
            },
            Self::UnknownCommand => DiagnosticFields {
                remedy: Some("ix --help"),
                ..DiagnosticFields::default()
            },
            Self::InvalidInvocation(_) => DiagnosticFields {
                remedy: Some("Run the command with `--help` for usage."),
                ..DiagnosticFields::default()
            },
            _ => DiagnosticFields::default(),
        };
        write(Record::error(self.code().as_str(), &self.to_string()).with_fields(fields))
    }
}

const fn cluster_kind(reason: ix_cluster::ErrorCode) -> &'static str {
    use ix_cluster::ErrorCode as Cluster;

    match reason {
        Cluster::Invalid => "cluster_invalid",
        Cluster::Absent => "cluster_absent",
        Cluster::Provider => "cluster_provider_failed",
        Cluster::Target => "cluster_target_unverified",
        Cluster::ApiDenied => "cluster_api_denied",
        Cluster::ApiAuthUnsupported => "cluster_api_auth_unsupported",
        Cluster::Busy => "cluster_busy",
        Cluster::Interrupted => "cluster_interrupted",
        Cluster::Timeout => "cluster_timeout",
        Cluster::Mismatch => "cluster_name_mismatch",
        Cluster::Unavailable => "cluster_unavailable",
        Cluster::Failed => "cluster_failed",
    }
}

const fn secrets_outcome(reason: SecretsErrorCode) -> Outcome {
    match reason {
        SecretsErrorCode::IdInvalid
        | SecretsErrorCode::Undeclared
        | SecretsErrorCode::EnvironmentInvalid
        | SecretsErrorCode::EmptyValue
        | SecretsErrorCode::AgeSelectionInvalid => Outcome::Invalid,
        SecretsErrorCode::EnvironmentOverride
        | SecretsErrorCode::EnvironmentRetained
        | SecretsErrorCode::Interrupted
        | SecretsErrorCode::CatalogBindingDenied
        | SecretsErrorCode::SharedAgeReadOnly
        | SecretsErrorCode::KeyringLocked
        | SecretsErrorCode::KeyringUnavailable
        | SecretsErrorCode::IdentityMissing
        | SecretsErrorCode::IdentityUnreadable
        | SecretsErrorCode::IdentityInvalid
        | SecretsErrorCode::PermissionsDenied
        | SecretsErrorCode::CiphertextInvalid
        | SecretsErrorCode::AgeAlias
        | SecretsErrorCode::AgeLimit
        | SecretsErrorCode::AgeUnavailable
        | SecretsErrorCode::AgeBusy
        | SecretsErrorCode::AgeSourceMissing
        | SecretsErrorCode::AgeSourceChanged
        | SecretsErrorCode::AgeDestinationOccupied
        | SecretsErrorCode::AgeInterrupted => Outcome::Refused,
        _ => Outcome::Internal,
    }
}

const fn configuration_kind(reason: ConfigErrorCode) -> &'static str {
    match reason {
        ConfigErrorCode::RootUnavailable => "config_unavailable",
        ConfigErrorCode::UnknownNamespace => "config_namespace_unknown",
        ConfigErrorCode::InvalidDeclaration => "config_internal",
        ConfigErrorCode::InvalidYaml
        | ConfigErrorCode::InvalidField
        | ConfigErrorCode::UnsafePermissions
        | ConfigErrorCode::UnsafeFile
        | ConfigErrorCode::FileTooLarge => "config_invalid",
        ConfigErrorCode::Io => "config_io",
        ConfigErrorCode::DiscoveryFailed => "config_discovery_failed",
        ConfigErrorCode::LockTimeout => "config_locked",
        ConfigErrorCode::EditorFailed => "config_editor_failed",
        ConfigErrorCode::EditConflict => "config_conflict",
    }
}

const fn configuration_outcome(reason: ConfigErrorCode) -> Outcome {
    match reason {
        ConfigErrorCode::UnknownNamespace
        | ConfigErrorCode::InvalidYaml
        | ConfigErrorCode::InvalidField
        | ConfigErrorCode::UnsafePermissions
        | ConfigErrorCode::UnsafeFile
        | ConfigErrorCode::FileTooLarge => Outcome::Invalid,
        ConfigErrorCode::LockTimeout
        | ConfigErrorCode::EditorFailed
        | ConfigErrorCode::EditConflict
        | ConfigErrorCode::RootUnavailable => Outcome::Refused,
        ConfigErrorCode::InvalidDeclaration
        | ConfigErrorCode::Io
        | ConfigErrorCode::DiscoveryFailed => Outcome::Internal,
    }
}

#[implements("FR-077-AC-1", "FR-077-AC-2", "FR-077-AC-3")]
pub(crate) fn configuration_record<'a>(
    error: &ConfigError,
    subject: &'a str,
    message: &'a str,
) -> Record<'a> {
    let reason = error.code();
    let remedy = match reason {
        ConfigErrorCode::InvalidField | ConfigErrorCode::InvalidYaml => {
            Some("Run `ix config edit [plugin]` to repair a configuration file.")
        }
        ConfigErrorCode::UnsafePermissions => Some("Restrict file access to the owner."),
        _ => None,
    };
    Record::error(configuration_kind(reason), message).with_fields(DiagnosticFields {
        subject: Some(subject),
        reason: Some(reason.as_str()),
        remedy,
        ..DiagnosticFields::default()
    })
}

pub(crate) fn format_for_parse_error(args: &[OsString]) -> DiagnosticsFormat {
    let mut args = args.iter().skip(1);
    let mut format = DiagnosticsFormat::default();
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else { continue };
        let value = match arg {
            "--" => break,
            "--diagnostics-format" => args.next().and_then(|value| value.to_str()),
            _ => arg.strip_prefix("--diagnostics-format="),
        };
        if let Some(value) = value.and_then(|value| value.parse().ok()) {
            format = value;
        }
    }
    format
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use ix_trace_rs::trace;

    #[test]
    #[trace("FR-062-AC-11", "FR-117-AC-2")]
    fn lifecycle_records_carry_the_typed_cause() {
        for (code, cause) in [
            (
                LifecycleCode::ActivationRejected,
                LifecycleCause::RouteConflict,
            ),
            (
                LifecycleCode::ActivationRejected,
                LifecycleCause::DependencyInactive,
            ),
            (
                LifecycleCode::AdmissionRejected,
                LifecycleCause::LockMismatch,
            ),
        ] {
            let refusal = HostError::from(LifecycleError::new(code, "Refused.").with_cause(cause));
            let record = refusal.with_record(|record| record.render_json()).unwrap();
            let record: serde_json::Value = serde_json::from_str(&record).unwrap();
            assert_eq!(record.get("kind").unwrap(), code.as_str());
            assert_eq!(record.get("reason").unwrap(), cause.as_str());
        }
    }
}

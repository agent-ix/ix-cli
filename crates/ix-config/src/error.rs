// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable configuration failures with value-free display (FR-075, FR-076).

use std::io;
use std::path::PathBuf;

/// Programmatic reason for a settings or transaction failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    /// Neither an explicit root nor a default root can be resolved.
    RootUnavailable,
    /// The requested namespace has no registered owner.
    UnknownNamespace,
    /// A registered schema or flag declaration is internally inconsistent.
    InvalidDeclaration,
    /// File bytes are not a supported YAML mapping.
    InvalidYaml,
    /// A value does not match its field declaration.
    InvalidField,
    /// A file is readable by a group or another user.
    UnsafePermissions,
    /// The path is not a regular file.
    UnsafeFile,
    /// The file exceeds the supported size.
    FileTooLarge,
    /// A filesystem operation failed.
    Io,
    /// The configured namespace directory could not be listed.
    DiscoveryFailed,
    /// Another writer held the lock until the deadline.
    LockTimeout,
    /// The editor could not run successfully.
    EditorFailed,
    /// The user layer changed while the editor was open.
    EditConflict,
}

impl ErrorCode {
    /// Kind of the command diagnostic that reports this reason.
    #[must_use]
    pub const fn diagnostic_kind(self) -> &'static str {
        match self {
            Self::RootUnavailable => "config_unavailable",
            Self::UnknownNamespace => "config_namespace_unknown",
            Self::InvalidDeclaration => "config_internal",
            Self::InvalidYaml
            | Self::InvalidField
            | Self::UnsafePermissions
            | Self::UnsafeFile
            | Self::FileTooLarge => "config_invalid",
            Self::Io => "config_io",
            Self::DiscoveryFailed => "config_discovery_failed",
            Self::LockTimeout => "config_locked",
            Self::EditorFailed => "config_editor_failed",
            Self::EditConflict => "config_conflict",
        }
    }

    /// Stable diagnostic spelling of this reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RootUnavailable => "root_unavailable",
            Self::UnknownNamespace => "unknown_namespace",
            Self::InvalidDeclaration => "invalid_declaration",
            Self::InvalidYaml => "invalid_yaml",
            Self::InvalidField => "invalid_field",
            Self::UnsafePermissions => "unsafe_permissions",
            Self::UnsafeFile => "unsafe_file",
            Self::FileTooLarge => "file_too_large",
            Self::Io => "io",
            Self::DiscoveryFailed => "discovery_failed",
            Self::LockTimeout => "lock_timeout",
            Self::EditorFailed => "editor_failed",
            Self::EditConflict => "edit_conflict",
        }
    }

    /// All supported reason codes.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::RootUnavailable,
            Self::UnknownNamespace,
            Self::InvalidDeclaration,
            Self::InvalidYaml,
            Self::InvalidField,
            Self::UnsafePermissions,
            Self::UnsafeFile,
            Self::FileTooLarge,
            Self::Io,
            Self::DiscoveryFailed,
            Self::LockTimeout,
            Self::EditorFailed,
            Self::EditConflict,
        ]
    }

    /// Parse a stable diagnostic reason.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|reason| reason.as_str() == code)
    }
}

/// Configuration error whose rendered message carries no raw setting values.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// No default configuration or cache root is available.
    #[error("Could not resolve the IX {0} root.")]
    RootUnavailable(&'static str),
    /// No registered schema owns this namespace.
    #[error("Unknown configuration namespace. Registered namespaces: {0}.")]
    UnknownNamespace(String),
    /// A schema default or binding fails its own contract.
    #[error("Invalid configuration declaration for {0}.")]
    InvalidDeclaration(&'static str),
    /// A file could not be deserialized as a configuration map.
    #[error("Configuration file is not a valid YAML mapping: {}.", .0.display())]
    InvalidYaml(PathBuf),
    /// The setting key or value fails validation.
    #[error("Invalid configuration field {field}: {expected}.")]
    InvalidField {
        /// Sanitized field path, without its value.
        field: String,
        /// Expected field type or validation rule.
        expected: &'static str,
    },
    /// A settings file was accessible to non-owners.
    #[error("Configuration file must be owner-only: {}.", .0.display())]
    UnsafePermissions(PathBuf),
    /// The directory is owned by another user or lets group or other users write settings.
    #[error("Configuration directory must be owned by you and only writable by you: {}. For a directory you own, use `chmod 755` or `chmod 700` on that directory.", .0.display())]
    UnsafeDirectoryPermissions(PathBuf),
    /// A symlink or special file occupied the requested path.
    #[error("Configuration path is not a regular file: {}.", .0.display())]
    UnsafeFile(PathBuf),
    /// A file exceeded the reader limit.
    #[error("Configuration file exceeds the allowed size: {}.", .0.display())]
    FileTooLarge(PathBuf),
    /// The named operation failed at the filesystem boundary.
    #[error("Could not {operation} configuration at {}.", path.display())]
    Io {
        /// Operation that failed.
        operation: &'static str,
        /// Configuration path.
        path: PathBuf,
        /// Underlying filesystem failure, omitted from formatted diagnostics.
        #[source]
        source: io::Error,
    },
    /// Namespace discovery failed in one selected configuration layer.
    #[error("Could not list configuration namespaces at {}.", path.display())]
    DiscoveryFailed {
        /// Namespace directory that could not be listed.
        path: PathBuf,
        /// Underlying filesystem failure, omitted from formatted diagnostics.
        #[source]
        source: io::Error,
    },
    /// Another writer owns the namespace lock.
    #[error("Timed out waiting for configuration lock {}.", .0.display())]
    LockTimeout(PathBuf),
    /// The editor could not be launched or returned unsuccessfully.
    #[error("Configuration editor failed.")]
    EditorFailed,
    /// A transaction committed a different version during the edit.
    #[error("Configuration changed while the editor was open: {}. Run `ix config edit` again.", .0.display())]
    EditConflict(PathBuf),
}

impl ConfigError {
    /// Return the stable reason independently of the diagnostic text.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::RootUnavailable(_) => ErrorCode::RootUnavailable,
            Self::UnknownNamespace(_) => ErrorCode::UnknownNamespace,
            Self::InvalidDeclaration(_) => ErrorCode::InvalidDeclaration,
            Self::InvalidYaml(_) => ErrorCode::InvalidYaml,
            Self::InvalidField { .. } => ErrorCode::InvalidField,
            Self::UnsafePermissions(_) | Self::UnsafeDirectoryPermissions(_) => {
                ErrorCode::UnsafePermissions
            }
            Self::UnsafeFile(_) => ErrorCode::UnsafeFile,
            Self::FileTooLarge(_) => ErrorCode::FileTooLarge,
            Self::Io { .. } => ErrorCode::Io,
            Self::DiscoveryFailed { .. } => ErrorCode::DiscoveryFailed,
            Self::LockTimeout(_) => ErrorCode::LockTimeout,
            Self::EditorFailed => ErrorCode::EditorFailed,
            Self::EditConflict(_) => ErrorCode::EditConflict,
        }
    }

    pub(crate) fn io(operation: &'static str, path: &std::path::Path, source: io::Error) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }

    pub(crate) fn field(path: &[&str], expected: &'static str) -> Self {
        let field = path
            .iter()
            .map(|&segment| {
                if segment.len() <= 64
                    && !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                {
                    segment
                } else {
                    "<field>"
                }
            })
            .collect::<Vec<_>>()
            .join(".");
        Self::InvalidField { field, expected }
    }
}

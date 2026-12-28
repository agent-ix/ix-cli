// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native config handlers using the shared namespace store (FR-077).

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_config::{
    CLUSTERS, CORE, CoercedSetting, ConfigError, ConfigRoots, ConfigSnapshot, ConfigStore,
    FileState, LOCAL, Namespace, Origin, UPDATE,
};
use ix_trace_rs::implements;
use ix_ui::{Completion, DiagnosticFields, FrameStatus, ListingRow, Record};

use crate::diagnostics::{HostError, configuration_record};
use crate::dispatch::{InvocationOutput, write_output};

const NAMESPACES: [Namespace; 4] = [CORE, LOCAL, UPDATE, CLUSTERS];

/// Resolve shared IX roots only for routes that consume them.
pub(crate) fn invocation_roots(args: &ArgMatches) -> Result<ConfigRoots, HostError> {
    resolve_roots(
        args.get_one::<OsString>("config-root")
            .map(OsString::as_os_str),
        args.get_flag("no-project-config"),
    )
}

/// Resolve shared IX roots from the options that select them.
pub(crate) fn resolve_roots(
    config_root: Option<&OsStr>,
    no_project: bool,
) -> Result<ConfigRoots, HostError> {
    let cwd = std::env::current_dir().map_err(|source| ConfigError::Io {
        operation: "resolve the working directory for",
        path: PathBuf::from("."),
        source,
    })?;
    ConfigRoots::resolve(&cwd, config_root, no_project, &process_env).map_err(HostError::from)
}

pub(crate) fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Get {
        namespace: &'a str,
        key: &'a str,
    },
    Set {
        namespace: &'a str,
        key: &'a str,
        value: &'a str,
    },
    Edit {
        namespace: &'a str,
    },
    Doctor,
}

impl<'a> Action<'a> {
    fn parse(route: &str, args: &'a ArgMatches) -> Result<Self, HostError> {
        let get = |key| args.get_one::<String>(key).map(String::as_str);
        let required = |key| {
            get(key).ok_or(HostError::InvalidInvocation(
                "Missing configuration argument.",
            ))
        };
        Ok(match route {
            "get" => {
                let first = required("plugin-or-key")?;
                let (namespace, key) = get("key").map_or(("core", first), |key| (first, key));
                Self::Get { namespace, key }
            }
            "set" => {
                let first = required("plugin-or-key")?;
                let second = required("key-or-value")?;
                let (namespace, key, value) = args
                    .get_many::<String>("value")
                    .and_then(|mut values| values.next())
                    .map_or(("core", first, second), |value| {
                        (first, second, value.as_str())
                    });
                Self::Set {
                    namespace,
                    key,
                    value,
                }
            }
            "edit" => Self::Edit {
                namespace: get("plugin").unwrap_or("core"),
            },
            "doctor" => Self::Doctor,
            _ => return Err(HostError::UnknownCommand),
        })
    }
}

#[implements("FR-077-AC-1", "FR-077-AC-2", "FR-077-AC-3")]
pub(crate) fn run(
    route: &str,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let action = Action::parse(route, args)?;
    let store = ConfigStore::new(invocation_roots(args)?, &NAMESPACES)?
        .with_telemetry_confirmation_check(crate::telemetry::file_opt_in);
    let (title, rows, completion) = match action {
        Action::Get { namespace, key } => {
            let snapshot = store.snapshot(namespace, &process_env, &[])?;
            warn_ignored(&snapshot, output);
            let name = format!("{namespace}.{key}");
            let (rows, summary) = match snapshot.get(key) {
                Some(value) if value.is_array() || value.is_object() => {
                    return print_collection(
                        output,
                        &name,
                        &origin_text(&snapshot, key),
                        &value.to_string(),
                    );
                }
                Some(value) => {
                    let value = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                    (
                        vec![
                            (name, value),
                            ("Origin".into(), origin_text(&snapshot, key)),
                        ],
                        "ok".into(),
                    )
                }
                None => (
                    Vec::new(),
                    format!(
                        "{name} is unset (file: {})",
                        store.roots().user_file(snapshot.namespace()).display()
                    ),
                ),
            };
            ("ix config get", rows, summary)
        }
        Action::Set {
            namespace,
            key,
            value,
        } => {
            let file = store.set(namespace, key, value)?;
            let name = format!("{namespace}.{key}");
            let summary = format!("Set {name} in {}.", file.display());
            ("ix config set", vec![(name, value.into())], summary)
        }
        Action::Edit { namespace } => {
            store.edit(namespace, launch_editor)?;
            ("ix config edit", Vec::new(), "Validated.".into())
        }
        Action::Doctor => return doctor(&store, output),
    };
    print_listing(output, title, FrameStatus::Passed, &rows, Some(&completion))
}

fn launch_editor(path: &Path) -> Result<(), ConfigError> {
    let value = process_env("VISUAL")
        .or_else(|| process_env("EDITOR"))
        .unwrap_or_else(|| "vi".into());
    let mut parts = match value.to_str() {
        Some(command) => shlex::split(command)
            .ok_or(ConfigError::EditorFailed)?
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
            .into_iter(),
        None => vec![value].into_iter(),
    };
    let editor = parts.next().ok_or(ConfigError::EditorFailed)?;
    let status = Command::new(editor)
        .args(parts)
        .arg(path)
        .status()
        .map_err(|_| ConfigError::EditorFailed)?;
    if !status.success() {
        return Err(ConfigError::EditorFailed);
    }
    Ok(())
}

fn doctor(
    store: &ConfigStore<'_>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let mut rows = Vec::new();
    let mut failures = 0;
    for schema in store.namespaces() {
        let name = schema.id().as_str();
        let snapshot = store.diagnostic_snapshot(name, &process_env, &[])?;
        let mut file_has_issue = false;
        for layer in snapshot.files() {
            let label = format!("{name} ({})", layer.origin.label());
            let state = match &layer.state {
                FileState::Absent => "absent",
                FileState::Valid => "valid",
                FileState::Invalid(error) => {
                    file_has_issue = true;
                    failures += 1;
                    print_incident(output, &label, error)?;
                    "invalid"
                }
            };
            rows.push((label, format!("{state} ({})", layer.path.display())));
        }
        if let Some(incident) = snapshot.incident()
            && (!file_has_issue
                || incident
                    .origins
                    .iter()
                    .any(|origin| matches!(origin, Origin::Environment(_) | Origin::Flag)))
        {
            let origins = incident
                .origins
                .iter()
                .copied()
                .map(Origin::label)
                .collect::<Vec<_>>();
            let label = format!("{name} resolved ({})", origins.join(", "));
            failures += 1;
            print_incident(output, &label, &incident.error)?;
        }
        for key in schema.field_paths() {
            if snapshot.get(&key).is_some() {
                rows.push((
                    format!("{name}.{key}"),
                    format!("origin: {}", origin_text(&snapshot, &key)),
                ));
            }
        }
    }
    for (origin, discovered) in store.unregistered_files() {
        let paths = match discovered {
            Ok(paths) => paths,
            Err(error) => {
                let label = format!("Namespace discovery ({})", origin.label());
                failures += 1;
                print_incident(output, &label, &error)?;
                rows.push((label, "unavailable".into()));
                continue;
            }
        };
        for path in paths {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            rows.push((
                format!("{name} ({})", origin.label()),
                format!("unregistered file ({})", path.display()),
            ));
        }
    }
    if failures == 0 {
        return print_listing(
            output,
            "ix config doctor",
            FrameStatus::Passed,
            &rows,
            Some("all registered plugins valid"),
        );
    }
    rows.push(("Configuration incidents".into(), failures.to_string()));
    print_listing(output, "ix config doctor", FrameStatus::Failed, &rows, None)?;
    Ok(Outcome::Partial.into())
}

/// Name each cluster settings file that contributes no values to the command that starts now.
///
/// Settings that cannot be read at all are reported by the command that needs them.
#[implements("FR-075-AC-7", "FR-075-AC-8")]
pub(crate) fn report_ignored(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) {
    let namespaces = [LOCAL, CLUSTERS];
    let Ok(store) =
        invocation_roots(args).and_then(|roots| Ok(ConfigStore::new(roots, &namespaces)?))
    else {
        return;
    };
    for schema in store.namespaces() {
        if let Ok(snapshot) = store.snapshot(schema.id().as_str(), &process_env, &[]) {
            warn_ignored(&snapshot, output);
        }
    }
}

fn warn_ignored(
    snapshot: &ConfigSnapshot,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) {
    for layer in snapshot.files() {
        let FileState::Invalid(error) = &layer.state else {
            continue;
        };
        let message = format!("This settings file is ignored. {error}");
        let path = layer.path.display().to_string();
        // A closed stderr does not stop the command.
        let _ =
            output
                .terminal
                .diagnostic(Record::warning("settings_ignored", &message).with_fields(
                    DiagnosticFields {
                        subject: Some(snapshot.namespace().as_str()),
                        path: Some(&path),
                        reason: Some(error.code().as_str()),
                        remedy: Some("Run `ix config doctor` to see every settings file."),
                        ..DiagnosticFields::default()
                    },
                ));
    }
}

/// Name each stored `true` that the npm `ix` may have written for another value.
///
/// Settings that cannot be read are reported by the command that needs them.
#[implements("FR-204-AC-4", "FR-204-AC-8")]
pub(crate) fn report_unconfirmed(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) {
    let Ok(roots) = invocation_roots(args) else {
        return;
    };
    let Ok(store) = ConfigStore::new(roots, &NAMESPACES) else {
        return;
    };
    let store = store.with_telemetry_confirmation_check(crate::telemetry::file_opt_in);
    for setting in store.doubtful_settings() {
        let effect = match setting {
            CoercedSetting::Telemetry => "It does not turn telemetry on until you confirm it.",
            CoercedSetting::UpdateCheck | CoercedSetting::ExternalDomain => {
                "The stored value stays in effect."
            }
        };
        let (namespace, key) = (setting.namespace(), setting.key());
        let subject = format!("{namespace}.{key}");
        let message = format!(
            "{subject} is stored as true, which the npm ix also stores when false is entered. {effect}"
        );
        let remedy = format!(
            "Run `{}` or `{}`.",
            setting.command(true),
            setting.command(false)
        );
        let path = store
            .namespace(namespace)
            .ok()
            .map(|schema| store.roots().user_file(schema.id()).display().to_string());
        // The command has its result, so a closed stderr changes nothing.
        let _ = output.terminal.diagnostic(
            Record::warning("setting_unconfirmed", &message).with_fields(DiagnosticFields {
                subject: Some(&subject),
                path: path.as_deref(),
                remedy: Some(&remedy),
                ..DiagnosticFields::default()
            }),
        );
    }
}

fn print_incident(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    subject: &str,
    error: &ConfigError,
) -> Result<(), HostError> {
    output
        .terminal
        .diagnostic(configuration_record(error, subject, &error.to_string()))
        .map_err(HostError::OutputWrite)
}

fn origin_text(snapshot: &ConfigSnapshot, key: &str) -> String {
    snapshot
        .origins(key)
        .into_iter()
        .map(Origin::label)
        .collect::<Vec<_>>()
        .join(", ")
}

#[implements("FR-077-AC-1")]
fn print_collection(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    name: &str,
    origin: &str,
    json: &str,
) -> Result<ExitCode, HostError> {
    let mut report = output.renderer.listing(
        "ix config get",
        FrameStatus::Passed,
        &[],
        &[
            ListingRow::Item(name, None),
            ListingRow::Item("Origin", Some(origin)),
        ],
        None,
    );
    // JSON escapes preserve the value and keep terminal controls out of the payload.
    for character in json.chars() {
        if character.is_ascii() {
            report.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                let _ = write!(report, "\\u{unit:04x}");
            }
        }
    }
    report.push('\n');
    write_output(output.stdout, report.as_bytes())
}

pub(crate) fn print_listing(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    title: &str,
    status: FrameStatus,
    rows: &[(String, String)],
    completion: Option<&str>,
) -> Result<ExitCode, HostError> {
    let view = rows
        .iter()
        .map(|(label, value)| ListingRow::Item(label, Some(value)))
        .collect::<Vec<_>>();
    let result = output.renderer.listing(
        title,
        status,
        &[],
        &view,
        completion.map(Completion::Success),
    );
    write_output(output.stdout, result.as_bytes())
}

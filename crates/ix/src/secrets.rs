// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native credential commands and invocation composition.

pub(crate) mod catalog;
pub(crate) mod module;

#[cfg(all(test, target_os = "linux"))]
#[path = "secrets/cluster_tests.rs"]
mod cluster_tests;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_config::{CORE, ConfigRoots, ConfigStore, Namespace};
use ix_lifecycle::EventSink;
use ix_marketplace::CatalogCredentialRef;
use ix_secrets::{
    AgeStores, BackendMode, BackendSelection, CredentialSource, Declaration, DeleteStatus, Keyring,
    LegacyId, ModuleAddress, SecretEvent, SecretReport, SecretValue, SecretsError,
    SecretsErrorCode, Session, SystemKeyring, admitted_root,
};
use ix_trace_rs::implements;
use ix_ui::{FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind};

use crate::config::{invocation_roots, process_env};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

const CORE_SETTINGS: [Namespace; 1] = [CORE];

/// A declaration shared by host routes and domain providers that use its credential.
#[derive(Clone, Copy)]
pub(crate) struct BuiltinSecret {
    id: &'static str,
    description: &'static str,
    environment: Option<&'static str>,
}

impl BuiltinSecret {
    const fn new(
        id: &'static str,
        description: &'static str,
        environment: Option<&'static str>,
    ) -> Self {
        Self {
            id,
            description,
            environment,
        }
    }

    /// Returns the admitted provider declaration for this built-in credential.
    pub(crate) fn declaration(self) -> Result<Declaration, SecretsError> {
        Declaration::legacy(LegacyId::try_new(self.id)?, self.environment)
    }
}

/// The registry credential used by local cluster operations.
pub(crate) const GHCR: BuiltinSecret = BuiltinSecret::new(
    "local.ghcr-token",
    "GitHub Container Registry token",
    Some("IX_GHCR_TOKEN"),
);

/// The tunnel token that the cloudflared connector uses.
pub(crate) const CLOUDFLARE_TUNNEL: BuiltinSecret = BuiltinSecret::new(
    "local.cloudflare-tunnel-token",
    "Cloudflare Tunnel token",
    Some("IX_CF_TUNNEL_TOKEN"),
);

const DECLARED: [BuiltinSecret; 5] = [
    BuiltinSecret::new(
        "core.auth-access-token",
        "IX auth-service access token",
        Some("IX_AUTH_ACCESS_TOKEN"),
    ),
    BuiltinSecret::new(
        "core.auth-refresh-token",
        "IX auth-service refresh token",
        None,
    ),
    BuiltinSecret::new(
        "core.github-token",
        "GitHub OAuth access token",
        Some("IX_GITHUB_TOKEN"),
    ),
    CLOUDFLARE_TUNNEL,
    GHCR,
];

pub(crate) type InvocationSecrets<K = SystemKeyring> = Session<K, fn(&str) -> Option<OsString>>;

/// Creates a lazy credential session for the selected invocation's user root.
pub(crate) fn invocation_session(args: &ArgMatches) -> Result<InvocationSecrets, HostError> {
    let roots = invocation_roots(args)?;
    session_for(&roots, admitted_root(roots.user()), SystemKeyring)
}

/// Check the registry credential write boundary before preparing local init.
#[implements("FR-053-AC-5", "FR-080-AC-12")]
pub(crate) fn preflight_cluster_init(args: &ArgMatches) -> Result<(), HostError> {
    let roots = invocation_roots(args)?;
    let root = admitted_root(roots.user());
    let session = session_for(&roots, root.clone(), SystemKeyring)?;
    preflight_ghcr(
        &session,
        &GHCR.declaration()?,
        args.get_flag("reconfigure-credentials"),
        || Ok(legacy_ghcr_value()?.is_some()),
    )
    .map_err(|error| in_store(error, &root))
}

fn preflight_ghcr<K: Keyring, E: Fn(&str) -> Option<OsString>>(
    session: &Session<K, E>,
    declaration: &Declaration,
    reconfigure: bool,
    legacy_override: impl FnOnce() -> Result<bool, SecretsError>,
) -> Result<(), SecretsError> {
    if !reconfigure
        && (session.environment_overrides(declaration)?
            || legacy_override()?
            || session.which(declaration)? != CredentialSource::Unset)
    {
        return Ok(());
    }
    session.preflight_write(declaration)
}

/// Registry variables that rank below `IX_GHCR_TOKEN`, in order.
const COMPATIBLE_GHCR: [&str; 4] = ["GITHUB_TOKEN", "GH_TOKEN", "GHCR_TOKEN", "CR_PAT"];

/// The variable that outranks a stored registry credential, if one is set.
#[implements("FR-067-AC-5")]
pub(crate) fn overriding_ghcr_variable(
    environment: &dyn Fn(&str) -> Option<OsString>,
) -> Option<&'static str> {
    GHCR.environment
        .into_iter()
        .chain(COMPATIBLE_GHCR)
        .find(|name| {
            environment(name).is_some_and(|value| !value.to_string_lossy().trim().is_empty())
        })
}

/// Store a registry credential that the operator entered during init.
#[implements("FR-054-AC-6", "FR-067-AC-5")]
pub(crate) fn replace_ghcr<K: Keyring, E: Fn(&str) -> Option<OsString>>(
    session: &Session<K, E>,
    roots: &ConfigRoots,
    value: &SecretValue,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), HostError> {
    session
        .replace(&GHCR.declaration()?, value, cancelled)
        .map_err(|error| in_store(error, &admitted_root(roots.user())))
}

/// The first nonblank compatible registry variable.
pub(crate) fn legacy_ghcr_value() -> Result<Option<SecretValue>, SecretsError> {
    compatible_ghcr_value(process_env)
}

#[implements("FR-162-AC-7")]
pub(crate) fn compatible_ghcr_value(
    environment: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<SecretValue>, SecretsError> {
    for name in COMPATIBLE_GHCR {
        if let Some(value) = environment(name) {
            let value = value.to_str().ok_or(SecretsErrorCode::EnvironmentInvalid)?;
            if !value.trim().is_empty() {
                return Ok(Some(SecretValue::new(value)));
            }
        }
    }
    Ok(None)
}

fn session_for<K: Keyring>(
    roots: &ConfigRoots,
    storage_root: PathBuf,
    keyring: K,
) -> Result<InvocationSecrets<K>, HostError> {
    session_with_age(roots, keyring, age_stores(storage_root))
}

fn session_with_age<K: Keyring>(
    roots: &ConfigRoots,
    keyring: K,
    age: AgeStores,
) -> Result<InvocationSecrets<K>, HostError> {
    let config = ConfigStore::new(roots.clone(), &CORE_SETTINGS)?;
    let snapshot = config.snapshot("core", &process_env, &[])?;
    let backend = snapshot
        .get("secretsBackend")
        .and_then(|value| value.as_str())
        .ok_or(SecretsErrorCode::EnvironmentInvalid)
        .map_err(SecretsError::from)?;
    Ok(Session::new(
        BackendMode::try_from(backend)?,
        keyring,
        age,
        process_env as fn(&str) -> Option<OsString>,
    ))
}

pub(crate) fn age_stores(root: PathBuf) -> AgeStores {
    AgeStores::new(root, process_env("IX_AGE_STORE")).with_program_path(process_env("PATH"))
}

enum Reference {
    Legacy(BuiltinSecret),
    Catalog(CatalogCredentialRef),
    Module(LegacyId),
}

impl Reference {
    fn parse(raw: &str) -> Result<Self, SecretsError> {
        if raw.contains('/') {
            return Ok(Self::Catalog(
                CatalogCredentialRef::try_new(raw).map_err(|_| SecretsErrorCode::IdInvalid)?,
            ));
        }
        let legacy = LegacyId::try_new(raw)?;
        if ModuleAddress::is_module_id(&legacy) {
            return Ok(Self::Module(legacy));
        }
        DECLARED
            .iter()
            .find(|entry| entry.id == legacy.as_str())
            .copied()
            .map(Self::Legacy)
            .ok_or_else(|| SecretsErrorCode::Undeclared.into())
    }

    /// Returns the declaration and the user root that holds its age state.
    ///
    /// `removing` admits a module ID that no active module declares.
    #[implements("FR-182-AC-4")]
    fn bind(
        self,
        roots: &ConfigRoots,
        args: &ArgMatches,
        removing: bool,
    ) -> Result<(Declaration, PathBuf), HostError> {
        if !matches!(self, Self::Module(_)) && args.get_flag("project") {
            return Err(HostError::InvalidInvocation(
                "--project applies only to a module secret.",
            ));
        }
        match self {
            Self::Legacy(secret) => Ok((secret.declaration()?, admitted_root(roots.user()))),
            Self::Catalog(reference) => Ok(catalog::management_declaration(roots, &reference)?),
            Self::Module(id) => module::management_declaration(roots, args, &id, removing),
        }
    }
}

#[implements("FR-082-AC-1", "FR-082-AC-2", "FR-082-AC-3")]
pub(crate) fn run(
    action: &str,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    run_observed(action, args, output, &mut |_| {})
}

pub(crate) fn run_observed(
    action: &str,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    if action == "list" {
        return list(&invocation_session(args)?, output, sink);
    }
    let raw = args
        .get_one::<String>("id")
        .ok_or(HostError::InvalidInvocation("A credential ID is required."))?;
    let reference = Reference::parse(raw)?;
    let roots = invocation_roots(args)?;
    let (declaration, root) = reference.bind(&roots, args, action == "rm")?;
    let session = session_for(&roots, root.clone(), SystemKeyring)?;
    match action {
        "which" => which(&session, &declaration, output.stdout, sink),
        "set" => set(&session, &declaration, &root, output, sink),
        "rm" => remove(
            &session,
            &declaration,
            &root,
            args.get_flag("strict"),
            output,
            sink,
        ),
        _ => Err(HostError::UnknownCommand),
    }
}

fn list(
    session: &InvocationSecrets,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    let mut report = SecretReport::default();
    let observed = observe_list(session, &mut report);
    report.error = observed.as_ref().err().map(SecretsError::code);
    sink.emit(SecretEvent::Finished(report));
    let (selected, details) = observed?;
    let rows: Vec<_> = DECLARED
        .iter()
        .zip(&details)
        .map(|(secret, detail)| ListingRow::Item(secret.id, Some(detail.as_str())))
        .collect();
    let fallback = fallback_notice(selected);
    let notes: Vec<_> = fallback.as_deref().into_iter().collect();
    let listing =
        output
            .renderer
            .listing("ix secrets list", FrameStatus::Passed, &notes, &rows, None);
    write_output(output.stdout, listing.as_bytes())
}

fn observe_list(
    session: &InvocationSecrets,
    report: &mut SecretReport,
) -> Result<(BackendSelection, Vec<String>), SecretsError> {
    let selected = session.selected_backend()?;
    report.backend = Some(selected.into());
    let mut details = Vec::with_capacity(DECLARED.len());
    for secret in DECLARED {
        let declaration = secret.declaration()?;
        let source = session.which(&declaration)?;
        report.sources.push((declaration.address().clone(), source));
        details.push(format!(
            "{} (backend={}) — {}",
            source.as_str(),
            selected.backend().as_str(),
            secret.description,
        ));
    }
    Ok((selected, details))
}

fn which(
    session: &InvocationSecrets,
    declaration: &Declaration,
    stdout: &mut impl Write,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    let source = session.which_observed(declaration, sink)?;
    let mut report = format!("{}\n", source.as_str());
    if source != CredentialSource::Environment
        && let Some(fallback) = fallback_notice(session.selected_backend()?)
    {
        report.push_str(&fallback);
        report.push('\n');
    }
    write_output(stdout, report.as_bytes())
}

fn fallback_notice(selected: BackendSelection) -> Option<String> {
    selected.fallback().map(|reason| {
        format!(
            "Backend fallback to {} ({reason}).",
            selected.backend().as_str()
        )
    })
}

fn set(
    session: &InvocationSecrets,
    declaration: &Declaration,
    root: &Path,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    let result = read_set_input(session, declaration, output);
    if let Err(error) = &result {
        sink.emit(SecretEvent::Finished(SecretReport {
            error: Some(error.code()),
            ..SecretReport::default()
        }));
    }
    let value = result.map_err(|error| in_store(error, root))?;
    session
        .set_observed(declaration, &value, &|| false, sink)
        .map_err(|error| in_store(error, root))?;
    write_output(output.stdout, b"Stored credential.\n")
}

fn read_set_input(
    session: &InvocationSecrets,
    declaration: &Declaration,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<SecretValue, SecretsError> {
    session.preflight_set(declaration)?;
    let answer = output
        .terminal
        .prompt(Prompt {
            message: "Enter credential value",
            hint: None,
            kind: PromptKind::Text { masked: true },
        })
        .map_err(|error| prompt_error(error.kind()))?;
    let PromptAnswer::Masked(value) = answer else {
        return Err(SecretsErrorCode::Interrupted.into());
    };
    let value = value
        .into_string()
        .map_err(|error| prompt_error(error.kind()))?;
    Ok(SecretValue::new(value))
}

fn remove(
    session: &InvocationSecrets,
    declaration: &Declaration,
    root: &Path,
    strict: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    let retained = session
        .environment_overrides(declaration)
        .inspect_err(|error| {
            sink.emit(SecretEvent::Finished(SecretReport {
                error: Some(error.code()),
                ..SecretReport::default()
            }));
        })?;
    let mut observe = |mut event| {
        if let SecretEvent::Finished(report) = &mut event
            && report.error.is_none()
            && retained
            && strict
        {
            report.error = Some(SecretsErrorCode::EnvironmentRetained);
        }
        sink.emit(event);
    };
    let deleted = session
        .delete_observed(declaration, &|| false, &mut observe)
        .map_err(|error| in_store(error, root))?;
    if retained {
        let error = SecretsError::from(SecretsErrorCode::EnvironmentRetained);
        if strict {
            return Err(error.into());
        }
        output
            .terminal
            .diagnostic(Record::warning(error.code().as_str(), &error.to_string()))
            .map_err(HostError::OutputWrite)?;
    }
    let message = match deleted {
        DeleteStatus::Deleted => "Removed stored credential.\n",
        DeleteStatus::AlreadyAbsent => "Stored credential already absent.\n",
    };
    write_output(output.stdout, message.as_bytes())
}

pub(crate) fn prompt_error(kind: io::ErrorKind) -> SecretsError {
    match kind {
        io::ErrorKind::Interrupted | io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => {
            SecretsErrorCode::Interrupted
        }
        _ => SecretsErrorCode::PromptFailed,
    }
    .into()
}

fn in_store(error: SecretsError, root: &Path) -> HostError {
    let store = matches!(
        error.code(),
        SecretsErrorCode::SharedAgeReadOnly | SecretsErrorCode::TypeScriptIxPresent
    )
    .then(|| root.to_owned());
    HostError::Secrets {
        error,
        store,
        remedy: None,
    }
}

#[implements("FR-082-AC-4")]
pub(crate) fn import(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    import_observed(args, output, &mut |_| {})
}

pub(crate) fn import_observed(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    sink: &mut dyn EventSink<SecretEvent>,
) -> Result<ExitCode, HostError> {
    let roots = invocation_roots(args)?;
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        age_stores(admitted_root(roots.user())),
        process_env,
    );
    session.import_age_observed(&|| false, sink)?;
    write_output(
        output.stdout,
        b"Imported credentials into isolated age storage.\n",
    )
}

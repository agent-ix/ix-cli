// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command roots that only assigned first-party modules may supply (FR-170), and the variables
//! that first-party tool modules receive (FR-201).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use ix_marketplace::execution::{
    ModuleCommand, ModuleRegistry, ModuleRoute, PinnedProgram, child_environment,
};
use ix_marketplace::{ModuleOrigin, OFFICIAL_PUBLISHER, WithdrawalStatus};
use ix_module::manifest::ModuleId;
use ix_trace_rs::implements;

const AUTH: &str = "auth";
const FLOW: &str = "flow";
const QUIRE: &str = "quire";
const QUOIN: &str = "quoin";

const PATH: &str = "PATH";

/// Config root of Quire and Quoin, below which specification modules are installed.
const IX_HOME: &str = "IX_HOME";
/// Config root of the invocation, which Quoin prefers to `IX_HOME` and Quire does not read.
const CONFIG_ROOT: &str = "IX_CONFIG_ROOT";
/// Search paths of Quire and Quoin for specification modules.
const MODULES_PATH: &str = "IX_FILAMENT_MODULES_PATH";
const SCHEMA_PATH: &str = "IX_SCHEMA_PATH";

/// Settings that select the operator's credential store and desktop browser.
const LOGIN_SETTINGS: &[&str] = &[
    "IX_SECRETS_BACKEND",
    "IX_AGE_STORE",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_DIRS",
    "BROWSER",
    "IX_NO_BROWSER",
    "NO_BROWSER",
];

/// Shared by relay's board queries, SSH discovery, and both tools' session lookups.
const RELAY_SETTINGS: &[&str] = &[
    "HERDR_ENV",
    "HERDR_PANE_ID",
    "HERDR_SERVER",
    "HERDR_SOCKET_PATH",
    "IX_RELAY_*",
    "AGENT_MSG_ROLE",
    "CODEX_HOME",
    "CODEX_THREAD_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "DBUS_SESSION_BUS_ADDRESS",
    "LINEAR_API_KEY",
    "IX_BOARD_*",
    "SSH_AUTH_SOCK",
];

/// Only board uses the GitHub credentials, host label and metrics endpoints.
const BOARD_SETTINGS: &[&str] = &[
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "HOSTNAME",
    "IX_PROMETHEUS_URL",
    "IX_BUILD_METRICS_URL",
    "TEAM_RETRO_HOME",
];

/// Proxy settings shared by tools that make network requests.
const PROXY_SETTINGS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

/// Settings of the program of the `agent-ix/flow` module. Its npm launcher owns the other
/// `IX_FLOW_*` names, which would replace the program or its version.
const FLOW_SETTINGS: &[&str] = &["IX_FLOW_STATE_DIR", "IX_FLOW_CONFIG_ROOT", "IX_FLOW_NODE"];

/// Settings that only the program of the `agent-ix/quire` module reads.
const QUIRE_SETTINGS: &[&str] = &["QUIRE_SELFTEST_CACHE_DIR"];

/// Settings that the program of the `agent-ix/quoin` module reads. `quire` can start it.
const QUOIN_SETTINGS: &[&str] = &[
    IX_HOME,
    MODULES_PATH,
    SCHEMA_PATH,
    "QUOIN_MODULE_PATHS",
    "QUOIN_SEMANTIC_ROOT",
    "QUOIN_ORG",
    "QUIRE_DRIVER_BIN",
    "FILAMENT_ANALYZE_BIN",
    "FSL_DRIVER_BIN",
    "Z3_BIN",
    "CVC5_BIN",
    "QUOIN_SELFTEST_CACHE_DIR",
    "VISUAL",
    "EDITOR",
    "SSH_AUTH_SOCK",
    "GIT_*",
    // Exact names, because `CARGO_*` would also pass registry tokens.
    "CI",
    "GITHUB_ACTIONS",
    "GITHUB_JOB",
    "RUNNER_ARCH",
    "RUNNER_OS",
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTDOC",
    "CARGO_BUILD_RUSTDOCFLAGS",
    "CARGO_BUILD_RUSTFLAGS",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_INCREMENTAL",
    "CARGO_PROFILE_DEV_DEBUG",
    "CARGO_PROFILE_TEST_DEBUG",
    "CARGO_TARGET_*",
    "CLIPPY_CONF_DIR",
    "RUSTC",
    "RUSTC_BOOTSTRAP",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_WRAPPER",
    "RUSTDOC",
    "RUSTDOCFLAGS",
    "RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
    "RUST_TEST_NOCAPTURE",
];

/// Settings that the program of the `agent-ix/signet` module reads.
const SIGNET_SETTINGS: &[&str] = &["SIGNET_HOME", "SIGNET_KEYGEN", "SIGNET_VERIFIER_POLICY"];

/// Settings that only the program of the `agent-ix/assurance` module, `ssh-keygen` or
/// `gitsign` reads. The program also starts `quoin`, `quire` and `ix-flow`.
const ASSURANCE_SETTINGS: &[&str] = &[
    "ASSURANCE_PROTECTED_TOKENS",
    "DISPLAY",
    "EA_GITLAB_RELEASE_RECEIVER_CONFIG",
    "EA_SELFTEST_CACHE_DIR",
    "GITHUB_OUTPUT",
    "GITSIGN_*",
    "REVIEW_GATE_BASE_SHA",
    "REVIEW_GATE_PULL_REQUEST",
    "REVIEW_GATE_REPOSITORY",
    // Exact names, because `SIGSTORE_*` would also pass an identity token.
    "SIGSTORE_CONNECTOR_ID",
    "SIGSTORE_FULCIO_ROOT",
    "SIGSTORE_FULCIO_URL",
    "SIGSTORE_OIDC_CLIENT_ID",
    "SIGSTORE_OIDC_CLIENT_SECRET_FILE",
    "SIGSTORE_OIDC_ISSUER",
    "SIGSTORE_OIDC_REDIRECT_URL",
    "SIGSTORE_REKOR_PUBLIC_KEY",
    "SIGSTORE_REKOR_URL",
    "SIGSTORE_REKOR_VERSION",
    "SIGSTORE_ROOT_FILE",
    "SIGSTORE_TIMESTAMP_CERT_CHAIN",
    "SIGSTORE_TIMESTAMP_SERVER_URL",
    "SIGSTORE_TOKEN_PROVIDER",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
];

/// Settings of a tool module. Neither an operator catalog nor a manifest can obtain them.
#[implements("FR-201-AC-1", "FR-201-AC-2")]
fn tool_settings(module: &ModuleId, origin: ModuleOrigin) -> Vec<&'static str> {
    if origin == ModuleOrigin::Community || module.publisher() != OFFICIAL_PUBLISHER {
        return Vec::new();
    }
    match module.name() {
        "board" => [BOARD_SETTINGS, RELAY_SETTINGS, PROXY_SETTINGS].concat(),
        "relay" => [RELAY_SETTINGS, PROXY_SETTINGS].concat(),
        FLOW => FLOW_SETTINGS.to_vec(),
        QUIRE => [
            QUIRE_SETTINGS,
            QUOIN_SETTINGS,
            FLOW_SETTINGS,
            PROXY_SETTINGS,
        ]
        .concat(),
        QUOIN => [QUOIN_SETTINGS, FLOW_SETTINGS, PROXY_SETTINGS].concat(),
        "signet" => SIGNET_SETTINGS.to_vec(),
        "assurance" => [
            ASSURANCE_SETTINGS,
            QUOIN_SETTINGS,
            FLOW_SETTINGS,
            PROXY_SETTINGS,
        ]
        .concat(),
        _ => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OptionalRoute {
    Login,
    Logout,
    Whoami,
    Flow,
    Board,
    Relay,
}

impl OptionalRoute {
    const ALL: [Self; 6] = [
        Self::Login,
        Self::Logout,
        Self::Whoami,
        Self::Flow,
        Self::Board,
        Self::Relay,
    ];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|route| route.name() == name)
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Logout => "logout",
            Self::Whoami => "whoami",
            Self::Flow => "flow",
            Self::Board => "board",
            Self::Relay => "relay",
        }
    }

    /// Name of the `agent-ix` module that supplies the route.
    const fn module(self) -> &'static str {
        match self {
            Self::Login | Self::Logout | Self::Whoami => AUTH,
            Self::Flow => FLOW,
            Self::Board | Self::Relay => self.name(),
        }
    }

    pub(crate) const fn activation(self) -> &'static str {
        match self {
            Self::Login | Self::Logout | Self::Whoami => "ix install agent-ix/auth",
            Self::Flow => "ix install agent-ix/flow",
            Self::Board => "ix install agent-ix/board",
            Self::Relay => "ix install agent-ix/relay",
        }
    }

    const fn settings(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Login | Self::Logout | Self::Whoami => Some(LOGIN_SETTINGS),
            Self::Flow | Self::Board | Self::Relay => None,
        }
    }
}

/// Tool roots that require a first-party source or an explicit link and native dispatch.
#[implements("FR-200-AC-8", "FR-200-AC-3")]
pub(crate) fn tool_roots() -> std::collections::BTreeSet<String> {
    [OptionalRoute::Board, OptionalRoute::Relay]
        .map(|route| route.name().to_owned())
        .into()
}

/// Return the exact reserved paths and the modules that may declare them.
///
/// The contract refuses a reserved path that this table omits.
#[implements("FR-170-AC-2", "FR-200-AC-1", "FR-200-AC-2")]
pub(crate) fn reserved_routes() -> BTreeMap<Vec<String>, ModuleId> {
    OptionalRoute::ALL
        .into_iter()
        .filter_map(|route| {
            let module = ModuleId::try_new("agent-ix", route.module()).ok()?;
            Some((vec![route.name().to_owned()], module))
        })
        .collect()
}

/// Select the variables that the child of an admitted route receives.
#[implements("FR-170-AC-3", "FR-187-AC-7", "FR-201-AC-1", "FR-201-AC-2")]
pub(crate) fn environment(
    route: &ModuleRoute<'_>,
    config_root: Option<&OsStr>,
) -> Vec<(OsString, OsString)> {
    let mut settings = route
        .command_path()
        .first()
        .and_then(|root| OptionalRoute::from_name(root))
        .and_then(OptionalRoute::settings)
        .map_or_else(
            || {
                let command = route.command();
                tool_settings(command.module_id(), command.origin())
            },
            <[&str]>::to_vec,
        );
    settings.extend(
        route
            .command()
            .assigned_environment()
            .iter()
            .map(ix_marketplace::VariablePattern::as_str),
    );
    let mut environment = child_environment(std::env::vars_os(), config_root, &settings);
    if is_tool(&route.command(), QUIRE) {
        if let Some(root) = value(&environment, CONFIG_ROOT).map(OsStr::to_owned) {
            set(&mut environment, IX_HOME, root);
        }
        if lacks_specifications(&environment)
            && let Some(carried) = carried_specifications()
        {
            set(&mut environment, MODULES_PATH, carried.into());
        }
    }
    environment
}

/// Whether the command belongs to this first-party tool module, as in [`tool_settings`].
fn is_tool(command: &ModuleCommand<'_>, name: &str) -> bool {
    let module = command.module_id();
    command.origin() != ModuleOrigin::Community
        && module.publisher() == OFFICIAL_PUBLISHER
        && module.name() == name
}

fn value<'a>(environment: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    let found = environment.iter().find(|(key, _)| key == name);
    found
        .map(|(_, value)| value.as_os_str())
        .filter(|it| !it.is_empty())
}

fn set(environment: &mut Vec<(OsString, OsString)>, name: &str, value: OsString) {
    environment.retain(|(key, _)| key != name);
    environment.push((name.into(), value));
}

/// Whether a Quire with this environment has no specification module of the operator.
///
/// Quire reads its search path before the installed modules, so what the host supplies must
/// not hide an installed one or a setting.
#[implements("FR-187-AC-5", "FR-187-AC-6")]
fn lacks_specifications(environment: &[(OsString, OsString)]) -> bool {
    let set = [MODULES_PATH, SCHEMA_PATH].map(|name| value(environment, name));
    let root = match value(environment, IX_HOME) {
        Some(root) => Some(PathBuf::from(root)),
        None => home::home_dir().map(|home| home.join(".ix")),
    };
    let (None, None, Some(root)) = (set[0], set[1], root) else {
        return false;
    };
    match root.join("filament/modules").read_dir() {
        // An unreadable entry can be a module, and then Quire reports it.
        Ok(mut entries) => !entries
            .any(|entry| entry.map_or(true, |entry| entry.path().join("manifest.yaml").exists())),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The specification modules that this distribution carries.
#[implements("FR-187-AC-5")]
fn carried_specifications() -> Option<PathBuf> {
    let carried = crate::secrets::catalog::distribution_catalog()?.join("spec-modules");
    carried.is_dir().then_some(carried)
}

/// Let a Quire that has no specification modules find the active Quoin, which installs them.
///
/// Puts the directory of Quoin's program first in `PATH`. The caller holds the returned
/// program until Quire exits. Without a usable Quoin the environment stays as it is.
#[implements("FR-187-AC-6")]
pub(crate) fn supply_quoin(
    route: &ModuleRoute<'_>,
    registry: &ModuleRegistry<'_>,
    environment: &mut Vec<(OsString, OsString)>,
) -> Option<PinnedProgram> {
    if !is_tool(&route.command(), QUIRE) || !lacks_specifications(environment) {
        return None;
    }
    let quoin = registry.command(QUOIN).ok()??;
    let (quoin, _) = is_tool(&quoin, QUOIN).then(|| quoin.select(&[]))??;
    let blocked = |it: ix_marketplace::Withdrawal| it.status == WithdrawalStatus::Blocked;
    if quoin.withdrawal().is_some_and(blocked) {
        return None;
    }
    let program = quoin.pin().ok()?;
    let directory = program.path().parent()?.to_owned();
    let inherited = value(environment, PATH).unwrap_or_default();
    let others = std::env::split_paths(inherited).filter(|it| !it.as_os_str().is_empty());
    let path = std::env::join_paths(std::iter::once(directory).chain(others)).ok()?;
    set(environment, PATH, path);
    Some(program)
}

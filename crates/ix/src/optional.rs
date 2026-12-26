// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command roots that only assigned first-party modules may supply (FR-170), and the variables
//! that first-party tool modules receive (FR-201).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

use ix_marketplace::execution::{ModuleRoute, child_environment};
use ix_marketplace::{ModuleOrigin, OFFICIAL_PUBLISHER};
use ix_module::manifest::ModuleId;
use ix_trace_rs::implements;

const AUTH: &str = "auth";
const FLOW: &str = "flow";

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

/// Settings that only the program of the `agent-ix/quire` module reads.
const QUIRE_SETTINGS: &[&str] = &["QUIRE_SELFTEST_CACHE_DIR"];

/// Settings that the program of the `agent-ix/quoin` module reads. `quire` can start it.
const QUOIN_SETTINGS: &[&str] = &[
    "IX_HOME",
    "IX_FILAMENT_MODULES_PATH",
    "IX_SCHEMA_PATH",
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
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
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

/// Settings of a tool module. Neither an operator catalog nor a manifest can obtain them.
#[implements("FR-201-AC-1", "FR-201-AC-2")]
fn tool_settings(module: &ModuleId, origin: ModuleOrigin) -> Vec<&'static str> {
    if origin == ModuleOrigin::Community || module.publisher() != OFFICIAL_PUBLISHER {
        return Vec::new();
    }
    match module.name() {
        "quire" => [QUIRE_SETTINGS, QUOIN_SETTINGS].concat(),
        "quoin" => QUOIN_SETTINGS.to_vec(),
        _ => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OptionalRoute {
    Login,
    Logout,
    Whoami,
    Flow,
}

impl OptionalRoute {
    const ALL: [Self; 4] = [Self::Login, Self::Logout, Self::Whoami, Self::Flow];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|route| route.name() == name)
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Logout => "logout",
            Self::Whoami => "whoami",
            Self::Flow => "flow",
        }
    }

    /// Name of the `agent-ix` module that supplies the route.
    const fn module(self) -> &'static str {
        match self {
            Self::Login | Self::Logout | Self::Whoami => AUTH,
            Self::Flow => FLOW,
        }
    }

    pub(crate) const fn activation(self) -> &'static str {
        match self {
            Self::Login | Self::Logout | Self::Whoami => "ix install agent-ix/auth",
            Self::Flow => "ix install agent-ix/flow",
        }
    }

    const fn settings(self) -> &'static [&'static str] {
        match self {
            Self::Login | Self::Logout | Self::Whoami => LOGIN_SETTINGS,
            Self::Flow => &[],
        }
    }
}

/// Return the exact reserved paths and the modules that may declare them.
///
/// The contract refuses a reserved path that this table omits.
#[implements("FR-170-AC-2")]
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
#[implements("FR-170-AC-3")]
pub(crate) fn environment(
    route: &ModuleRoute<'_>,
    config_root: Option<&OsStr>,
) -> Vec<(OsString, OsString)> {
    let settings = route
        .command_path()
        .first()
        .and_then(|root| OptionalRoute::from_name(root))
        .map_or_else(
            || {
                let command = route.command();
                tool_settings(command.module_id(), command.origin())
            },
            |route| route.settings().to_vec(),
        );
    child_environment(std::env::vars_os(), config_root, &settings)
}

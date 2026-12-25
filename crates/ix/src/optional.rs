// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command roots that only assigned first-party modules may supply (FR-170).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

use ix_marketplace::execution::{ModuleRoute, child_environment};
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
        .map_or(&[][..], OptionalRoute::settings);
    child_environment(std::env::vars_os(), config_root, settings)
}

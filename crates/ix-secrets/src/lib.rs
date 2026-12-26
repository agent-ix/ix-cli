// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Credential resolution and backend selection for IX invocations (FR-078–FR-083).

#![forbid(unsafe_code)]

mod address;
mod age_store;
mod error;
mod events;
#[cfg(target_os = "linux")]
pub mod filesystem;
mod keyring;
pub mod policy;
mod session;

pub use address::{CatalogAddress, CredentialAddress, Declaration, LegacyId, ModuleAddress};
pub use age_store::{AgeStores, admitted_root};
pub use error::{SecretsError, SecretsErrorCode};
pub use events::{AgeStore, AgeStoreState, BackendState, EntryChange, SecretEvent, SecretReport};
pub use ix_cli_kit::secrets::{DeleteStatus, Presence, SecretValue};
pub use keyring::{Keyring, SystemKeyring};
pub use policy::{AgeSelection, BackendMode};
pub use session::{Backend, BackendSelection, CredentialSource, Resolved, Session};

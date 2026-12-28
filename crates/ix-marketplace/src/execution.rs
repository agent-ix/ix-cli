// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Authorized launch and supervision of module executables (FR-049).
//!
//! A [`ModuleRegistry`] pairs admitted modules with the [`RouteAuthority`] bound
//! to their receipt and activation. [`ModuleRoute::run_passthrough`] and
//! [`ModuleRoute::run_structured`] are the only ways to start a route, and both
//! start the child inside the authority's lease.

mod authority;
mod broker;
mod environment;
mod error;
mod passthrough;
mod registry;
mod structured;
mod supervise;

pub use authority::{RetainedArtifact, RouteAuthority};
pub use broker::{OperationCompletion, OperationGrant, OperationProvider, PreparedOperation};
pub use environment::child_environment;
pub use error::{ExecutionError, ExecutionErrorCode, denial_reason};
pub(crate) use registry::Ineligibility;
pub use registry::{ModuleCommand, ModuleRegistry, ModuleRoute, PinnedProgram};
pub use structured::{ModuleEvent, StructuredOutcome};
pub use supervise::{ChildScope, Deferral, Interruption, Interrupts, Supervision};

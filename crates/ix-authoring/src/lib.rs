// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Create, validate, fixture-test and package modules without installing them.
//!
//! Every operation inspects a private copy of the module, held by an
//! [`InspectedModule`]. None of them reads or writes an installation scope.

#![forbid(unsafe_code)]

mod error;
mod fixture;
mod inspect;
mod package;
mod scaffold;

pub use error::{AuthoringError, AuthoringErrorCode};
pub use fixture::{Expectation, FIXTURE_FILE, FixtureCase, FixtureSuite, ReportStatus};
pub use inspect::{HostSurface, InspectedModule, ModuleReport};
pub use package::{PackageReport, publish_package};
pub use scaffold::{ModuleKind, create_module};

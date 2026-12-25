// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Opt-in consent, observation and bounded CLI delivery (FR-087–FR-090).

#[cfg(target_os = "linux")]
mod local;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_config::Environment;
use ix_telemetry::{Consent, ExportError, Exporter, Measurement, Operation};
use ix_trace_rs::implements;

const DELIVERY_BUDGET: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
struct Window(Instant);

impl Window {
    fn remaining_at(self, now: Instant) -> Duration {
        DELIVERY_BUDGET.saturating_sub(now.saturating_duration_since(self.0))
    }

    fn check(self) -> Result<(), ExportError> {
        if self.remaining_at(Instant::now()).is_zero() {
            return Err(ExportError::Expired);
        }
        Ok(())
    }
}

enum Authority {
    Inherited,
    File(PathBuf),
}

impl Authority {
    fn current(&self) -> Consent {
        match self {
            Self::Inherited => Consent::Enabled,
            Self::File(root) if file_opt_in(root) => Consent::Enabled,
            Self::File(_) => Consent::Disabled,
        }
    }
}

#[cfg(test)]
type InjectedExporter =
    std::sync::Arc<dyn Fn(Window) -> Result<Box<dyn Exporter>, ExportError> + Send + Sync>;

#[derive(Clone)]
enum Factory {
    Local,
    #[cfg(test)]
    Injected(InjectedExporter),
}

impl Factory {
    fn initialize(
        self,
        root: Option<PathBuf>,
        window: Window,
    ) -> Result<Box<dyn Exporter>, ExportError> {
        match self {
            Self::Local => local_exporter(root, window),
            #[cfg(test)]
            Self::Injected(create) => create(window),
        }
    }
}

pub(super) struct Telemetry<'a> {
    environment: &'a dyn Environment,
    factory: Factory,
}

impl Telemetry<'_> {
    pub(super) fn process() -> Self {
        Self {
            environment: &crate::config::process_env,
            factory: Factory::Local,
        }
    }

    #[implements(
        "FR-087-AC-1",
        "FR-087-AC-3",
        "FR-087-AC-5",
        "FR-089-AC-1",
        "FR-047-AC-6",
        "FR-051-AC-5"
    )]
    pub(super) fn start(&self, operation: Operation) -> Option<Invocation> {
        let inherited = self.environment.var("IX_TELEMETRY");
        let authority_from_environment = match inherited.as_deref() {
            Some(value) if value == "true" => true,
            Some(_) => return None,
            None => false,
        };
        let root = default_root(self.environment);
        let authority = if authority_from_environment {
            Authority::Inherited
        } else {
            Authority::File(root.clone()?)
        };
        let measurement = Measurement::start(operation, authority.current())?;
        Some(Invocation {
            root,
            authority,
            measurement,
            factory: self.factory.clone(),
        })
    }
}

pub(super) struct Invocation {
    root: Option<PathBuf>,
    authority: Authority,
    measurement: Measurement,
    factory: Factory,
}

impl Invocation {
    #[implements(
        "FR-088-AC-1",
        "FR-089-AC-1",
        "FR-089-AC-2",
        "FR-089-AC-5",
        "FR-051-AC-5"
    )]
    pub(super) fn finish(self, exit: ExitCode) {
        let window = Window(Instant::now());
        let Some(outcome) = Outcome::ALL
            .iter()
            .copied()
            .find(|value| ExitCode::from(*value) == exit)
        else {
            return;
        };
        let observation = self.measurement.finish(outcome);
        let (complete, finished) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("ix-telemetry".into())
            .spawn(move || {
                let deliver = || {
                    let Some(event) = observation.admit(self.authority.current()) else {
                        return Ok(());
                    };
                    window.check()?;
                    let exporter = self.factory.initialize(self.root, window)?;
                    window.check()?;
                    exporter.export(&event)
                };
                let result = deliver();
                let _ = complete.send(result);
            });
        if worker.is_ok() {
            let _ = finished.recv_timeout(window.remaining_at(Instant::now()));
        }
    }
}

#[implements("FR-087-AC-1", "FR-087-AC-5")]
fn default_root(env: &dyn Environment) -> Option<PathBuf> {
    let root = match env.var("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(env.var("HOME")?).join(".config"),
    };
    (root.is_absolute() && !root.components().any(|part| part == Component::ParentDir))
        .then(|| root.join("ix"))
}

#[cfg(target_os = "linux")]
fn file_opt_in(root: &Path) -> bool {
    local::file_opt_in(root)
}

#[cfg(not(target_os = "linux"))]
#[implements("FR-087-AC-4")]
fn file_opt_in(_: &Path) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn local_exporter(root: Option<PathBuf>, window: Window) -> Result<Box<dyn Exporter>, ExportError> {
    let root = root.ok_or(ExportError::Unavailable)?;
    Ok(Box::new(local::LocalExporter::new(root, window)))
}

#[cfg(not(target_os = "linux"))]
fn local_exporter(_: Option<PathBuf>, _: Window) -> Result<Box<dyn Exporter>, ExportError> {
    Err(ExportError::Unavailable)
}

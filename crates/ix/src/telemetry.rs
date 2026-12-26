// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Opt-in consent, observation and bounded CLI delivery (FR-087–FR-090).

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(all(test, target_os = "linux"))]
mod tests;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;
pub(crate) use local::file_opt_in;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use unsupported as local;

use std::path::{Component, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_config::Environment;
use ix_telemetry::{Consent, ExportError, Exporter, Measurement, Operation};
use ix_trace_rs::implements;

const DELIVERY_BUDGET: Duration = Duration::from_millis(50);

/// The time in which one telemetry step may begin.
#[derive(Clone)]
struct Window {
    deadline: Instant,
    /// The number of further checks that pass before the window expires.
    #[cfg(all(test, target_os = "linux"))]
    checks: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
}

impl Window {
    const fn until(deadline: Instant) -> Self {
        Self {
            deadline,
            #[cfg(all(test, target_os = "linux"))]
            checks: None,
        }
    }

    fn opening_at(started: Instant) -> Self {
        Self::until(started + DELIVERY_BUDGET)
    }

    fn remaining_at(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    fn check(&self) -> Result<(), ExportError> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(checks) = &self.checks {
            use std::sync::atomic::Ordering::SeqCst;
            checks
                .try_update(SeqCst, SeqCst, |left| left.checked_sub(1))
                .map_err(|_| ExportError::Expired)?;
        }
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
            Self::File(root) if local::file_opt_in(root) => Consent::Enabled,
            Self::File(_) => Consent::Disabled,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
type InjectedExporter =
    std::sync::Arc<dyn Fn(Window) -> Result<Box<dyn Exporter>, ExportError> + Send + Sync>;

#[derive(Clone)]
enum Factory {
    Local,
    /// The local exporter with a delivery budget that a loaded test host can meet.
    #[cfg(all(test, target_os = "linux"))]
    LocalWithin(Duration),
    #[cfg(all(test, target_os = "linux"))]
    Injected(InjectedExporter),
}

impl Factory {
    /// Opens the delivery window at the final outcome of the command.
    fn window(&self) -> Window {
        let started = Instant::now();
        match self {
            Self::Local => Window::opening_at(started),
            #[cfg(all(test, target_os = "linux"))]
            Self::LocalWithin(budget) => Window::until(started + *budget),
            #[cfg(all(test, target_os = "linux"))]
            Self::Injected(_) => Window::opening_at(started),
        }
    }

    fn initialize(
        self,
        root: Option<PathBuf>,
        window: Window,
    ) -> Result<Box<dyn Exporter>, ExportError> {
        match self {
            Self::Local => local::exporter(root, window),
            #[cfg(all(test, target_os = "linux"))]
            Self::LocalWithin(_) => local::exporter(root, window),
            #[cfg(all(test, target_os = "linux"))]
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

    /// The process telemetry for a fixture that reads the delivered record.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn process_within(budget: Duration) -> Self {
        Self {
            factory: Factory::LocalWithin(budget),
            ..Self::process()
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
        let initial = match &authority {
            Authority::Inherited => Consent::Enabled,
            Authority::File(root) if cfg!(any(target_os = "linux", target_os = "macos")) => {
                let path = root.clone();
                discover_consent(move || local::file_opt_in(&path))
            }
            Authority::File(_) => Consent::Disabled,
        };
        let measurement = Measurement::start(operation, initial)?;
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
        let window = self.factory.window();
        let _ = self.finish_within(&window, exit);
    }

    /// Returns the worker's disposition if it arrives before the window expires.
    fn finish_within(self, window: &Window, exit: ExitCode) -> Option<Result<(), ExportError>> {
        let outcome = Outcome::ALL
            .iter()
            .copied()
            .find(|value| ExitCode::from(*value) == exit)?;
        let observation = self.measurement.finish(outcome);
        let worker = window.clone();
        wait_within(window, move || {
            worker.check()?;
            let Some(event) = observation.admit(self.authority.current()) else {
                return Ok(());
            };
            worker.check()?;
            let exporter = self.factory.initialize(self.root, worker.clone())?;
            worker.check()?;
            exporter.export(&event)
        })
    }
}

#[implements("FR-087-AC-6", "FR-089-AC-5")]
fn wait_within<T: Send + 'static>(
    window: &Window,
    operation: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (complete, finished) = mpsc::channel();
    thread::Builder::new()
        .name("ix-telemetry".into())
        .spawn(move || {
            let _ = complete.send(operation());
        })
        .ok()?;
    let result = finished
        .recv_timeout(window.remaining_at(Instant::now()))
        .ok()?;
    window.check().ok()?;
    Some(result)
}

#[implements("FR-087-AC-6")]
fn discover_consent(read: impl FnOnce() -> bool + Send + 'static) -> Consent {
    match wait_within(&Window::opening_at(Instant::now()), read) {
        Some(true) => Consent::Enabled,
        _ => Consent::Disabled,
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

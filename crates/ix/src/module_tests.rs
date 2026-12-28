// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Assembled-host tests of module dispatch with synthetic providers (IT-002).
//!
//! Every case enters through [`crate::execute`]. The module executable is the
//! `module-fixture` example, which `cargo test -p ix` builds.

mod flow_help;
mod installed;
#[path = "../tests/support/package.rs"]
pub(crate) mod package;
#[cfg(target_os = "linux")]
#[path = "../tests/support/stack.rs"]
#[allow(
    dead_code,
    reason = "the host tests link the stack and never publish it"
)]
pub(crate) mod stack;

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_marketplace::ModuleOrigin;
use ix_marketplace::execution::{
    ChildScope, ExecutionErrorCode, Interrupts, ModuleRegistry, OperationCompletion,
    OperationGrant, OperationProvider, PreparedOperation, RetainedArtifact, RouteAuthority,
    Supervision,
};
use ix_module::manifest::{
    AdmissionContext, AdmittedModule, CommandRoute, MANIFEST_FILE, ManifestError,
    ManifestErrorCode, ModuleId, admit_artifact,
};
use ix_module::protocol::{
    BrokerFailure, Frame, HostFrame, HostMessage, JsonObject, Operation, OperationName,
    PROTOCOL_VERSION, read_frame,
};
use ix_trace_rs::trace;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
use nix::unistd::{Pid, getpgrp, setsid, ttyname};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::dispatch::Providers;
use crate::routes;
use crate::terminal::Terminal;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const DRIVER_ARGS: &str = "IX_MODULE_TEST_ARGS";
const DRIVER_SESSION: &str = "IX_MODULE_TEST_SESSION";
const DRIVER_WORKSPACE: &str = "IX_MODULE_TEST_WORKSPACE";
const AUDIENCE: &str = "https://catalog.example";
const TERMINATE: usize = 15;
const INTERRUPT: usize = 2;

/// Locate the conformance fixtures inside the locked `ix-module` checkout.
fn contract_fixtures() -> Result<PathBuf> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let version = Command::new(&cargo).arg("-vV").output()?;
    let version = String::from_utf8(version.stdout)?;
    let platform = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .ok_or("cargo did not report its host platform")?;
    let metadata = Command::new(&cargo)
        .args(["metadata", "--format-version=1", "--locked", "--offline"])
        .args(["--filter-platform", platform])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()?;
    if !metadata.status.success() {
        return Err(String::from_utf8_lossy(&metadata.stderr).into());
    }
    let metadata: Value = serde_json::from_slice(&metadata.stdout)?;
    let manifest = metadata
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|package| text(package, "name") == Some("ix-module"))
        .and_then(|package| text(package, "manifest_path"))
        .ok_or("ix-module is not in the resolved graph")?;
    Ok(Path::new(manifest)
        .parent()
        .ok_or("the manifest has no directory")?
        .join("tests/fixtures"))
}

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

/// Directory on the fixture's file system that holds this process's artifacts.
fn workspace() -> Result<PathBuf> {
    if let Some(owned_by_parent) = std::env::var_os(DRIVER_WORKSPACE) {
        return Ok(owned_by_parent.into());
    }
    let tests = std::env::current_exe()?;
    Ok(tests
        .parent()
        .ok_or("the test binary has no directory")?
        .to_owned())
}

/// The module executable that `cargo test -p ix` builds.
fn fixture() -> Result<PathBuf> {
    let tests = std::env::current_exe()?;
    let tests = tests.parent().ok_or("the test binary has no directory")?;
    Ok(tests.with_file_name("examples").join("module-fixture"))
}

/// A synthetic verified artifact.
struct Artifact {
    root: TempDir,
}

impl Artifact {
    fn new(manifest: &str) -> Result<Self> {
        let fixture = fixture()?;
        // Hard links keep an entrypoint that is never open for writing.
        let root = tempfile::tempdir_in(workspace()?)?;
        fs::write(root.path().join(MANIFEST_FILE), manifest)?;
        fs::create_dir(root.path().join("bin"))?;
        for name in ["demo", "run", "server"] {
            fs::hard_link(&fixture, root.path().join("bin").join(name)).map_err(|error| {
                format!(
                    "run `cargo test -p ix` to build {}: {error}",
                    fixture.display()
                )
            })?;
        }
        Ok(Self { root })
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn admit(&self, id: &str) -> Result<std::result::Result<AdmittedModule, ManifestError>> {
        Ok(admit_artifact(&AdmissionContext {
            host_version: &Version::new(1, 2, 3),
            platform: "linux/x86_64",
            protocols: &[PROTOCOL_VERSION],
            artifact_root: self.path(),
            verified_id: &id.parse::<ModuleId>()?,
            reserved_roots: &routes::reserved_roots(),
            reserved_routes: &std::collections::BTreeMap::new(),
            root_owners: &std::collections::BTreeMap::new(),
            storage_owners: &std::collections::BTreeMap::new(),
            reserved_storage: &std::collections::BTreeSet::new(),
        }))
    }
}

/// Synthetic authority records for one registered module.
struct Authority {
    artifact: PathBuf,
    refusal: Cell<Option<BrokerFailure>>,
    grant: RefCell<Option<OperationGrant>>,
    revoke_after_use: bool,
    launches: Cell<usize>,
    leased: Cell<bool>,
    /// Runs when the host drops the artifact pin.
    unpinned: Rc<dyn Fn()>,
}

struct Pin(Rc<dyn Fn()>);

impl RetainedArtifact for Pin {}

impl Drop for Pin {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl RouteAuthority for Authority {
    fn origin(&self) -> ModuleOrigin {
        ModuleOrigin::Community
    }

    fn launch(
        &self,
        _route: &CommandRoute,
        start: &mut dyn FnMut(&Path),
    ) -> std::result::Result<Box<dyn RetainedArtifact>, BrokerFailure> {
        self.launches.set(self.launches.get() + 1);
        if let Some(reason) = self.refusal.get() {
            return Err(reason);
        }
        self.leased.set(true);
        start(&self.artifact);
        self.leased.set(false);
        Ok(Box::new(Pin(Rc::clone(&self.unpinned))))
    }

    fn operate(
        &self,
        command_path: &[String],
        _operation: &Operation,
        start: &mut dyn FnMut(&OperationGrant),
    ) -> std::result::Result<(), BrokerFailure> {
        assert!(!self.leased.get(), "the launch lease must have ended");
        assert_eq!(command_path, ["demo", "inspect"]);
        let grant = self.grant.borrow().clone();
        start(&grant.ok_or(BrokerFailure::CapabilityDenied)?);
        if self.revoke_after_use {
            self.grant.take();
        }
        Ok(())
    }
}

fn lookup(version: u32) -> Result<Operation> {
    Ok(Operation {
        name: OperationName::try_new("fixture.lookup")?,
        version: version.try_into()?,
    })
}

fn grant(audience: &str) -> Result<OperationGrant> {
    Ok(OperationGrant {
        operation: lookup(1)?,
        audience: audience.to_owned(),
        secret: Some("mod-8-agent-ix-demo-tools.service-token".to_owned()),
    })
}

/// Synthetic operation provider that counts credential lookups.
struct Catalog {
    operation: Operation,
    credentials: Cell<usize>,
    /// Holds a started operation until the host shows progress.
    release: Option<Arc<AtomicBool>>,
    /// Runs after a started operation, before its reply reaches the module.
    finished: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupParameters {
    name: String,
}

struct Lookup<'a> {
    catalog: &'a Catalog,
    name: String,
}

impl OperationProvider for Catalog {
    fn operation(&self) -> &Operation {
        &self.operation
    }

    fn audience(&self) -> &str {
        AUDIENCE
    }

    fn prepare(
        &self,
        parameters: &JsonObject,
    ) -> std::result::Result<Box<dyn PreparedOperation + '_>, BrokerFailure> {
        let LookupParameters { name } = parameters
            .decode()
            .map_err(|_| BrokerFailure::InvalidParameters)?;
        Ok(Box::new(Lookup {
            catalog: self,
            name,
        }))
    }
}

impl PreparedOperation for Lookup<'_> {
    fn start(
        self: Box<Self>,
        grant: &OperationGrant,
    ) -> std::result::Result<OperationCompletion, BrokerFailure> {
        assert!(grant.secret.is_some());
        self.catalog
            .credentials
            .set(self.catalog.credentials.get() + 1);
        let release = self.catalog.release.clone();
        let finished = self.catalog.finished.clone();
        let name = self.name;
        Ok(Box::new(move || {
            if let Some(release) = release {
                wait_until(|| release.load(Ordering::SeqCst));
            }
            if let Some(finished) = finished {
                finished();
            }
            JsonObject::try_encode(&json!({"name": name, "size": 3}))
                .map_err(|_| BrokerFailure::OperationFailed)
        }))
    }
}

/// The assembled host with one synthetic module.
struct Host {
    artifact: Artifact,
    module: AdmittedModule,
    authority: Authority,
    catalog: Option<Catalog>,
    /// Injected signals, or `None` to use the production supervision.
    pending: Option<Arc<AtomicUsize>>,
    scope: ChildScope,
    scratch: TempDir,
}

impl Host {
    fn new(manifest: &str, id: &str) -> Result<Self> {
        let artifact = Artifact::new(manifest)?;
        Self::with_artifact(artifact, id)
    }

    fn with_artifact(artifact: Artifact, id: &str) -> Result<Self> {
        let module = artifact.admit(id)??;
        Ok(Self {
            authority: Authority {
                artifact: artifact.path().to_owned(),
                refusal: Cell::new(None),
                grant: RefCell::new(None),
                revoke_after_use: false,
                launches: Cell::new(0),
                leased: Cell::new(false),
                unpinned: Rc::new(|| {}),
            },
            artifact,
            module,
            catalog: None,
            pending: Some(Arc::default()),
            scope: ChildScope::Owned,
            scratch: tempfile::tempdir_in(workspace()?)?,
        })
    }

    /// Use the contract's full manifest, with `demo inspect` and `demo export`.
    fn demo() -> Result<Self> {
        let manifest = fs::read_to_string(contract_fixtures()?.join("full/ix-module.toml"))?;
        Self::new(&manifest, "agent-ix/demo-tools")
    }

    fn scratch(&self, name: &str) -> PathBuf {
        self.scratch.path().join(name)
    }

    fn run(&self, args: &[&str]) -> Finished {
        self.run_with(args, |_| {})
    }

    fn run_with(&self, args: &[&str], observe: impl FnMut(&[u8])) -> Finished {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        self.run_native(&args, observe)
    }

    fn run_native(&self, args: &[OsString], observe: impl FnMut(&[u8])) -> Finished {
        run_host(self, args.iter().cloned(), observe)
    }

    /// Run `demo inspect` in a scenario that uses one scratch file.
    fn inspect(&self, scenario: &str, file: &Path) -> Finished {
        self.run(&["demo", "inspect", &scenario_with(scenario, file)])
    }
}

/// Run `ix <args>` with JSON diagnostics and show `observe` each stderr write.
fn run_host(
    providers: &impl Providers,
    args: impl Iterator<Item = OsString>,
    observe: impl FnMut(&[u8]),
) -> Finished {
    let args = ["ix", "--diagnostics-format=json"]
        .map(OsString::from)
        .into_iter()
        .chain(args)
        .collect::<Vec<_>>();
    let mut stdout = Vec::new();
    let mut stderr = Observed {
        bytes: Vec::new(),
        observe,
    };
    let started = Instant::now();
    let exit = crate::execute(
        &args,
        providers,
        &mut stdout,
        &mut stderr,
        &Terminal::piped(),
    );
    Finished {
        exit,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
        elapsed: started.elapsed(),
    }
}

fn scenario_with(scenario: &str, file: &Path) -> String {
    format!("{scenario}={}", file.display())
}

impl Providers for Host {
    fn modules(&self) -> ModuleRegistry<'_> {
        let mut registry = ModuleRegistry::new(routes::reserved_roots());
        for command in &self.module.manifest().commands {
            let registered = registry.register(&self.module, &command.root, &self.authority);
            assert!(registered.is_ok(), "{registered:?}");
        }
        if let Some(catalog) = &self.catalog {
            registry.register_operation(catalog);
        }
        registry
    }

    fn supervision(&self) -> io::Result<Supervision> {
        let Some(pending) = &self.pending else {
            return Supervision::process();
        };
        Ok(Supervision {
            interrupts: Interrupts::from_pending(Arc::clone(pending)),
            passthrough: self.scope,
        })
    }
}

struct Observed<F> {
    bytes: Vec<u8>,
    observe: F,
}

impl<F: FnMut(&[u8])> Write for Observed<F> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buffer);
        (self.observe)(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
struct Finished {
    exit: ExitCode,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

impl Finished {
    fn records(&self) -> Vec<Value> {
        self.stderr
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// Assert that the invocation failed with one final error and no result.
    fn failed(&self, exit: impl Into<ExitCode>, kind: &str, reason: Option<&str>) {
        assert_eq!(self.exit, exit.into(), "{self:?}");
        assert_eq!(self.stdout, "", "{self:?}");
        let records = self.records();
        let record = records.last().unwrap_or(&Value::Null);
        assert_eq!(text(record, "kind"), Some(kind), "{self:?}");
        assert_eq!(text(record, "reason"), reason, "{self:?}");
    }

    fn succeeded(&self, stdout: &str) {
        assert_eq!(self.exit, ExitCode::SUCCESS, "{self:?}");
        assert_eq!(self.stdout, stdout, "{self:?}");
    }
}

fn wait_until(ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() && started.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(5));
    }
}

/// Assert that the process recorded in `file` started and no longer runs.
fn assert_stopped(file: &Path) -> Result {
    let pid = Pid::from_raw(fs::read_to_string(file)?.parse()?);
    // A killed descendant remains visible until init reaps it.
    wait_until(|| kill(pid, None).is_err());
    assert!(kill(pid, None).is_err(), "process {pid} still runs");
    Ok(())
}

#[trace("FR-050-AC-4", "FR-052-AC-4", "FR-047-AC-8", "FR-049-AC-10")]
#[test]
fn canonical_invocation_reaches_a_structured_module_unchanged() -> Result {
    let frame = fs::read(contract_fixtures()?.join("protocol/invoke.ndjson"))?;
    let frame: Option<HostFrame> = read_frame(&mut BufReader::new(frame.as_slice()))?;
    let Some(HostMessage::Invoke(expected)) = frame.map(Frame::into_message) else {
        return Err("the contract fixture is not an invocation".into());
    };
    let host = Host::new(
        r#"
        manifest_version = 1
        id = "sample/fixture"
        version = "1.0.0"
        [compatibility]
        host = "^1.0"
        protocols = [1]
        [[commands]]
        root = "fixture"
        [[commands.routes]]
        path = ["report"]
        help = "Report the invocation"
        executable = { entrypoint = "bin/run", mode = "structured" }
        [[commands.routes.arguments]]
        name = "words"
        kind = "positional"
        help = "Words to report"
        repeatable = true
        [[commands.routes.arguments]]
        name = "literal"
        kind = "flag"
        help = "Report literally"
        "#,
        "sample/fixture",
    )?;
    let args = expected
        .command_path()
        .iter()
        .chain(expected.argv())
        .map(String::as_str)
        .collect::<Vec<_>>();
    let finished = host.run(&args);
    assert_eq!(finished.exit, ExitCode::SUCCESS, "{finished:?}");
    let report: Value = serde_json::from_str(&finished.stdout)?;
    assert_eq!(
        report.get("invocation"),
        Some(&serde_json::to_value(expected)?)
    );
    assert_eq!(report.get("process_arguments"), Some(&json!(0)));
    Ok(())
}

#[trace("FR-050-AC-4", "FR-047-AC-7")]
#[test]
fn canonical_invalid_manifests_never_reach_the_registry() -> Result {
    for entry in fs::read_dir(contract_fixtures()?.join("invalid"))? {
        let path = entry?.path();
        let artifact = Artifact::new(&fs::read_to_string(&path)?)?;
        let admitted = artifact.admit("sample/simple")?;
        assert!(admitted.is_err(), "{} was admitted", path.display());
    }
    Ok(())
}

#[trace("FR-049-AC-8")]
#[test]
fn every_built_in_root_is_refused_at_admission_and_registration() -> Result {
    let manifest = |root: &str| {
        format!(
            r#"
            manifest_version = 1
            id = "sample/simple"
            version = "1.0.0"
            [compatibility]
            host = "^1.0"
            [[commands]]
            root = "{root}"
            routes = [{{ path = [], help = "Run", executable = {{ entrypoint = "bin/run", mode = "passthrough" }} }}]
            "#
        )
    };
    let roots = routes::reserved_roots();
    for root in ["completion", "help", "local", "marketplace", "search"] {
        assert!(roots.contains(root), "{root}");
    }
    for root in &roots {
        let refused = Artifact::new(&manifest(root))?.admit("sample/simple")?;
        assert_eq!(
            refused.err().map(|error| error.code()),
            Some(ManifestErrorCode::ReservedRoute),
            "{root}"
        );
    }

    let host = Host::new(&manifest("simple"), "sample/simple")?;
    let mut registry = ModuleRegistry::new(["simple".to_owned()].into());
    let conflict = registry.register(&host.module, "simple", &host.authority);
    assert_eq!(
        conflict.err().map(|error| error.code()),
        Some(ExecutionErrorCode::RootConflict)
    );
    let mut registry = ModuleRegistry::new(roots);
    let undeclared = registry.register(&host.module, "other", &host.authority);
    assert_eq!(
        undeclared.err().map(|error| error.code()),
        Some(ExecutionErrorCode::RootUndeclared)
    );
    registry.register(&host.module, "simple", &host.authority)?;
    let duplicate = registry.register(&host.module, "simple", &host.authority);
    assert_eq!(
        duplicate.err().map(|error| error.code()),
        Some(ExecutionErrorCode::RootConflict)
    );
    Ok(())
}

#[trace("FR-049-AC-1", "FR-049-AC-8", "FR-050-AC-2", "FR-052-AC-4")]
#[test]
fn help_and_completion_describe_modules_without_a_launch() -> Result {
    let host = Host::demo()?;
    for (args, expected) in [
        (
            &["--help"][..],
            &["demo", "Run commands from agent-ix/demo-tools"][..],
        ),
        (
            &["demo"],
            &["demo inspect", "Inspect a workspace", "demo export"],
        ),
        (&["demo", "--help"], &["demo inspect", "demo export"]),
        (&["help", "demo"], &["demo inspect", "demo export"]),
        (
            &["demo", "inspect", "--help"],
            &[
                "ix demo inspect",
                "WORKSPACE",
                "-f, --format",
                "-v, --verbose",
            ],
        ),
        (&["demo", "inspect", "-v", "-h"], &["ix demo inspect"]),
        (
            &["help", "demo", "inspect"],
            &["ix demo inspect", "Output format"],
        ),
        (&["demo", "export", "--help"], &["Export a workspace"]),
        (
            &["completion", "bash"],
            &["demo", "inspect", "--format", "text json"],
        ),
        (&["completion", "zsh"], &["demo", "inspect", "--format"]),
        (&["completion", "fish"], &["demo", "inspect", "format"]),
    ] {
        let finished = host.run(args);
        assert_eq!(finished.exit, ExitCode::SUCCESS, "{args:?}: {finished:?}");
        for part in expected {
            assert!(
                finished.stdout.contains(part),
                "{args:?} lacks {part}: {finished:?}"
            );
        }
        if args.first() != Some(&"completion") && args != ["--help"] {
            // The host parses its own options only before the module root.
            assert!(
                !finished.stdout.contains("--config-root"),
                "{args:?}: {finished:?}"
            );
        }
    }
    host.run(&["demo", "unknown"]).failed(
        ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND,
        "command_not_found",
        None,
    );
    assert_eq!(host.authority.launches.get(), 0);
    Ok(())
}

/// A module whose authority records make it ineligible.
struct Ineligible;

impl Providers for Ineligible {
    fn modules(&self) -> ModuleRegistry<'_> {
        let mut registry = ModuleRegistry::new(routes::reserved_roots());
        assert!(
            registry
                .register_ineligible("demo", BrokerFailure::TrustDenied)
                .is_ok()
        );
        registry.mark_unavailable(BrokerFailure::StorageUnavailable);
        registry
    }
}

#[trace("FR-049-AC-8")]
#[test]
fn ineligible_roots_report_their_reason_only_when_invoked() {
    let run = |args: &[&str]| {
        let args = ["ix", "--diagnostics-format=json"]
            .iter()
            .chain(args)
            .map(OsString::from)
            .collect::<Vec<_>>();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let exit = crate::execute(
            &args,
            &Ineligible,
            &mut stdout,
            &mut stderr,
            &Terminal::piped(),
        );
        Finished {
            exit,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            elapsed: Duration::ZERO,
        }
    };
    run(&["demo", "inspect"]).failed(Outcome::Refused, "trust_denied", None);
    run(&["flow"]).failed(Outcome::Internal, "storage_unavailable", None);
    for args in [&["--help"][..], &["completion", "bash"]] {
        let finished = run(args);
        assert_eq!(finished.exit, ExitCode::SUCCESS);
        assert!(!finished.stdout.contains("demo"), "{finished:?}");
    }
}

#[trace("FR-088-AC-5")]
#[test]
fn an_installed_module_command_selects_the_module_identifier() -> Result {
    let host = Host::demo()?;
    let command = routes::command();
    let matches = command
        .clone()
        .try_get_matches_from(["ix", "demo", "inspect", "ok"])?;
    let registry = host.modules();
    let selected = crate::dispatch::select(&command, &matches, || &registry)
        .map_err(|_| "the module command was not selected")?;
    assert_eq!(
        selected.telemetry_operation(),
        Some(ix_telemetry::Operation::ModuleCommand)
    );
    Ok(())
}

#[trace("FR-049-AC-10", "FR-047-AC-8", "FR-052-AC-4")]
#[test]
fn completed_reports_map_to_the_exact_payload_and_outcome() -> Result {
    let host = Host::demo()?;
    host.run(&["demo", "inspect", "ok", "--format", "yaml", "-v"])
        .succeeded("{\"exact\": 1.50, \"large\": 12345678901234567890123}\n");
    let partial = host.run(&["demo", "inspect", "partial"]);
    assert_eq!(partial.exit, Outcome::Partial.into(), "{partial:?}");
    assert_eq!(partial.stdout, "null\n");
    for (scenario, outcome, kind) in [
        ("refused", Outcome::Refused, "module_refused"),
        ("invalid", Outcome::Invalid, "module_invalid"),
        ("internal", Outcome::Internal, "module_failed"),
    ] {
        let finished = host.run(&["demo", "inspect", scenario]);
        finished.failed(outcome, kind, None);
        assert!(finished.stderr.contains(&format!("fixture {scenario}")));
        assert!(!finished.stderr.contains('\u{1b}'), "{finished:?}");
    }
    Ok(())
}

#[trace("FR-049-AC-10", "FR-047-AC-8")]
#[test]
fn progress_and_diagnostics_stream_before_the_child_completes() -> Result {
    let host = Host::demo()?;
    let gate = host.scratch("gate");
    // The child completes only after the host has shown both events.
    let finished = host.run_with(
        &["demo", "inspect", &scenario_with("gate", &gate)],
        |bytes| {
            if String::from_utf8_lossy(bytes).contains("gate is closed") {
                assert!(fs::write(&gate, []).is_ok());
            }
        },
    );
    finished.succeeded("\"open\"\n");
    let progress = finished
        .stderr
        .find("demo inspect: waiting for the gate running");
    let diagnostic = finished.stderr.find("gate is closed");
    assert!(progress.is_some() && progress < diagnostic, "{finished:?}");
    Ok(())
}

#[trace("FR-049-AC-9", "FR-052-AC-4")]
#[test]
fn both_child_modes_receive_only_the_allowlisted_environment() -> Result {
    // Cargo sets this variable for the test process.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let host = Host::demo()?;
    let finished = host.run(&["--config-root=fixture-root", "demo", "inspect", "echo"]);
    let report: Value = serde_json::from_str(&finished.stdout)?;
    let structured = report
        .get("environment")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();

    let file = host.scratch("record");
    let finished = host.run(&[
        "--config-root=fixture-root",
        "demo",
        "export",
        "record",
        &file.to_string_lossy(),
    ]);
    assert_eq!(finished.exit, ExitCode::SUCCESS, "{finished:?}");
    let passthrough = String::from_utf8(fs::read(&file)?)?;
    let passthrough = passthrough
        .trim_start_matches('\n')
        .split_terminator('\0')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for names in [structured, passthrough] {
        assert!(
            names.iter().any(|name| name == "IX_CONFIG_ROOT"),
            "{names:?}"
        );
        assert!(names.iter().any(|name| name == "PATH"), "{names:?}");
        assert!(
            !names.iter().any(|name| name.starts_with("CARGO")),
            "{names:?}"
        );
    }
    Ok(())
}

#[trace("FR-049-AC-5", "FR-049-AC-15", "FR-047-AC-8", "FR-052-AC-4")]
#[test]
fn passthrough_preserves_native_arguments_and_child_status() -> Result {
    let manifest = fs::read_to_string(contract_fixtures()?.join("minimal/ix-module.toml"))?;
    let host = Host::new(&manifest, "sample/simple")?;
    let file = host.scratch("record");
    let args = [
        "simple".into(),
        "record".into(),
        file.clone().into_os_string(),
        OsString::from_vec(vec![b' ', b'-', 0xff]),
        "--unknown=$HOME".into(),
        "--help".into(),
        OsString::new(),
        "--".into(),
        "--diagnostics-format=human".into(),
    ];
    let finished = host.run_native(&args, |_| {});
    assert_eq!(finished.exit, ExitCode::SUCCESS, "{finished:?}");
    let recorded = fs::read(&file)?;
    let recorded = recorded.split(|byte| *byte == b'\n').next();
    let expected = args
        .iter()
        .skip(3)
        .flat_map(|arg| arg.as_encoded_bytes().iter().copied().chain([0]))
        .collect::<Vec<_>>();
    assert_eq!(recorded, Some(expected.as_slice()));

    for (args, expected) in [
        (&["simple", "exit", "9"][..], 9),
        (&["simple", "abort"], 134),
    ] {
        let finished = host.run(args);
        assert_eq!(finished.exit, ExitCode::from(expected), "{finished:?}");
        assert_eq!(finished.stderr, "");
    }
    host.run(&["simple", "exit", "5"])
        .failed(Outcome::Internal, "provider_failed", None);
    Ok(())
}

#[trace("FR-049-AC-2", "FR-049-AC-15")]
#[test]
fn malformed_declared_arguments_are_invalid_before_launch() -> Result {
    let host = Host::demo()?;
    for args in [
        &["demo", "inspect"][..],
        &["demo", "inspect", "ok", "--unknown"],
        &["demo", "inspect", "ok", "extra"],
        &["demo", "inspect", "ok", "--format"],
        &["demo", "inspect", "ok", "-v", "-v"],
        &["demo", "--unknown"],
    ] {
        host.run(args)
            .failed(Outcome::Invalid, "invalid_invocation", None);
    }
    let native = [
        "demo".into(),
        "inspect".into(),
        OsString::from_vec(vec![0xff]),
    ];
    host.run_native(&native, |_| {})
        .failed(Outcome::Invalid, "invalid_invocation", None);
    host.run(&["demo", "inspect", &"x".repeat(70_000)]).failed(
        Outcome::Invalid,
        "invalid_invocation",
        None,
    );
    assert_eq!(host.authority.launches.get(), 0);
    Ok(())
}

#[trace("FR-049-AC-4", "FR-049-AC-13", "FR-064-AC-5")]
#[test]
fn refused_and_mismatched_launches_start_no_process() -> Result {
    let mut host = Host::demo()?;
    let file = host.scratch("pid");
    for (reason, outcome, kind) in [
        (BrokerFailure::TrustDenied, Outcome::Refused, "trust_denied"),
        (
            BrokerFailure::ActivationStale,
            Outcome::Refused,
            "activation_stale",
        ),
        (
            BrokerFailure::PublicationUncertain,
            Outcome::Internal,
            "publication_uncertain",
        ),
    ] {
        host.authority.refusal.set(Some(reason));
        host.inspect("pid", &file).failed(outcome, kind, None);
        host.run(&["demo", "export", "record", &file.to_string_lossy()])
            .failed(outcome, kind, None);
    }
    host.authority.refusal.set(None);

    let other = tempfile::tempdir()?;
    host.authority.artifact = other.path().to_owned();
    host.inspect("pid", &file)
        .failed(Outcome::Internal, "artifact_mismatch", None);
    assert!(!file.exists());

    host.authority.artifact = host.artifact.path().to_owned();
    fs::remove_file(host.artifact.path().join("bin/demo"))?;
    host.inspect("pid", &file)
        .failed(Outcome::Internal, "provider_failed", Some("spawn"));
    assert!(!file.exists());
    Ok(())
}

#[trace("FR-049-AC-13")]
#[test]
fn artifact_pin_outlives_the_child() -> Result {
    let mut host = Host::demo()?;
    let file = host.scratch("pid");
    let dropped = Rc::new(Cell::new(0));
    host.authority.unpinned = {
        let (file, dropped) = (file.clone(), Rc::clone(&dropped));
        Rc::new(move || {
            assert!(assert_stopped(&file).is_ok());
            dropped.set(dropped.get() + 1);
        })
    };
    host.inspect("pid", &file).succeeded("{}\n");
    assert_eq!(dropped.get(), 1);
    Ok(())
}

#[trace("FR-049-AC-11", "FR-047-AC-8", "FR-050-AC-4")]
#[test]
fn invalid_frames_and_exits_withhold_the_report() -> Result {
    let host = Host::demo()?;
    for (scenario, reason) in [
        ("premature", "unexpected_message"),
        ("malformed", "malformed_frame"),
        ("oversized", "frame_too_large"),
        ("unclean", "unclean_exit"),
        ("unfinished", "missing_terminal"),
    ] {
        let finished = host.run(&["demo", "inspect", scenario]);
        finished.failed(Outcome::Internal, "protocol_error", Some(reason));
        assert!(finished.elapsed < Duration::from_secs(4), "{finished:?}");
    }
    Ok(())
}

#[trace("FR-049-AC-11", "FR-047-AC-8")]
#[test]
fn missed_deadlines_stop_the_child_and_its_descendants() -> Result {
    let limits = Duration::from_secs(5)..Duration::from_secs(9);
    thread::scope(|scope| {
        let cases = [
            ("silent", "ready_timeout"),
            ("hang", "completion_timeout"),
            ("descendant", "completion_timeout"),
        ]
        .map(|(scenario, reason)| {
            let limits = &limits;
            scope.spawn(move || {
                let run = || -> Result {
                    let host = Host::demo()?;
                    let file = host.scratch("pid");
                    let finished = host.inspect(scenario, &file);
                    finished.failed(Outcome::Internal, "protocol_error", Some(reason));
                    assert!(limits.contains(&finished.elapsed), "{finished:?}");
                    if scenario != "silent" {
                        assert_stopped(&file)?;
                    }
                    Ok(())
                };
                run().map_err(|error| format!("{scenario}: {error}"))
            })
        });
        for case in cases {
            case.join().map_err(|_| "a deadline case failed")??;
        }
        Ok(())
    })
}

#[trace("FR-049-AC-11")]
#[test]
fn stderr_beyond_the_limit_is_drained_and_reported() -> Result {
    let finished = Host::demo()?.run(&["demo", "inspect", "noisy"]);
    finished.succeeded("{}\n");
    let records = finished.records();
    assert_eq!(
        records.first().and_then(|record| text(record, "message")),
        Some("first line")
    );
    assert_eq!(
        records.last().and_then(|record| text(record, "reason")),
        Some("truncated")
    );
    assert!(finished.stderr.len() < 70_000, "{}", finished.stderr.len());
    Ok(())
}

/// Send `signal` when the module reports that it is ready.
fn interrupt(pending: &AtomicUsize, signal: usize) -> impl FnMut(&[u8]) {
    move |bytes| {
        if String::from_utf8_lossy(bytes).contains("ready to cancel running") {
            pending.store(signal, Ordering::SeqCst);
        }
    }
}

#[trace("FR-049-AC-12", "FR-047-AC-8", "FR-052-AC-4")]
#[test]
fn cancellation_sends_the_frame_then_stops_the_tree() -> Result {
    let host = Host::demo()?;
    let pending = host.pending.clone().unwrap_or_default();
    let file = host.scratch("cancel");
    let finished = host.run_with(
        &["demo", "inspect", &scenario_with("cancel", &file)],
        interrupt(&pending, INTERRUPT),
    );
    finished.failed(ExitCode::from(130), "operation_cancelled", None);
    assert_eq!(fs::read_to_string(&file)?, "cancelled");

    let file = host.scratch("ignore");
    let finished = host.run_with(
        &["demo", "inspect", &scenario_with("ignore", &file)],
        interrupt(&pending, TERMINATE),
    );
    finished.failed(ExitCode::from(143), "operation_cancelled", None);
    let grace = Duration::from_secs(1)..Duration::from_secs(4);
    assert!(grace.contains(&finished.elapsed), "{finished:?}");
    assert_stopped(&file)
}

#[trace("FR-049-AC-12")]
#[test]
fn a_signal_sent_to_the_host_cancels_the_exchange() -> Result {
    let mut host = Host::demo()?;
    host.pending = None;
    host.run(&["demo", "inspect", "signal-parent"]).failed(
        ExitCode::from(143),
        "operation_cancelled",
        None,
    );
    Ok(())
}

#[trace("FR-049-AC-12", "FR-049-AC-5")]
#[test]
fn passthrough_children_receive_signals_and_decide_the_status() -> Result {
    for (scope, signal, scenario, expected) in [
        (ChildScope::Owned, INTERRUPT, "ignore-signal", 130),
        (ChildScope::Owned, TERMINATE, "await-signal", 7),
        (ChildScope::Shared, TERMINATE, "await-signal", 7),
        (ChildScope::Shared, TERMINATE, "ignore-signal", 137),
    ] {
        let mut host = Host::demo()?;
        host.scope = scope;
        let pending = host.pending.clone().unwrap_or_default();
        let file = host.scratch("ready");
        let finished = thread::scope(|threads| {
            threads.spawn(|| {
                wait_until(|| file.exists());
                pending.store(signal, Ordering::SeqCst);
            });
            host_run(&host, scenario, &file)
        });
        assert_eq!(
            finished.exit,
            ExitCode::from(expected),
            "{scope:?} {scenario}: {finished:?}"
        );
        assert_eq!(finished.stderr, "");
        assert_stopped(&file)?;
    }
    Ok(())
}

fn host_run(host: &Host, scenario: &str, file: &Path) -> Finished {
    host.run(&["demo", "export", scenario, &file.to_string_lossy()])
}

fn brokered(host: &mut Host, release: Option<Arc<AtomicBool>>) -> Result {
    host.catalog = Some(Catalog {
        operation: lookup(1)?,
        credentials: Cell::new(0),
        release,
        finished: None,
    });
    Ok(())
}

fn credentials(host: &Host) -> usize {
    host.catalog
        .as_ref()
        .map_or(0, |catalog| catalog.credentials.get())
}

#[trace("FR-049-AC-14", "FR-047-AC-9", "FR-052-AC-6", "FR-064-AC-6")]
#[test]
fn a_revoked_grant_denies_the_next_request_of_a_running_child() -> Result {
    let mut host = Host::demo()?;
    brokered(&mut host, None)?;
    host.authority.grant = RefCell::new(Some(grant(AUDIENCE)?));
    host.run(&["demo", "inspect", "broker"])
        .succeeded("[{\"name\":\"alpha\",\"size\":3},{\"name\":\"alpha\",\"size\":3}]\n");
    assert_eq!(credentials(&host), 2);

    brokered(&mut host, None)?;
    host.authority.revoke_after_use = true;
    host.run(&["demo", "inspect", "broker"])
        .succeeded("[{\"name\":\"alpha\",\"size\":3},\"capability_denied\"]\n");
    assert_eq!(credentials(&host), 1);
    Ok(())
}

#[trace("FR-049-AC-14", "FR-047-AC-9")]
#[test]
fn unauthorized_requests_never_look_up_a_credential() -> Result {
    let mut host = Host::demo()?;
    let approved = grant(AUDIENCE)?;
    for (scenario, granted, denial) in [
        ("broker-parameters", None, "capability_denied"),
        ("broker-other", Some(approved.clone()), "capability_denied"),
        (
            "broker-version",
            Some(approved.clone()),
            "capability_denied",
        ),
        (
            "broker-version",
            Some(OperationGrant {
                operation: lookup(2)?,
                ..approved.clone()
            }),
            "provider_unavailable",
        ),
        (
            "broker-parameters",
            Some(grant("https://other.example")?),
            "capability_denied",
        ),
        ("broker-parameters", Some(approved), "invalid_parameters"),
    ] {
        brokered(&mut host, None)?;
        host.authority.grant = RefCell::new(granted);
        host.run(&["demo", "inspect", scenario])
            .succeeded(&format!("\"{denial}\"\n"));
        assert_eq!(credentials(&host), 0, "{scenario}");
    }
    Ok(())
}

#[trace("FR-049-AC-14")]
#[test]
fn supervision_continues_while_an_operation_runs() -> Result {
    let mut host = Host::demo()?;
    let release = Arc::new(AtomicBool::new(false));
    brokered(&mut host, Some(Arc::clone(&release)))?;
    host.authority.grant = RefCell::new(Some(grant(AUDIENCE)?));
    // The operation completes only after the host has shown later progress.
    let finished = host.run_with(&["demo", "inspect", "broker-concurrent"], |bytes| {
        if String::from_utf8_lossy(bytes).contains("still supervised") {
            release.store(true, Ordering::SeqCst);
        }
    });
    finished.succeeded("{\"name\":\"alpha\",\"size\":3}\n");
    assert!(finished.elapsed < Duration::from_secs(5), "{finished:?}");
    Ok(())
}

#[trace("FR-050-AC-3")]
#[test]
fn the_locked_graph_uses_only_public_git_sources() -> Result {
    let lock = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"))?;
    let mut contract = None;
    for source in lock
        .lines()
        .filter_map(|line| line.strip_prefix("source = \""))
    {
        if source.starts_with("registry+https://github.com/rust-lang/crates.io-index") {
            continue;
        }
        let public = ["ix-cli-kit", "ix-module", "ix-trace-rs"]
            .iter()
            .any(|name| source.starts_with(&format!("git+https://github.com/agent-ix/{name}?")));
        assert!(public, "{source}");
        if source.contains("/ix-module?") {
            contract = Some(source);
        }
    }
    assert!(contract.is_some(), "the lockfile has no ix-module revision");
    Ok(())
}

/// Texts that run `touch MARKER` if any shell evaluates them.
const HOSTILE: [&str; 9] = [
    "$(touch MARKER)",
    "`touch MARKER`",
    "x;touch MARKER;x",
    "\"; touch MARKER; \"",
    "'; touch MARKER; '",
    "x' $(touch MARKER) 'x",
    "(touch MARKER)",
    "x&touch MARKER&x",
    "’; touch MARKER; ‘",
];

/// A module whose option, positional and help texts contain [`HOSTILE`].
fn hostile_module() -> Result<Host> {
    let help = json!(HOSTILE.join(" "));
    let values = json!(HOSTILE.iter().chain(&["alphavalue"]).collect::<Vec<_>>());
    Host::new(
        &format!(
            r#"
            manifest_version = 1
            id = "sample/fixture"
            version = "1.0.0"
            [compatibility]
            host = "^1.0"
            protocols = [1]
            [[commands]]
            root = "fixture"
            [[commands.routes]]
            path = ["report"]
            help = {help}
            executable = {{ entrypoint = "bin/run", mode = "structured" }}
            arguments = [
              {{ name = "choice", kind = "positional", help = {help}, completion = {{ kind = "values", values = {values} }} }},
              {{ name = "format", kind = "option", help = {help}, completion = {{ kind = "values", values = {values} }} }},
              {{ name = "only", kind = "option", help = {help}, completion = {{ kind = "values", values = ["$(touch MARKER)"] }} }},
            ]
            "#
        ),
        "sample/fixture",
    )
}

#[trace("FR-049-AC-16")]
#[test]
fn completion_scripts_hold_only_inert_values_and_help_keeps_the_rest() -> Result {
    let host = hostile_module()?;
    for shell in ["bash", "zsh", "fish"] {
        let script = host.run(&["completion", shell]);
        assert_eq!(script.exit, ExitCode::SUCCESS, "{script:?}");
        assert!(script.stdout.contains("alphavalue"), "{shell}");
    }
    let bash = host.run(&["completion", "bash"]).stdout;
    assert!(!bash.contains("MARKER"), "{bash}");
    // PowerShell reads each typographic quotation mark as an apostrophe.
    let powershell = host.run(&["completion", "powershell"]).stdout;
    assert!(!powershell.contains(['‘', '’']), "{powershell}");

    let help = host.run(&["fixture", "report", "--help"]).stdout;
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for value in HOSTILE {
        assert!(help.contains(value), "{value} is not in {help}");
        let finished = host.run(&["fixture", "report", value, "--format", value]);
        assert_eq!(finished.exit, ExitCode::SUCCESS, "{finished:?}");
        let report: Value = serde_json::from_str(&finished.stdout)?;
        assert_eq!(
            report.pointer("/invocation/argv"),
            Some(&json!([value, "--format", value]))
        );
    }
    Ok(())
}

/// Load a completion script, complete one word and return the shell's output.
fn complete_in(shell: &str, script: &Path, line: &str, directory: &Path) -> Result<String> {
    let mut command = Command::new(shell);
    command.current_dir(directory);
    match shell {
        "bash" => command.args([
            "--noprofile",
            "--norc",
            "-c",
            r#"source "$1"; read -r -a COMP_WORDS <<< "$2"; COMP_CWORD=${#COMP_WORDS[@]}
               _ix ix "" "${COMP_WORDS[COMP_CWORD-1]}"; printf '%s\n' "${COMPREPLY[@]}""#,
            "bash",
        ]),
        "fish" => command.args([
            "--no-config",
            "-c",
            r#"source $argv[1]; complete -C "$argv[2] ""#,
        ]),
        _ => return complete_in_zsh(command, script, line),
    };
    let output = command.arg(script).arg(line).output()?;
    assert!(output.status.success(), "{shell}: {output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

/// Zsh completes only from its line editor, which needs a terminal.
fn complete_in_zsh(mut command: Command, script: &Path, line: &str) -> Result<String> {
    let pair = openpty(None, None)?;
    let slave = fs::File::from(pair.slave);
    let mut master = fs::File::from(pair.master);
    let mut child = Running(
        command
            .args(["-f", "-i"])
            .env("TERM", "dumb")
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave)
            .spawn()?,
    );
    let mut screen = String::new();
    writeln!(
        master,
        "unset zle_bracketed_paste; autoload -U compinit; compinit -u -D; source '{}'; print 'loa'ded",
        script.display()
    )?;
    read_screen(&mut master, &mut screen, "loaded")?;
    screen.clear();
    write!(master, "{line} \t")?;
    read_screen(&mut master, &mut screen, "alphavalue")?;
    child.0.kill()?;
    Ok(screen)
}

fn read_screen(terminal: &mut fs::File, screen: &mut String, expected: &str) -> Result {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !screen.contains(expected) {
        if Instant::now() > deadline {
            return Err(format!("no {expected:?} on the screen: {screen:?}").into());
        }
        let mut ready = [PollFd::new(terminal.as_fd(), PollFlags::POLLIN)];
        if poll(&mut ready, PollTimeout::from(100_u8))? > 0 {
            let mut buffer = [0; 4096];
            let read = io::Read::read(terminal, &mut buffer)?;
            screen.push_str(&String::from_utf8_lossy(
                buffer.get(..read).unwrap_or_default(),
            ));
        }
    }
    Ok(())
}

#[trace("FR-049-AC-16")]
#[test]
fn completing_a_hostile_module_runs_nothing_in_an_installed_shell() -> Result {
    let host = hostile_module()?;
    for shell in ["bash", "zsh", "fish"] {
        if Command::new(shell).arg("--version").output().is_err() {
            assert_ne!(shell, "bash", "this test needs Bash");
            println!("{shell} is not installed");
            continue;
        }
        let script = host.scratch(shell);
        fs::write(&script, host.run(&["completion", shell]).stdout)?;
        let lines = ["ix fixture report --format", "ix fixture report"];
        // The Fish script never suggests values for a positional argument.
        let offered = if shell == "fish" { 1 } else { lines.len() };
        for line in lines.into_iter().take(offered) {
            let directory = tempfile::tempdir_in(host.scratch.path())?;
            let completed = complete_in(shell, &script, line, directory.path())
                .map_err(|error| format!("{shell}: {error}"))?;
            assert!(
                completed.contains("alphavalue"),
                "{shell} {line}: {completed}"
            );
            assert_eq!(fs::read_dir(directory.path())?.count(), 0, "{shell} {line}");
        }
    }
    assert_eq!(host.authority.launches.get(), 0);
    Ok(())
}

#[trace("FR-049-AC-11")]
#[test]
fn a_crash_without_a_report_always_has_the_same_reason() -> Result {
    let host = Host::demo()?;
    for _ in 0..60 {
        host.run(&["demo", "inspect", "crash"]).failed(
            Outcome::Internal,
            "protocol_error",
            Some("unclean_exit"),
        );
    }
    Ok(())
}

/// The assembled host in its own process, with the production supervision.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    /// Run `ix <args>`, optionally from a new session with this controlling terminal.
    fn host(workspace: &Path, args: &[&str], session: Option<&Path>) -> Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["--exact", "module_tests::host_process", "--ignored"])
            .env(DRIVER_WORKSPACE, workspace)
            .env(DRIVER_ARGS, serde_json::to_string(args)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        if let Some(terminal) = session {
            command.env(DRIVER_SESSION, terminal);
        }
        Ok(command)
    }

    fn signal(&self, signal: Signal) -> Result {
        kill(Pid::from_raw(self.0.id().try_into()?), signal)?;
        Ok(())
    }

    fn wait(&mut self) -> Result<ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err("the host did not end".into())
    }
}

#[test]
#[ignore = "started by the tests that need a separate host process"]
fn host_process() -> Result {
    let Ok(args) = std::env::var(DRIVER_ARGS) else {
        return Ok(());
    };
    let mut terminal = None;
    if let Some(path) = std::env::var_os(DRIVER_SESSION) {
        setsid()?;
        if !path.is_empty() {
            // The first terminal that a session leader opens controls its session.
            terminal = Some(fs::File::options().read(true).write(true).open(path)?);
        }
    }
    let args = std::iter::once("ix".to_owned())
        .chain(serde_json::from_str::<Vec<String>>(&args)?)
        .map(OsString::from)
        .collect::<Vec<_>>();
    let mut host = Host::demo()?;
    host.pending = None;
    fs::write(host_group(&workspace()?), getpgrp().to_string())?;
    let exit = crate::execute(
        &args,
        &host,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
        &Terminal::piped(),
    );
    drop((host, terminal));
    let code = (0..=u8::MAX).find(|code| ExitCode::from(*code) == exit);
    std::process::exit(code.map_or(255, i32::from))
}

fn host_group(workspace: &Path) -> PathBuf {
    workspace.join("host-group")
}

#[trace("FR-049-AC-18", "FR-049-AC-12")]
#[test]
fn one_signal_ends_a_host_that_is_blocked_on_its_output() -> Result {
    let workspace = tempfile::tempdir_in(workspace()?)?;
    let file = workspace.path().join("pid");
    // Nothing reads this pipe, so the host blocks once the module has filled it.
    let (_reader, writer) = io::pipe()?;
    let scenario = scenario_with("flood", &file);
    let mut host = Running(
        Running::host(workspace.path(), &["demo", "inspect", &scenario], None)?
            .stderr(writer.try_clone()?)
            .spawn()?,
    );
    wait_until(|| {
        let mut capacity = [PollFd::new(writer.as_fd(), PollFlags::POLLOUT)];
        file.exists() && poll(&mut capacity, PollTimeout::ZERO) == Ok(0)
    });
    host.signal(Signal::SIGTERM)?;
    let started = Instant::now();
    let status = host.wait()?;
    assert_eq!(status.signal(), Some(15), "{status}");
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_stopped(&file)
}

#[trace("FR-049-AC-18")]
#[test]
fn an_inherited_ignored_hangup_does_not_cancel_the_exchange() -> Result {
    let workspace = tempfile::tempdir_in(workspace()?)?;
    let gate = workspace.path().join("gate");
    let log = workspace.path().join("log");
    let scenario = scenario_with("gate", &gate);
    let host = Running::host(workspace.path(), &["demo", "inspect", &scenario], None)?;
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", r#"trap "" HUP; exec "$0" "$@""#])
        .arg(host.get_program())
        .args(host.get_args())
        .envs(
            host.get_envs()
                .filter_map(|(name, value)| Some((name, value?))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log)?);
    let mut host = Running(command.spawn()?);
    wait_until(|| fs::read_to_string(&log).is_ok_and(|log| log.contains("gate is closed")));
    host.signal(Signal::SIGHUP)?;
    thread::sleep(Duration::from_millis(300));
    assert!(
        host.0.try_wait()?.is_none(),
        "{}",
        fs::read_to_string(&log)?
    );
    fs::write(&gate, [])?;
    let status = host.wait()?;
    assert!(status.success(), "{status}: {}", fs::read_to_string(&log)?);
    Ok(())
}

#[trace("FR-049-AC-17", "FR-049-AC-12")]
#[test]
fn the_controlling_terminal_decides_how_a_passthrough_child_is_signalled() -> Result {
    let pair = openpty(None, None)?;
    let terminal = ttyname(&pair.slave)?;
    // An unread echo would delay the exit of a process that closes this terminal.
    let mut quiet = tcgetattr(&pair.slave)?;
    quiet.local_flags -= LocalFlags::ECHO;
    tcsetattr(&pair.slave, SetArg::TCSANOW, &quiet)?;
    let mut keyboard = fs::File::from(pair.master);
    for controlled in [true, false] {
        let workspace = tempfile::tempdir_in(workspace()?)?;
        let file = workspace.path().join("group");
        let session = if controlled {
            terminal.as_path()
        } else {
            Path::new("")
        };
        let args = ["demo", "export", "count-signals", &file.to_string_lossy()];
        let mut host = Running(
            Running::host(workspace.path(), &args, Some(session))?
                .stderr(Stdio::null())
                .spawn()?,
        );
        wait_until(|| file.exists());
        let shared =
            fs::read_to_string(&file)? == fs::read_to_string(host_group(workspace.path()))?;
        assert_eq!(shared, controlled);

        if controlled {
            keyboard.write_all(b"\x03")?;
        } else {
            host.signal(Signal::SIGINT)?;
        }
        let interrupted = file.with_extension("interrupted");
        wait_until(|| interrupted.exists());
        // A second delivery would follow within one supervision interval.
        thread::sleep(Duration::from_millis(200));
        host.signal(Signal::SIGTERM)?;
        let status = host.wait()?;
        // The child reports the interrupts it counted before the termination.
        assert_eq!(
            status.code(),
            Some(41),
            "controlled: {controlled}, {status}"
        );
    }
    Ok(())
}

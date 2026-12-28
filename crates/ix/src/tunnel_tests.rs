// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel routes over the disposable cluster fixture.

#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cluster::{CommandRequest, Executor, Power, Program};
use ix_config::{ConfigRoots, ConfigStore, LOCAL};
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Keyring, Presence, SecretValue,
    SecretsError, SecretsErrorCode, Session, SystemKeyring,
};
use ix_trace_rs::trace;
use ix_tunnel::{Authority as _, ChartOrigin, ConnectorChart, Error, ErrorCode, InstalledRelease};
use tempfile::TempDir;

use super::{AutoStart, ConnectorReleaseRemover, HostError, Operation, Request, SetupInput, Vault};
use crate::dispatch::{BuiltinRoute, InvocationOutput, Providers};
use crate::events::AppEvents;
use crate::terminal::Terminal;

#[path = "../../ix-tunnel/tests/support/mod.rs"]
mod support;

use support::{Fixture, Profile, REGISTRY_SENTINEL, Release, RolloutState, TOKEN_SENTINEL};

#[path = "tunnel_fr212_tests.rs"]
mod fr212;

type TestResult = Result<(), Box<dyn std::error::Error>>;
/// Token and registry credential of a start.
type Found = (String, Option<String>);
type Env = BTreeMap<&'static str, &'static str>;

/// An isolated keyring that records its accesses.
#[derive(Default)]
struct MemoryKeyring {
    values: RefCell<BTreeMap<String, String>>,
    refuse_writes: Cell<bool>,
    reads: Cell<usize>,
}

impl MemoryKeyring {
    fn with(id: &str, value: &str) -> Self {
        let keyring = Self::default();
        keyring
            .values
            .borrow_mut()
            .insert(id.to_owned(), value.to_owned());
        keyring
    }
}

fn name(address: &CredentialAddress) -> String {
    match address {
        CredentialAddress::Legacy(id) => id.as_str().to_owned(),
        CredentialAddress::Catalog(_) => "catalog".to_owned(),
        CredentialAddress::Module(_) => "module".to_owned(),
    }
}

impl Keyring for &MemoryKeyring {
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }

    fn get(&self, address: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.reads.set(self.reads.get() + 1);
        let values = self.values.borrow();
        Ok(values.get(&name(address)).cloned().map(SecretValue::new))
    }

    fn status(&self, address: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(if self.values.borrow().contains_key(&name(address)) {
            Presence::Present
        } else {
            Presence::Absent
        })
    }

    fn set(&self, address: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError> {
        if self.refuse_writes.get() {
            return Err(SecretsErrorCode::KeyringLocked.into());
        }
        let value = value.expose_secret().to_owned();
        self.values.borrow_mut().insert(name(address), value);
        Ok(())
    }

    fn delete(&self, _address: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        Err(SecretsErrorCode::KeyringUnavailable.into())
    }
}

/// Scripted operator that counts its prompts.
struct Operator {
    token: Option<&'static str>,
    domain: Option<&'static str>,
    prompts: usize,
}

impl Operator {
    const fn new(token: Option<&'static str>, domain: Option<&'static str>) -> Self {
        Self {
            token,
            domain,
            prompts: 0,
        }
    }
}

impl SetupInput for Operator {
    fn token(&mut self) -> Result<SecretValue, HostError> {
        self.prompts += 1;
        self.token
            .map(SecretValue::new)
            .ok_or_else(super::cancelled)
    }

    fn domain(&mut self, _current: &str) -> Result<String, HostError> {
        self.prompts += 1;
        self.domain.map(str::to_owned).ok_or_else(super::cancelled)
    }
}

const TOKEN_ID: &str = "local.cloudflare-tunnel-token";

struct Setup {
    root: TempDir,
    keyring: MemoryKeyring,
    env: Env,
}

impl Setup {
    fn new(keyring: MemoryKeyring, env: Env) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            root: TempDir::new()?,
            keyring,
            env,
        })
    }

    fn roots(&self) -> Result<ConfigRoots, Box<dyn std::error::Error>> {
        let user = self.root.path().join("ix");
        Ok(ConfigRoots::resolve(
            self.root.path(),
            Some(user.as_os_str()),
            true,
            &|_: &str| None,
        )?)
    }

    fn domain(&self) -> Result<String, Box<dyn std::error::Error>> {
        let namespaces = [LOCAL];
        let store = ConfigStore::new(self.roots()?, &namespaces)?;
        let snapshot = store.snapshot("local", &|_: &str| None, &[])?;
        let domain = snapshot
            .get("tunnel.baseDomain")
            .and_then(|value| value.as_str());
        Ok(domain.ok_or("no tunnel domain")?.to_owned())
    }

    /// Resolve the start credentials and return the token and registry values.
    fn start(
        &self,
        origin: ChartOrigin,
        operator: Option<&mut Operator>,
    ) -> Result<Result<Found, HostError>, Box<dyn std::error::Error>> {
        let env = |name: &str| self.env.get(name).map(OsString::from);
        let session = Session::new(
            BackendMode::Keyring,
            &self.keyring,
            AgeStores::new(self.root.path().join("ix"), None),
            env,
        );
        let vault = Vault {
            session: &session,
            registry_override: &|| Ok(None),
        };
        let namespaces = [LOCAL];
        let store = ConfigStore::new(self.roots()?, &namespaces)?;
        let operator = operator.map(|operator| operator as &mut dyn SetupInput);
        Ok(vault
            .start_credentials(&chart(origin), &store, operator)
            .map(|found| {
                (
                    found.token.expose_secret().to_owned(),
                    found.registry.map(|value| value.expose_secret().to_owned()),
                )
            }))
    }
}

fn chart(origin: ChartOrigin) -> ConnectorChart {
    ConnectorChart {
        chart: support::CONNECTOR_CHART.to_owned(),
        origin,
        secret_name_value: "tunnelTokenSecret.name".to_owned(),
        secret_key_value: "tunnelTokenSecret.key".to_owned(),
        hosts_value: "routing.hosts".to_owned(),
    }
}

fn local() -> ChartOrigin {
    ChartOrigin::Local("/fixture".into())
}

fn message<T>(result: Result<T, HostError>) -> String {
    result
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default()
}

#[test]
#[trace("FR-122-AC-1", "FR-055-AC-4")]
fn environment_wins_and_missing_credentials_refuse_silently() -> TestResult {
    let keyring = || MemoryKeyring::with(TOKEN_ID, "stored-token");
    let env = Env::from([
        ("IX_CF_TUNNEL_TOKEN", "env-token"),
        ("IX_GHCR_TOKEN", "env-registry"),
    ]);
    let setup = Setup::new(keyring(), env)?;
    let found = setup.start(ChartOrigin::Registry, None)??;
    assert_eq!(found, ("env-token".into(), Some("env-registry".into())));
    assert_eq!(setup.keyring.reads.get(), 0);

    let setup = Setup::new(keyring(), Env::from([("IX_CF_TUNNEL_TOKEN", "")]))?;
    assert_eq!(setup.start(local(), None)??, ("stored-token".into(), None));
    let missing = message(setup.start(ChartOrigin::Registry, None)?);
    assert!(missing.contains("IX_GHCR_TOKEN"), "{missing}");
    // An interactive start with a usable token asks nothing.
    let mut operator = Operator::new(None, None);
    setup.start(local(), Some(&mut operator))??;
    assert_eq!(operator.prompts, 0);

    let setup = Setup::new(MemoryKeyring::default(), Env::new())?;
    let missing = message(setup.start(local(), None)?);
    assert!(missing.contains("IX_CF_TUNNEL_TOKEN"), "{missing}");
    assert!(!setup.root.path().join("ix").exists());
    Ok(())
}

#[test]
#[trace("FR-122-AC-2")]
fn an_unwritable_backend_or_refused_input_changes_nothing() -> TestResult {
    let root = TempDir::new()?;
    let user = root.path().join("ix");
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(user.clone(), None),
        |_: &str| None,
    );
    let vault = Vault {
        session: &session,
        registry_override: &|| Ok(None),
    };
    let namespaces = [LOCAL];
    let setup = Setup::new(MemoryKeyring::default(), Env::new())?;
    let store = ConfigStore::new(setup.roots()?, &namespaces)?;
    let mut operator = Operator::new(Some(TOKEN_SENTINEL), Some("example.dev"));
    let refused = vault.start_credentials(&chart(local()), &store, Some(&mut operator));
    let Some(HostError::Secrets { error, .. }) = refused.err() else {
        return Err("the age backend accepted the setup".into());
    };
    assert_eq!(error.code(), SecretsErrorCode::SharedAgeReadOnly);
    assert_eq!(operator.prompts, 0);
    assert!(!user.exists());

    for (token, domain) in [
        (None, None),
        (Some(TOKEN_SENTINEL), None),
        (Some(TOKEN_SENTINEL), Some("not a domain")),
        (Some(TOKEN_SENTINEL), Some("localhost")),
        (Some(""), Some("example.dev")),
        (Some("two words"), Some("example.dev")),
    ] {
        let mut operator = Operator::new(token, domain);
        let refused = setup.start(local(), Some(&mut operator))?;
        assert!(refused.is_err(), "{domain:?}");
        assert!(!message(refused).contains(TOKEN_SENTINEL));
        assert!(setup.keyring.values.borrow().is_empty());
        assert!(!setup.root.path().join("ix").exists());
    }
    // A missing registry credential is found before the first question.
    let mut operator = Operator::new(Some(TOKEN_SENTINEL), Some("example.dev"));
    assert!(
        setup
            .start(ChartOrigin::Registry, Some(&mut operator))?
            .is_err()
    );
    assert_eq!(operator.prompts, 0);
    Ok(())
}

#[test]
#[trace("FR-122-AC-3")]
fn first_run_stores_the_domain_then_the_token() -> TestResult {
    let setup = Setup::new(MemoryKeyring::default(), Env::new())?;
    setup.keyring.refuse_writes.set(true);
    let mut operator = Operator::new(Some(TOKEN_SENTINEL), Some("example.dev"));
    let failed = message(setup.start(local(), Some(&mut operator))?);
    assert!(
        failed.contains("example.dev is saved") && failed.contains("token is not stored"),
        "{failed}"
    );
    assert!(!failed.contains(TOKEN_SENTINEL));
    assert_eq!(setup.domain()?, "example.dev");

    setup.keyring.refuse_writes.set(false);
    // The configured domain is not asked for again.
    let mut operator = Operator::new(Some(TOKEN_SENTINEL), None);
    let (token, _) = setup.start(local(), Some(&mut operator))??;
    assert_eq!(token, TOKEN_SENTINEL);
    assert_eq!(operator.prompts, 1);
    let mut operator = Operator::new(None, None);
    let (token, _) = setup.start(local(), Some(&mut operator))??;
    assert_eq!((token.as_str(), operator.prompts), (TOKEN_SENTINEL, 0));
    Ok(())
}

/// Tunnel routes bound to the fixture cluster and a compatible provider.
struct TunnelRoutes<'a> {
    cluster: &'a Fixture,
    profile: &'a Profile,
    locks: &'a Path,
}

impl Providers for TunnelRoutes<'_> {
    fn builtin(
        &self,
        route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let ["tunnel", route] = route.0.as_slice() else {
            return Err(HostError::UnknownCommand);
        };
        let request = Request::parse(route, args)?;
        let credentials = ix_tunnel::Credentials {
            token: SecretValue::new(TOKEN_SENTINEL),
            registry: Some(SecretValue::new(REGISTRY_SENTINEL)),
        };
        let bound = self.cluster.bind(self.locks)?;
        let target = bound.deployment_context()?;
        let mut connector_removal = SyntheticConnectorRemoval {
            cluster: self.cluster,
            expected: None,
        };
        Operation {
            request: &request,
            credentials: Some(&credentials),
            cluster: &bound,
            executor: self.cluster,
            authority: self.profile,
            target: &target,
        }
        .perform(
            args,
            output,
            &mut connector_removal,
            &mut AppEvents::default(),
        )
    }
}

struct SyntheticConnectorRemoval<'a> {
    cluster: &'a Fixture,
    expected: Option<(String, String, u64, String)>,
}

impl ConnectorReleaseRemover for SyntheticConnectorRemoval<'_> {
    fn observe(&mut self, release: &InstalledRelease) -> Result<(), Error> {
        if release
            .chart
            .strip_prefix("cloudflared-")
            .is_none_or(str::is_empty)
        {
            return Err(Error::new(
                ErrorCode::Unadmitted,
                "Invalid connector chart.",
            ));
        }
        if self.expected.is_some() {
            return Err(Error::new(
                ErrorCode::Unresolved,
                "A synthetic connector revision is already pending.",
            ));
        }
        self.expected = Some((
            release.name.as_str().to_owned(),
            release.namespace.as_str().to_owned(),
            release.revision,
            release.chart.clone(),
        ));
        Ok(())
    }

    fn remove(&mut self, release: &InstalledRelease) -> Result<(), Error> {
        let expected = self.expected.take().ok_or_else(|| {
            Error::new(
                ErrorCode::Unresolved,
                "No synthetic connector observation exists.",
            )
        })?;
        if expected
            != (
                release.name.as_str().to_owned(),
                release.namespace.as_str().to_owned(),
                release.revision,
                release.chart.clone(),
            )
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "The synthetic connector release changed after observation.",
            ));
        }
        let args = [
            OsString::from("uninstall"),
            OsString::from(release.name.as_str()),
            OsString::from("--namespace"),
            OsString::from(release.namespace.as_str()),
            OsString::from("--cascade"),
            OsString::from("foreground"),
            OsString::from("--wait"),
        ];
        let result = self.cluster.execute(CommandRequest {
            program: Program::Helm,
            args: &args,
            input: &[],
            docker_host: None,
            kubeconfig: None,
            timeout: Duration::from_secs(30),
        })?;
        if result.code == Some(0) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Provider,
                "The synthetic Helm uninstall was not confirmed.",
            ))
        }
    }
}

struct World {
    root: TempDir,
    cluster: Fixture,
    profile: Profile,
}

struct Outcome {
    exit: ExitCode,
    stdout: String,
    stderr: String,
}

impl World {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = TempDir::new()?;
        let chart = root.path().join("chart");
        std::fs::create_dir(&chart)?;
        let world = Self {
            cluster: Fixture::new("dev"),
            profile: Profile::new(&chart, &[".example.dev"]),
            root,
        };
        let namespaces = [LOCAL];
        ConfigStore::new(world.roots()?, &namespaces)?.set(
            "local",
            "tunnel.baseDomain",
            "example.dev",
        )?;
        Ok(world)
    }

    fn roots(&self) -> Result<ConfigRoots, Box<dyn std::error::Error>> {
        let user = self.root.path().join("ix");
        Ok(ConfigRoots::resolve(
            self.root.path(),
            Some(user.as_os_str()),
            true,
            &|_: &str| None,
        )?)
    }

    fn run(&self, route: &[&str]) -> Result<Outcome, Box<dyn std::error::Error>> {
        let mut args = vec![
            OsString::from("ix"),
            "--no-project-config".into(),
            "--config-root".into(),
            self.root.path().join("ix").into(),
            "tunnel".into(),
        ];
        args.extend(route.iter().map(OsString::from));
        let locks = self.root.path().join("locks");
        let providers = TunnelRoutes {
            cluster: &self.cluster,
            profile: &self.profile,
            locks: &locks,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let exit = crate::execute(
            &args,
            &providers,
            &mut stdout,
            &mut stderr,
            &Terminal::piped(),
        );
        let outcome = Outcome {
            exit,
            stdout: String::from_utf8(stdout)?,
            stderr: String::from_utf8(stderr)?,
        };
        for sentinel in [TOKEN_SENTINEL, REGISTRY_SENTINEL, support::APP_SENTINEL] {
            assert!(!outcome.stdout.contains(sentinel), "{sentinel}");
            assert!(!outcome.stderr.contains(sentinel), "{sentinel}");
        }
        Ok(outcome)
    }
}

#[test]
#[trace(
    "FR-125-AC-2",
    "FR-129-AC-2",
    "FR-129-AC-3",
    "FR-065-AC-5",
    "FR-160-AC-4"
)]
fn routes_report_the_confirmed_result() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    let exposed = world.run(&["expose", "docs"])?;
    assert_eq!(exposed.exit, ExitCode::SUCCESS, "{}", exposed.stderr);
    assert!(
        exposed.stdout.contains("Cluster  — dev"),
        "{}",
        exposed.stdout
    );
    assert!(
        exposed.stdout.contains("docs.example.dev"),
        "{}",
        exposed.stdout
    );

    let up = world.run(&["up"])?;
    assert_eq!(up.exit, ExitCode::SUCCESS, "{}", up.stderr);
    assert!(up.stdout.contains("Cluster  — dev"), "{}", up.stdout);
    assert!(
        up.stdout.contains("connection was not checked"),
        "{}",
        up.stdout
    );
    let status = world.run(&["status"])?;
    assert!(
        status.stdout.contains("installed, ready"),
        "{}",
        status.stdout
    );
    assert!(
        status.stdout.contains("apps/docs (observed)"),
        "{}",
        status.stdout
    );

    world.cluster.rollout.set(RolloutState::Stuck);
    let status = world.run(&["status"])?;
    assert!(
        status.stdout.contains("installed, not ready"),
        "{}",
        status.stdout
    );
    world.cluster.rollout.set(RolloutState::Ready);

    world.profile.admit_only(&[]);
    let refused = world.run(&["up"])?;
    assert_eq!(refused.exit, ExitCode::FAILURE);
    assert!(refused.stdout.contains("failed:"), "{}", refused.stdout);

    let down = world.run(&["down"])?;
    assert_eq!(down.exit, ExitCode::SUCCESS, "{}", down.stderr);
    assert!(down.stdout.contains("Cluster  — dev"), "{}", down.stdout);
    assert!(
        down.stdout.contains("Exposures stay recorded"),
        "{}",
        down.stdout
    );
    let removed = world.run(&["unexpose", "docs"])?;
    assert_eq!(removed.exit, ExitCode::SUCCESS, "{}", removed.stderr);
    assert!(
        removed.stdout.contains("Cluster  — dev"),
        "{}",
        removed.stdout
    );
    let absent = world.run(&["unexpose", "docs"])?;
    assert_eq!(absent.exit, ExitCode::FAILURE);
    assert!(
        absent.stderr.contains("No managed tunnel exposure"),
        "{}",
        absent.stderr
    );
    Ok(())
}

#[test]
#[trace("FR-126-AC-2", "FR-127-AC-2")]
fn malformed_selections_are_refused_before_the_cluster() -> TestResult {
    let world = World::new()?;
    for route in [
        &["expose", "Not A Release"][..],
        &["expose", "docs", "--hostname", "localhost"],
        &["expose", "docs", "--namespace", "Not/Valid"],
        &["unexpose", "docs", "--resolve-legacy", "cluster-only"],
    ] {
        let refused = world.run(route)?;
        assert_eq!(refused.exit, ExitCode::from(2), "{route:?}");
    }
    assert!(world.cluster.calls.borrow().is_empty());
    Ok(())
}

#[test]
#[trace("FR-123-AC-4", "FR-183-AC-1")]
fn the_distribution_refuses_a_new_exposure_without_a_write() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    let locks = world.root.path().join("locks");
    let bound = world.cluster.bind(&locks)?;
    let target = bound.deployment_context()?;
    let namespaces = [LOCAL];
    let store = ConfigStore::new(world.roots()?, &namespaces)?;
    let snapshot = store.snapshot("local", &|_: &str| None, &[])?;
    let settings = ix_tunnel::Settings::capture(&store, &snapshot)?;
    let state = ix_tunnel::StateStore::new(store.roots().user());
    let authority = super::distribution(store.roots());
    let tunnel = ix_tunnel::Tunnel::new(
        &world.cluster,
        (target.identity(), target.context()),
        &settings,
        &state,
        &authority,
    );
    let selector = ix_tunnel::Selector {
        name: ix_deploy::ReleaseName::try_new("docs")?,
        namespace: None,
        legacy: None,
    };
    let refused = tunnel.expose(&selector, None).err();
    assert_eq!(
        refused.map(|error| error.code()),
        Some(ErrorCode::Unadmitted)
    );
    assert!(tunnel.status().is_ok());
    assert!(authority.connector_chart().is_err());
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert!(!world.root.path().join("ix/tunnel").exists());

    // The profile below the selected IX root is the one that counts.
    let profile = serde_json::json!({
        "version": 1,
        "connector": {
            "organization": "example-org",
            "repository": "charts/cloudflared",
            "version": "1.2.3",
            "digest": format!("sha256:{}", "0".repeat(64)),
        },
        "edge": {"hosts": "exact", "host_header": "unchanged"},
        "routes": [{
            "host": "docs.example.dev", "cluster": "dev", "namespace": "apps", "release": "docs",
        }],
    });
    let directory = world.root.path().join("ix/tunnel");
    std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let path = directory.join("routing-profile.yaml");
    std::fs::write(&path, profile.to_string())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let chart = authority.connector_chart()?;
    assert_eq!(chart.chart, "cloudflared-1.2.3");
    assert_eq!(chart.origin, ChartOrigin::Registry);
    Ok(())
}

#[test]
#[trace("FR-055-AC-7", "FR-129-AC-1", "FR-129-AC-4")]
fn auto_start_is_silent_and_never_fails_the_cluster_start() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    let locks = world.root.path().join("locks");
    let start = |token: Option<&'static str>| -> Result<_, Box<dyn std::error::Error>> {
        world.cluster.reset_calls();
        let lookups = Cell::new(0);
        let credentials = |_: &ConnectorChart| {
            lookups.set(lookups.get() + 1);
            Ok(ix_tunnel::Credentials {
                token: token
                    .map(SecretValue::new)
                    .ok_or_else(|| super::missing("No Cloudflare tunnel token is available."))?,
                registry: None,
            })
        };
        let mut hook = AutoStart {
            roots: world.roots()?,
            executor: &world.cluster,
            authority: Profile::new(&world.root.path().join("chart"), &[".example.dev"]),
            credentials: &credentials,
        };
        let bound = world.cluster.bind(&locks)?;
        let report = bound.power(Power::Start, Some(&mut hook))?;
        assert_eq!(report.api_ready, Some(true));
        assert_eq!(lookups.get(), 1);
        Ok(report.tunnel_warning)
    };
    let warning = start(None)?.unwrap_or_default();
    assert!(warning.contains("No Cloudflare tunnel token"), "{warning}");
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);

    assert_eq!(start(Some(TOKEN_SENTINEL))?, None);
    assert!(world.cluster.release("platform", "cloudflared").is_some());

    // A domain outside the profile leaves the recorded route alone and only warns.
    world.run(&["expose", "docs"])?;
    let namespaces = [LOCAL];
    ConfigStore::new(world.roots()?, &namespaces)?.set(
        "local",
        "tunnel.baseDomain",
        "outside.test",
    )?;
    let warning = start(Some(TOKEN_SENTINEL))?.unwrap_or_default();
    assert!(warning.contains("apps/docs"), "{warning}");
    assert!(!warning.contains(TOKEN_SENTINEL));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(
        world.cluster.hosts("apps", "docs", "docs"),
        ["docs.dev.ix", "docs.example.dev"]
    );

    // Without the hook, a start makes no tunnel request at all.
    world.cluster.reset_calls();
    world.cluster.bind(&locks)?.power(Power::Start, None)?;
    let helm = world
        .cluster
        .calls
        .borrow()
        .iter()
        .any(|call| call.program == ix_cluster::Program::Helm);
    assert!(!helm);
    Ok(())
}

#[test]
#[trace("FR-127-AC-4", "FR-207-AC-1")]
fn a_retry_that_confirms_a_pending_exposure_succeeds() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    world.cluster.helm_fault.set(support::HelmFault::LostReply);
    let lost = world.run(&["expose", "docs"])?;
    assert_eq!(lost.exit, ExitCode::FAILURE, "{}", lost.stdout);
    world.cluster.helm_fault.set(support::HelmFault::None);

    let confirmed = world.run(&["expose", "docs"])?;
    assert_eq!(confirmed.exit, ExitCode::SUCCESS, "{}", confirmed.stderr);
    assert!(
        confirmed.stdout.contains("already routes this host"),
        "{}",
        confirmed.stdout
    );
    let status = world.run(&["status"])?;
    assert!(
        status.stdout.contains("active and proven"),
        "{}",
        status.stdout
    );
    Ok(())
}

#[test]
#[trace("FR-126-AC-2", "FR-207-AC-1")]
fn a_legacy_exposure_whose_route_is_served_is_adopted() -> TestResult {
    let world = World::new()?;
    let namespaces = [LOCAL];
    ConfigStore::new(world.roots()?, &namespaces)?.set(
        "local",
        "tunnel.exposed",
        r#"{"docs":{"hostname":null}}"#,
    )?;
    let applied = Release::service()
        .set(
            "/global/tunnelBaseDomains",
            serde_json::json!(["example.dev"]),
        )
        .set(
            "/ix-service/ingress/exposeOnTunnel",
            serde_json::json!(true),
        );
    world.cluster.install("apps", "docs", applied);

    let adopted = world.run(&["expose", "docs", "--resolve-legacy", "dev/apps"])?;
    assert_eq!(adopted.exit, ExitCode::SUCCESS, "{}", adopted.stderr);
    assert!(
        adopted.stdout.contains("already routes this host"),
        "{}",
        adopted.stdout
    );
    Ok(())
}

#[test]
#[trace("FR-207-AC-1")]
fn a_tunnel_result_without_its_exact_terminal_event_is_refused() {
    use ix_lifecycle::EventSink as _;

    let finished = |error: Option<&str>| {
        ix_tunnel::TunnelEvent::Finished(Box::new(ix_tunnel::TunnelReport {
            operation: ix_tunnel::TunnelOperation::Expose,
            release: None,
            exposure: None,
            host: None,
            withdrawn_hosts: Vec::new(),
            outcome: None,
            status: None,
            error: error.map(str::to_owned),
        }))
    };
    let report = |events: Vec<ix_tunnel::TunnelEvent>| {
        let mut recorded = AppEvents::default();
        for event in events {
            recorded.emit(event);
        }
        super::terminal_tunnel_report(&recorded, ix_tunnel::TunnelOperation::Expose, None).is_ok()
    };
    assert!(report(vec![finished(None)]));
    assert!(!report(Vec::new()));
    assert!(!report(vec![finished(None), finished(None)]));
    assert!(!report(vec![finished(Some("failed"))]));
}

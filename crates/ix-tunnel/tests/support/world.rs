// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Isolated IX roots around the cluster fixture.

#![allow(dead_code, reason = "each test crate uses its own part of the fixture")]
#![allow(clippy::panic, reason = "an invalid fixture name fails the test")]

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use ix_cluster::{CommandRequest, Executor, Program};
use ix_config::{ConfigRoots, ConfigStore, LOCAL, Namespace as Schema};
use ix_deploy::ReleaseName;
use ix_discovery::Namespace;
use ix_secrets::SecretValue;
use ix_tunnel::{
    Authority, ConnectorRemoval, Credentials, Error, Exposed, Hostname, LegacyScope, ReconcileRow,
    ReleaseKey, RowOutcome, Selector, Settings, StartReport, StateStore, StatusReport, Tunnel,
    UnexposeOutcome,
};
use serde_json::Value;
use tempfile::TempDir;

use crate::support::{Fixture, Profile, TOKEN_SENTINEL};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SCHEMAS: [Schema; 1] = [LOCAL];

pub(crate) struct World {
    pub(crate) root: TempDir,
    pub(crate) cluster: Fixture,
    pub(crate) profile: Profile,
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

pub(crate) fn selector(name: &str) -> Selector {
    Selector {
        name: ReleaseName::try_new(name).unwrap_or_else(|error| panic!("{error}")),
        namespace: None,
        legacy: None,
    }
}

pub(crate) fn in_namespace(name: &str, namespace: &str) -> Selector {
    Selector {
        namespace: Namespace::try_new(namespace).ok(),
        ..selector(name)
    }
}

pub(crate) fn legacy(name: &str, scope: &str) -> Selector {
    Selector {
        legacy: LegacyScope::parse(scope).ok(),
        ..selector(name)
    }
}

pub(crate) fn credentials() -> Credentials {
    Credentials {
        token: SecretValue::new(TOKEN_SENTINEL),
        registry: None,
    }
}

/// The reconciliation result of one release or legacy entry.
pub(crate) fn outcome<'r>(rows: &'r [ReconcileRow], name: &str) -> Option<&'r RowOutcome> {
    rows.iter()
        .find(|row| row.name == name)
        .map(|row| &row.outcome)
}

impl World {
    /// One cluster whose routing profile admits `example.dev` hosts.
    pub(crate) fn new() -> Result<Self> {
        let root = TempDir::new()?;
        let chart = root.path().join("chart");
        std::fs::create_dir(&chart)?;
        let world = Self {
            cluster: Fixture::new("dev"),
            profile: Profile::new(&chart, &[".example.dev"]),
            root,
        };
        world.set("tunnel.baseDomain", "example.dev")?;
        Ok(world)
    }

    pub(crate) fn user_root(&self) -> PathBuf {
        self.root.path().join("ix")
    }

    pub(crate) fn state_file(&self) -> PathBuf {
        self.user_root().join("tunnel/state.json")
    }

    /// The raw state document, or null when none was written.
    pub(crate) fn state(&self) -> Result<Value> {
        match std::fs::read(self.state_file()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
            Err(error) => Err(error.into()),
        }
    }

    /// Exposure state of the first record, such as `active`.
    pub(crate) fn exposure(&self) -> Result<Value> {
        Ok(self
            .state()?
            .pointer("/exposures/0/exposure")
            .cloned()
            .unwrap_or_default())
    }

    pub(crate) fn config_file(&self) -> PathBuf {
        self.user_root().join("config.d/local.yaml")
    }

    pub(crate) fn set(&self, key: &str, value: &str) -> Result<()> {
        ConfigStore::new(self.roots()?, &SCHEMAS)?.set("local", key, value)?;
        Ok(())
    }

    /// Write the name-only entry of the npm command.
    pub(crate) fn set_legacy(&self, name: &str, hostname: Option<&str>) -> Result<()> {
        let hostname = hostname.map_or_else(|| "null".to_owned(), |host| format!("\"{host}\""));
        self.set(
            "tunnel.exposed",
            &format!("{{\"{name}\":{{\"hostname\":{hostname}}}}}"),
        )
    }

    pub(crate) fn legacy_entries(&self) -> Result<Value> {
        let store = ConfigStore::new(self.roots()?, &SCHEMAS)?;
        Ok(store
            .snapshot("local", &no_env, &[])?
            .get("tunnel.exposed")
            .cloned()
            .unwrap_or_default())
    }

    pub(crate) fn roots(&self) -> Result<ConfigRoots> {
        let project = self.root.path().join("project");
        std::fs::create_dir_all(&project)?;
        Ok(ConfigRoots::resolve(
            &project,
            Some(self.user_root().as_os_str()),
            false,
            &no_env,
        )?)
    }

    /// Run one operation on the given cluster as a fresh invocation.
    pub(crate) fn run_on<T>(
        &self,
        cluster: &Fixture,
        operation: impl FnOnce(
            &Tunnel<'_, Fixture, Profile>,
            &ReleaseKeys,
        ) -> std::result::Result<T, Error>,
    ) -> Result<std::result::Result<T, Error>> {
        self.run_as(cluster, &self.profile, operation)
    }

    /// Run one operation on the given cluster under the given authority.
    pub(crate) fn run_as<T, A: Authority>(
        &self,
        cluster: &Fixture,
        authority: &A,
        operation: impl FnOnce(&Tunnel<'_, Fixture, A>, &ReleaseKeys) -> std::result::Result<T, Error>,
    ) -> Result<std::result::Result<T, Error>> {
        let locks = self.root.path().join("locks");
        let bound = cluster.bind(&locks)?;
        let _lease = bound.lease()?;
        let target = bound.deployment_context()?;
        let store = ConfigStore::new(self.roots()?, &SCHEMAS)?;
        let snapshot = store.snapshot("local", &no_env, &[])?;
        let settings = Settings::capture(&store, &snapshot)?;
        let state = StateStore::new(&self.user_root());
        let tunnel = Tunnel::new(
            cluster,
            (target.identity(), target.context()),
            &settings,
            &state,
            authority,
        );
        let keys = ReleaseKeys(target.identity().clone());
        Ok(operation(&tunnel, &keys))
    }

    pub(crate) fn run<T>(
        &self,
        operation: impl FnOnce(
            &Tunnel<'_, Fixture, Profile>,
            &ReleaseKeys,
        ) -> std::result::Result<T, Error>,
    ) -> Result<std::result::Result<T, Error>> {
        self.run_on(&self.cluster, operation)
    }

    pub(crate) fn expose(
        &self,
        selector: &Selector,
        host: Option<&str>,
    ) -> Result<std::result::Result<Exposed, Error>> {
        let host = host.map(Hostname::try_new).transpose()?;
        self.run(|tunnel, _| tunnel.expose(selector, host))
    }

    pub(crate) fn unexpose(
        &self,
        selector: &Selector,
    ) -> Result<std::result::Result<UnexposeOutcome, Error>> {
        self.run(|tunnel, _| tunnel.unexpose(selector))
    }

    pub(crate) fn up(&self) -> Result<std::result::Result<StartReport, Error>> {
        self.run(|tunnel, _| tunnel.up(&credentials()))
    }

    pub(crate) fn down(&self) -> Result<std::result::Result<ConnectorRemoval, Error>> {
        self.down_as(&self.profile)
    }

    /// Remove the connector under the given authority, which decides the credential cleanup.
    pub(crate) fn down_as(
        &self,
        authority: &impl Authority,
    ) -> Result<std::result::Result<ConnectorRemoval, Error>> {
        self.run_as(&self.cluster, authority, |tunnel, _| {
            tunnel.down_with(
                |release| Ok(release.clone()),
                |release, _| {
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
                            ix_tunnel::ErrorCode::Provider,
                            "The synthetic Helm uninstall was not confirmed.",
                        ))
                    }
                },
            )
        })
    }

    pub(crate) fn status(&self) -> Result<std::result::Result<StatusReport, Error>> {
        self.run(|tunnel, _| tunnel.status())
    }

    /// Upgrades of application releases, without the connector.
    pub(crate) fn route_writes(&self) -> Vec<Value> {
        self.cluster
            .writes()
            .into_iter()
            .filter(|call| call.args.iter().any(|arg| arg == "--reuse-values"))
            .filter_map(|call| call.values)
            .collect()
    }
}

/// Builds keys for the bound cluster instance.
pub(crate) struct ReleaseKeys(ix_cluster::ClusterIdentity);

impl ReleaseKeys {
    pub(crate) fn key(&self, namespace: &str, name: &str) -> ReleaseKey {
        ReleaseKey {
            cluster: self.0.clone(),
            namespace: Namespace::try_new(namespace).unwrap_or_else(|error| panic!("{error}")),
            name: ReleaseName::try_new(name).unwrap_or_else(|error| panic!("{error}")),
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Offline acceptance against the reviewed cloudflared chart. Select this test with
//! `--test chart_acceptance -- --ignored`, set `IX_TEST_HELM` to an absolute Helm path,
//! and set `IX_TUNNEL_CHARTS_CHECKOUT` to a local helm-charts checkout with the reviewed commit.

#![cfg(unix)]

#[path = "support/charts.rs"]
mod charts;
mod support;
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use charts::{Published, approve, profile};
use ix_cluster::Program;
use ix_discovery::ChartPackages;
use ix_secrets::SecretValue;
use ix_trace_rs::trace;
use ix_tunnel::{
    ConnectorOutcome, Credentials, DeferredCleanup, Error, ErrorCode, ExposeOutcome, Hostname,
    ObservedHost, ProfileAuthority, SecretIdentity, Tunnel, Workload,
};
use serde_json::{Value, json};
use support::helm::{self, LocalHelm};
use support::{Fixture, ROTATED_TOKEN_SENTINEL, Release, TOKEN_SENTINEL, TestResult};
use world::{World, credentials, in_namespace};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const CHART_COMMIT: &str = "2734e7e20048501465193f2425f19ec174ae1d87";
const CHART_VERSION: &str = "1.0.0";
const DOCS: &str = "docs.example.test dev apps docs";
const BLOG: &str = "blog.example.test dev apps blog";
const OTHER: &str = "shop.example.test other apps shop";
const LAN_ALIAS: &str = "docs.lan.example.test";
const SECRET: &str = "ix-cloudflared-token";

struct Site {
    world: World,
    connector: Published,
    authority: ProfileAuthority,
}

impl Site {
    fn new() -> Result<Self> {
        let mut world = World::new()?;
        let binary = input_path("IX_TEST_HELM")?;
        let checkout = input_path("IX_TUNNEL_CHARTS_CHECKOUT")?;
        let home = world.root.path().join("helm");
        fs::create_dir(&home)?;
        fs::write(home.join("kubeconfig"), "apiVersion: v1\nkind: Config\n")?;
        let archive = checked(
            Command::new("git")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_ALLOW_PROTOCOL", "")
                .arg("-C")
                .arg(checkout)
                .args([
                    "archive",
                    "--format=tar",
                    CHART_COMMIT,
                    "charts/cloudflared",
                ]),
            "archive the reviewed chart commit",
        ).map_err(|error| format!(
            "{error} Set IX_TUNNEL_CHARTS_CHECKOUT to a complete local checkout containing {CHART_COMMIT}."
        ))?;
        tar::Archive::new(archive.as_slice()).unpack(&home)?;
        checked(
            helm::command(&binary, &home)
                .arg("package")
                .arg(home.join("charts/cloudflared"))
                .arg("--destination")
                .arg(&home),
            "package the reviewed chart with Helm",
        )?;
        let label = format!("cloudflared-{CHART_VERSION}");
        let connector = Published::packaged(
            "cloudflared",
            CHART_VERSION,
            "service",
            None,
            fs::read(home.join(format!("{label}.tgz")))?,
        )?;
        let store = ChartPackages::new(world.root.path().join("packages"));
        let package = connector.save(&store)?.package;
        world.cluster.connector_helm = Some(LocalHelm {
            binary,
            home,
            package,
            label,
        });
        Published::new("ix-app", "1.2.3", "service", None)?.save(&store)?;
        let authority = ProfileAuthority::new(&world.user_root(), store);
        Ok(Self {
            world,
            connector,
            authority,
        })
    }

    fn approve(&self, routes: &[&str]) -> Result<PathBuf> {
        Ok(approve(
            &self.world.user_root(),
            &profile(&self.connector.pin, routes)?,
            0o600,
        )?)
    }

    fn run<T>(
        &self,
        operation: impl FnOnce(&Tunnel<'_, Fixture, ProfileAuthority>) -> std::result::Result<T, Error>,
    ) -> Result<T> {
        let result = self
            .world
            .run_as(&self.world.cluster, &self.authority, |tunnel, _| {
                operation(tunnel)
            })?;
        result.map_err(|error| {
            if helm::contains_fixture_credential(&format!("{error:?} {error}")) {
                "A tunnel diagnostic contained a fixture credential; diagnostic withheld.".into()
            } else {
                error.into()
            }
        })
    }
}

fn input_path(name: &str) -> Result<PathBuf> {
    let path = std::env::var_os(name).ok_or_else(|| format!("set {name} for chart acceptance"))?;
    Path::new(&path)
        .canonicalize()
        .map_err(|error| format!("cannot resolve {name}: {error}").into())
}

fn checked(command: &mut Command, purpose: &str) -> Result<Vec<u8>> {
    let Output { status, stdout, .. } = command
        .output()
        .map_err(|error| format!("Could not {purpose}: {error}"))?;
    if !status.success() {
        return Err(format!("Could not {purpose} ({status}); subprocess output withheld.").into());
    }
    Ok(stdout)
}

fn assert_rendered_connector(cluster: &Fixture, hosts: &[&str]) -> TestResult {
    let config = cluster.connector_config.borrow();
    let config = config
        .as_ref()
        .ok_or("the chart did not install its ConfigMap")?;
    let text = config
        .pointer("/data/config.yaml")
        .and_then(Value::as_str)
        .ok_or("the ConfigMap did not contain cloudflared configuration")?;
    let actual: Value =
        yaml_serde::from_str(text).map_err(|_| "Invalid cloudflared configuration YAML.")?;
    let expected: Vec<_> = hosts
        .iter()
        .map(|host| {
            json!({
                "hostname": host,
                "service": "https://ingress-nginx-controller.ingress-nginx.svc.cluster.local:443",
                "originRequest": {"httpHostHeader": "", "noTLSVerify": true},
            })
        })
        .chain([json!({"service": "http_status:404"})])
        .collect();
    assert!(
        actual == json!({"ingress": expected}),
        "cloudflared rules differ from the approved hosts and 404 fallback"
    );

    let deployment = cluster.connector.borrow();
    let deployment = deployment
        .as_ref()
        .ok_or("the chart did not install its Deployment")?;
    let pod = deployment
        .pointer("/spec/template/spec")
        .ok_or("the Deployment has no pod spec")?;
    assert!(
        pod.pointer("/containers/0/env")
            == Some(&json!([{"name": "TUNNEL_TOKEN", "valueFrom": {
                "secretKeyRef": {"name": SECRET, "key": "token"},
            }}])),
        "cloudflared must receive only the native credential reference"
    );
    let arguments = pod
        .pointer("/containers/0/args")
        .and_then(Value::as_array)
        .ok_or("the cloudflared container has no arguments")?;
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == ["--config", "/etc/cloudflared/config.yaml"])
    );
    assert!(
        pod.pointer("/containers/0/volumeMounts/0")
            == Some(&json!({"name": "config", "mountPath": "/etc/cloudflared", "readOnly": true})),
        "cloudflared must mount its configuration read-only"
    );
    assert!(
        pod.pointer("/volumes/0/name") == Some(&json!("config")),
        "missing cloudflared configuration volume"
    );
    assert!(
        pod.pointer("/volumes/0/configMap/name") == config.pointer("/metadata/name"),
        "the cloudflared volume must use the rendered ConfigMap"
    );
    Ok(())
}

fn assert_credential_custody(site: &Site, reports: &str, verb: &str, token: &str) -> TestResult {
    let encoded = STANDARD.encode(token);
    let cluster = &site.world.cluster;
    let mut observed = reports.to_owned();
    let mut publications = 0;
    let publication = format!("{verb} --filename -");
    for call in cluster.calls.borrow().iter() {
        observed.push_str(&call.line());
        if let Some(values) = &call.values {
            observed.push_str(&values.to_string());
        }
        if call.program == Program::Kubectl && call.line() == publication {
            let input: Value = serde_json::from_str(&call.input)
                .map_err(|_| "Malformed credential Secret publication.")?;
            assert!(
                input.pointer("/data/token").and_then(Value::as_str) == Some(encoded.as_str()),
                "the protected publication must contain the expected token"
            );
            publications += 1;
        } else {
            observed.push_str(&call.input);
        }
    }
    assert_eq!(publications, 1);
    assert!(
        cluster
            .secrets
            .borrow()
            .get(SECRET)
            .map(|secret| &secret.token)
            == Some(&encoded),
        "the fixture Secret must contain the published token"
    );
    for object in [&cluster.connector, &cluster.connector_config] {
        if let Some(object) = object.borrow().as_ref() {
            observed.push_str(&object.to_string());
        }
    }
    observed.push_str(&fs::read_to_string(site.world.state_file())?);
    observed.push_str(&fs::read_to_string(site.world.config_file())?);
    assert!(
        !helm::contains_fixture_credential(&observed),
        "a fixture credential left its protected channel"
    );
    Ok(())
}

#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "The closure satisfies Site::run's higher-ranked Tunnel lifetime bound."
)]
fn expose_routes(site: &Site) -> Result<PathBuf> {
    let cluster = &site.world.cluster;
    cluster.install("apps", "blog", Release::service());
    cluster.install(
        "apps",
        "docs",
        Release::service().set("/ix-service/ingress/extraHosts", json!([LAN_ALIAS])),
    );
    cluster.install("other", "docs", Release::service());
    site.approve(&[DOCS, OTHER])?;
    let docs = in_namespace("docs", "apps");
    let host = Hostname::try_new("docs.example.test")?;
    let exposed = site.run(|tunnel| tunnel.expose(&docs, Some(host.clone())))?;
    assert_eq!(exposed.outcome, ExposeOutcome::Applied);
    assert!(
        exposed.host == host,
        "expose must return the approved hostname"
    );

    let state = site.world.exposure()?;
    let writes = cluster.writes().len();
    let alias = Hostname::try_new(LAN_ALIAS)?;
    let refused = site.world.run_as(cluster, &site.authority, |tunnel, _| {
        tunnel.expose(&docs, Some(alias))
    })?;
    assert_eq!(
        refused.as_ref().err().map(Error::code),
        Some(ErrorCode::Unadmitted)
    );
    assert_eq!(
        cluster.writes().len(),
        writes,
        "a LAN alias must not become a public route"
    );
    assert!(
        site.world.exposure()? == state,
        "refusing the alias must preserve exposure state"
    );

    let first = site.run(|tunnel| tunnel.up(&credentials()))?;
    assert_eq!(first.connector, ConnectorOutcome::Reconciled);
    assert!(!first.is_incomplete());
    assert_rendered_connector(cluster, &["docs.example.test"])?;

    let profile = site.approve(&[DOCS, BLOG, OTHER])?;
    let blog = in_namespace("blog", "apps");
    let exposed =
        site.run(|tunnel| tunnel.expose(&blog, Some(Hostname::try_new("blog.example.test")?)))?;
    assert_eq!(exposed.outcome, ExposeOutcome::Applied);
    let writes = cluster.writes().len();
    let updated = site.run(|tunnel| tunnel.up(&credentials()))?;
    assert_eq!(updated.connector, ConnectorOutcome::Reconciled);
    assert!(!updated.is_incomplete());
    let lines = cluster.write_lines();
    assert!(
        matches!(lines.get(writes..), Some([helm]) if helm.starts_with("upgrade --install cloudflared "))
    );
    assert_rendered_connector(cluster, &["blog.example.test", "docs.example.test"])?;
    let status = site.run(|tunnel| tunnel.status())?;
    assert!(status.installed);
    assert_eq!(status.workload, Workload::Ready);
    assert!(
        status.hosts
            == [
                ObservedHost {
                    host: "blog.example.test".into(),
                    release: "apps/blog".into(),
                    managed: true
                },
                ObservedHost {
                    host: "docs.example.test".into(),
                    release: "apps/docs".into(),
                    managed: true
                },
            ],
        "status must list only the two approved application routes"
    );
    assert_credential_custody(
        site,
        &format!("{refused:?} {first:?} {updated:?} {status:?}"),
        "create",
        TOKEN_SENTINEL,
    )?;
    Ok(profile)
}

fn restart_connector(site: &Site) -> TestResult {
    let cluster = &site.world.cluster;
    let credentials = Credentials {
        token: SecretValue::new(ROTATED_TOKEN_SENTINEL),
        registry: None,
    };
    let version = cluster
        .secrets
        .borrow()
        .get(SECRET)
        .ok_or("credential Secret missing")?
        .version;
    cluster.reset_calls();
    let rotated = site.run(|tunnel| tunnel.up(&credentials))?;
    assert_eq!(rotated.connector, ConnectorOutcome::Reconciled);
    assert!(!rotated.is_incomplete());
    let lines = cluster.write_lines();
    assert!(
        matches!(lines.as_slice(), [replace, restart] if replace == "replace --filename -" && restart.starts_with("patch deployments.apps cloudflared")),
        "rotation must replace the native Secret and patch the connector Deployment once"
    );
    assert_ne!(
        cluster
            .secrets
            .borrow()
            .get(SECRET)
            .map(|secret| secret.version),
        Some(version)
    );
    assert!(
        cluster
            .connector
            .borrow()
            .as_ref()
            .and_then(|deployment| deployment
                .pointer("/spec/template/metadata/annotations/org.agent-ix.tunnel.rotation"))
            == Some(&json!(version.to_string())),
        "the Deployment restart annotation must identify the credential rotation"
    );
    let retained = site.run(|tunnel| tunnel.up(&credentials))?;
    assert_eq!(retained.connector, ConnectorOutcome::Retained);
    assert!(!retained.is_incomplete());
    assert!(
        cluster.write_lines() == lines,
        "a fresh invocation must not repeat a rotation or route write"
    );
    assert_credential_custody(
        site,
        &format!("{rotated:?} {retained:?}"),
        "replace",
        ROTATED_TOKEN_SENTINEL,
    )
}

#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "The closures satisfy Site::run's higher-ranked Tunnel lifetime bound."
)]
fn clean_up(site: &Site, profile: &Path) -> TestResult {
    let cluster = &site.world.cluster;
    cluster.reset_calls();
    let active = site.world.state()?;
    let secret = cluster
        .secrets
        .borrow()
        .get(SECRET)
        .cloned()
        .ok_or("credential Secret missing")?;
    let removed = site.world.down_as(&site.authority)??;
    assert!(removed.removed);
    assert_eq!(removed.deferred, Some(DeferredCleanup::Unfenced));
    assert!(cluster.connector.borrow().is_none());
    assert!(cluster.connector_config.borrow().is_none());
    assert!(cluster.release("platform", "cloudflared").is_none());
    let down = site.run(|tunnel| tunnel.status())?;
    assert!(down.deferred_credential);
    assert_eq!(down.workload, Workload::Absent);
    let state = site.world.state()?;
    assert!(
        state.get("exposures") == active.get("exposures"),
        "down must preserve application exposure state"
    );
    assert!(
        state.pointer("/cleanups/0/secret")
            == Some(&serde_json::to_value(SecretIdentity {
                name: SECRET.to_owned(),
                uid: secret.uid,
                resource_version: secret.version.to_string(),
            })?),
        "the cleanup marker must identify the exact native Secret version"
    );
    assert_eq!(down.hosts.len(), 2, "down must keep application routes");

    cluster.reset_calls();
    let retried = site.world.down_as(&site.authority)??;
    assert!(!retried.removed);
    assert_eq!(retried.deferred, Some(DeferredCleanup::Unfenced));
    assert_eq!(cluster.writes(), Vec::new());
    assert!(cluster.secrets.borrow().contains_key(SECRET));

    fs::remove_file(profile)?;
    let docs = in_namespace("docs", "apps");
    let route = site.run(|tunnel| tunnel.unexpose(&docs))?;
    assert!(
        route.hosts == [Hostname::try_new("docs.example.test")?],
        "unexpose must withdraw the owned route"
    );
    assert!(
        cluster.hosts("apps", "docs", "docs") == ["docs.dev.ix", LAN_ALIAS],
        "unexpose must preserve the application's LAN routes"
    );
    assert!(
        cluster.hosts("apps", "blog", "blog") == ["blog.dev.ix", "blog.example.test"],
        "unexpose must preserve routes owned by another release"
    );
    assert!(
        cluster.hosts("other", "docs", "docs") == ["docs.dev.ix"],
        "unexpose must preserve routes in the other namespace"
    );
    Ok(())
}

#[test]
#[ignore = "requires IX_TEST_HELM and IX_TUNNEL_CHARTS_CHECKOUT"]
#[trace(
    "FR-123-AC-2",
    "FR-123-AC-6",
    "FR-123-AC-7",
    "FR-124-AC-4",
    "FR-125-AC-2",
    "FR-127-AC-2",
    "FR-128-AC-3",
    "FR-129-AC-2",
    "FR-129-AC-3",
    "FR-183-AC-2",
    "FR-183-AC-5"
)]
fn reviewed_cloudflared_chart_on_the_isolated_cluster() -> TestResult {
    let site = Site::new()?;
    let profile = expose_routes(&site)?;
    restart_connector(&site)?;
    clean_up(&site, &profile)
}

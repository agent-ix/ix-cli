// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local operations against a synthetic cluster and a synthetic registry.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use flate2::Compression;
use flate2::write::GzEncoder;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_cluster::{Cluster, DeploymentContext, Environment, Target};
use ix_deploy::synthetic::{Api, Host};
use ix_deploy::{DeployErrorCode, ReleaseKey};
use ix_discovery::{
    Chart, ChartArtifact, ChartPin, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DeploymentMetadata, DiscoveryError, DiscoveryErrorCode, DiscoveryMode, GhcrOrganization,
    Namespace, PublicChartSource, RegistryCredentialLookup as _,
};
use ix_marketplace::ArtifactDigest;
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Keyring, Presence, SecretValue,
    SecretsError, Session,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use super::catalog::{self, Catalog, Filters, RegistryTokens};
use super::exposure::Routes;
use super::halt::{self, Selection};
use super::live::{self, Providers, Request};
use super::{Inputs, Selected};
use crate::diagnostics::HostError;
use crate::dispatch::InvocationOutput;
use crate::terminal::Terminal;

/// Result of one operation with its two output streams.
type Ran = Result<(Result<ExitCode, HostError>, String, String), Box<dyn Error>>;
type Test = Result<(), Box<dyn Error>>;

const CONFIG: &str =
    "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: NAME\ndata:\n  mode: first\n";
const WORKLOAD: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: NAME\nspec:\n  selector:\n    matchLabels:\n      app: NAME\n  template:\n    metadata:\n      labels:\n        app: NAME\n    spec:\n      containers:\n        - name: main\n          image: NAME:1\n";
const INGRESS: &str = "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata:\n  name: NAME\nspec:\n  tls:\n    - hosts: [\"*.example.test\"]\n      secretName: tls\n  rules:\n    - host: NAME.example.test\n    - host: NAME.example.test\n    - host: NAME.plain.test\n    - host: \"*.example.test\"\n";

/// Bytes that one operation wrote to its two streams.
#[derive(Default)]
struct Streams {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Streams {
    fn capture<T>(
        work: impl FnOnce(&mut InvocationOutput<'_, '_, Vec<u8>, Vec<u8>>) -> T,
    ) -> (T, String, String) {
        let terminal = Terminal::piped();
        let mut streams = Self::default();
        let mut session =
            terminal.diagnostic_session(&mut streams.stderr, DiagnosticsFormat::default());
        let result = work(&mut InvocationOutput {
            stdout: &mut streams.stdout,
            renderer: terminal.stdout,
            terminal: &mut session,
        });
        (
            result,
            String::from_utf8_lossy(&streams.stdout).into_owned(),
            String::from_utf8_lossy(&streams.stderr).into_owned(),
        )
    }
}

/// Registry double that counts its reads.
#[derive(Default)]
struct Registry {
    charts: RefCell<Vec<Chart>>,
    archive: Vec<u8>,
    unavailable: Cell<bool>,
    reads: Cell<usize>,
}

impl ChartSource for Registry {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        self.reads.set(self.reads.get() + 1);
        if self.unavailable.get() {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::FetchFailed,
                "synthetic registry failure",
            ));
        }
        Ok(self.charts.borrow().clone())
    }
}

impl PublicChartSource for Registry {
    fn public_chart(
        &self,
        _: &GhcrOrganization,
        _: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        Err(DiscoveryError::new(
            DiscoveryErrorCode::FetchFailed,
            "unexpected public selection",
        ))
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        if self.unavailable.get() {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::FetchFailed,
                "synthetic registry failure",
            ));
        }
        ChartArtifact::verify(pin, manifest(&self.archive), self.archive.clone())
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn manifest(archive: &[u8]) -> Vec<u8> {
    json!({
        "schemaVersion": 2,
        "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
        "layers": [{
            "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
            "digest": sha256(archive), "size": archive.len(),
        }],
        "annotations": {"org.agent-ix.deployable": "app"},
    })
    .to_string()
    .into_bytes()
}

/// Package an umbrella chart. Each child has a name and one template.
fn umbrella(children: &[(&str, &str)]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut root = "apiVersion: v2\nname: suite\nversion: 1.0.0\ndependencies:\n".to_owned();
    let mut files = Vec::new();
    for (child, template) in children {
        root.push_str("  - name: ");
        root.push_str(child);
        root.push_str("\n    version: 1.0.0\n");
        files.push((
            format!("suite/charts/{child}/Chart.yaml"),
            format!("apiVersion: v2\nname: {child}\nversion: 1.0.0\n"),
        ));
        files.push((
            format!("suite/charts/{child}/templates/main.yaml"),
            template.replace("NAME", child),
        ));
    }
    files.push(("suite/Chart.yaml".to_owned(), root));
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len().try_into()?);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, path, text.as_bytes())?;
    }
    Ok(archive.into_inner()?.finish()?)
}

/// One cataloged chart as `role/name@version#namespace`.
fn chart(entry: &str, digest: &str) -> Result<Chart, Box<dyn Error>> {
    let (role, rest) = entry.split_once('/').ok_or("no role")?;
    let (name, rest) = rest.split_once('@').ok_or("no version")?;
    let (version, namespace) = rest.split_once('#').ok_or("no namespace")?;
    Ok(Chart {
        pin: ChartPin {
            organization: GhcrOrganization::try_new("agent-ix")?,
            repository: ChartRepository::try_new(&format!("charts/{name}"))?,
            version: ChartTag::try_new(version)?,
            digest: ArtifactDigest::try_new(digest)?,
        },
        metadata: DeploymentMetadata {
            role: if role == "app" {
                DeployableRole::App
            } else {
                DeployableRole::Service
            },
            namespace: Namespace::try_new(namespace)?,
            title: Some(format!("The {name} title")),
            category: None,
            tags: vec!["core".to_owned()],
            source: None,
            entry: None,
        },
    })
}

/// Tunnel controller double that records its calls.
#[derive(Default)]
struct TunnelDouble {
    /// Recorded exposure values by release.
    values: BTreeMap<&'static str, Value>,
    /// Call and release that fails.
    failing: Option<&'static str>,
    calls: RefCell<Vec<String>>,
}

impl TunnelDouble {
    fn call(&self, name: &str, key: &ReleaseKey) -> Result<(), ix_tunnel::Error> {
        let call = format!("{name} {}", key.name().as_str());
        let failing = self.failing == Some(call.as_str());
        self.calls.borrow_mut().push(call);
        if failing {
            Err(ix_tunnel::Error::new(
                ix_tunnel::ErrorCode::Unresolved,
                "synthetic tunnel refusal",
            ))
        } else {
            Ok(())
        }
    }
}

impl Routes for TunnelDouble {
    fn prepare(
        &self,
        _: &DeploymentContext,
        key: &ReleaseKey,
    ) -> Result<Option<Value>, ix_tunnel::Error> {
        self.call("prepare", key)?;
        Ok(self.values.get(key.name().as_str()).cloned())
    }

    fn finish(&self, _: &DeploymentContext, key: &ReleaseKey) -> Result<(), ix_tunnel::Error> {
        self.call("finish", key)
    }

    fn expose(
        &self,
        _: &DeploymentContext,
        key: &ReleaseKey,
    ) -> Result<ix_tunnel::Hostname, ix_tunnel::Error> {
        self.call("expose", key)?;
        ix_tunnel::Hostname::try_new(&format!("{}.public.test", key.name().as_str()))
    }
}

/// One operator host with source checkouts, a cluster and a chart registry.
struct Fixture {
    root: TempDir,
    host: Host,
    api: Api,
    registry: Registry,
    tunnel: TunnelDouble,
    password: Option<&'static str>,
    token: Option<&'static str>,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            root: TempDir::new()?,
            host: Host::new(None),
            api: Api::new(),
            registry: Registry::default(),
            tunnel: TunnelDouble::default(),
            password: None,
            token: None,
        })
    }

    fn checkout(&self, name: &str, templates: &[&str]) -> Test {
        let helm = self.root.path().join("dev").join(name).join("helm");
        let write = |path: &Path, text: String| -> Test {
            fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            Ok(fs::write(path, text)?)
        };
        write(
            &helm.join("Chart.yaml"),
            format!("apiVersion: v2\nname: {name}\nversion: 1.0.0\n"),
        )?;
        write(&helm.join("values.yaml"), "value: default\n".to_owned())?;
        for (index, template) in templates.iter().enumerate() {
            write(
                &helm.join(format!("templates/{index}.yaml")),
                template.replace("NAME", name),
            )?;
        }
        Ok(())
    }

    /// Parse one route with the isolated configuration root of this host.
    fn parse(&self, route: &[&str]) -> Result<ArgMatches, Box<dyn Error>> {
        let root = self.root.path().join("config");
        let args = ["ix".into(), "--config-root".into(), root.into_os_string()]
            .into_iter()
            .chain(route.iter().map(OsString::from));
        let mut parsed = crate::routes::command().try_get_matches_from(args)?;
        while let Some((_, child)) = parsed.remove_subcommand() {
            parsed = child;
        }
        Ok(parsed)
    }

    fn inputs(&self, args: &ArgMatches) -> Result<Inputs, HostError> {
        let mut inputs = Inputs::resolve(args)?;
        inputs.development_root = self.root.path().join("dev");
        inputs.hosts = vec!["example.test".to_owned()];
        Ok(inputs)
    }

    fn catalog(&self) -> Result<Catalog, Box<dyn Error>> {
        let args = self.parse(&["local", "list"])?;
        Ok(Catalog::open(&self.inputs(&args)?.roots)?)
    }

    fn on_cluster<T>(
        &self,
        work: impl FnOnce(&Providers<'_, '_, Host>) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        let locks = self.root.path().join("locks");
        let cluster = Cluster::connect(
            &self.host,
            Target::try_new(Some("example".as_ref()))?,
            Environment {
                docker_context: None,
                docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
                kubeconfig: None,
                lock_root: &locks,
            },
        )?;
        work(&Providers {
            executor: &self.host,
            cluster: &cluster,
            api: &|_| Ok(Box::new(self.api.clone())),
            environment: &|name| (name == "FIRST_PASSWORD").then_some(self.password?.into()),
            token: &|| Ok(self.token.map(SecretValue::new)),
            interactive: false,
        })
    }

    fn up(&self, options: &[&str]) -> Ran {
        self.deploy(&[&["--from-source"], options].concat())
    }

    fn deploy(&self, options: &[&str]) -> Ran {
        let args = self.parse(&[&["local", "up"], options].concat())?;
        let selected = Selected::deployment(&args)?;
        let inputs = self.inputs(&args)?;
        let request = Request {
            certificates: Duration::from_secs(1),
            options: ix_deploy::LiveOptions {
                watchers: inputs.watchers,
                rollout: Duration::from_secs(5),
            },
            continue_on_error: args.get_flag("continue-on-error"),
            json: args.get_flag("json"),
        };
        Ok(Streams::capture(|output| {
            self.on_cluster(|providers| {
                live::deploy(
                    (providers, &self.tunnel),
                    &inputs,
                    &selected,
                    &self.registry,
                    &request,
                    output,
                )
            })
        }))
    }

    fn halt(&self, names: &[&str]) -> Ran {
        let args = self.parse(&["local", "halt"])?;
        let watchers = self.inputs(&args)?.watchers;
        let catalog = self.catalog()?;
        let names = names.iter().map(ToString::to_string).collect::<Vec<_>>();
        let complete = names.is_empty();
        Ok(Streams::capture(|output| {
            let releases =
                halt::catalog_releases(&catalog, &self.registry, &names, complete, output)?;
            self.on_cluster(|providers| {
                halt::halt(
                    providers,
                    &Selection {
                        names,
                        complete,
                        releases,
                    },
                    ix_deploy::LiveOptions {
                        watchers,
                        rollout: Duration::from_secs(5),
                    },
                    output,
                )
            })
        }))
    }
}

fn place(text: &str, needle: &str) -> Result<usize, Box<dyn Error>> {
    text.find(needle)
        .ok_or_else(|| format!("{needle} is missing in:\n{text}").into())
}

#[test]
#[trace("FR-162-AC-1", "FR-162-AC-3", "FR-107-AC-1")]
fn a_live_deployment_shows_its_phases_and_prints_only_rendered_addresses() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[WORKLOAD, INGRESS])?;
    fixture.checkout("second", &[CONFIG])?;
    let (exit, stdout, stderr) = fixture.up(&["first", "second"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let order = [
        "first: deployment queued",
        "second: deployment queued",
        "first: secrets running",
        "first: install running",
        "first: readiness done",
        "second: secrets running",
        "second: readiness done",
    ]
    .iter()
    .map(|line| place(&stderr, line))
    .collect::<Result<Vec<_>, _>>()?;
    assert!(order.is_sorted(), "{stderr}");
    // The synthetic cluster has no certificates. The deployment continues with a warning.
    place(&stderr, "The cluster certificates are not verified")?;
    assert_eq!(
        stdout.matches("https://first.example.test").count(),
        1,
        "{stdout}"
    );
    assert_eq!(stdout.matches("http://first.plain.test").count(), 1);
    assert_eq!(stdout.matches("://").count(), 2, "{stdout}");
    place(&stdout, "apps/first: converged")?;

    fixture.api.take_writes();
    let (exit, stdout, stderr) = fixture.up(&["first", "second", "--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stderr}");
    let report: Value = serde_json::from_str(&stdout)?;
    for index in 0..2 {
        assert_eq!(
            report.pointer(&format!("/{index}/outcome")),
            Some(&json!("unchanged"))
        );
    }
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-162-AC-3", "FR-111-AC-1", "FR-111-AC-2")]
fn a_partial_deployment_fails_names_every_release_and_continues_on_retry() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[WORKLOAD, INGRESS])?;
    fixture.checkout("third", &[CONFIG])?;
    let names = ["first", "second", "third"];
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, stderr) = fixture.up(&names)?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: converged")?;
    place(&stdout, "apps/second: ")?;
    place(&stdout, "apps/third: unstarted")?;
    assert!(!stdout.contains("://"), "{stdout}");
    place(&stderr, "second: readiness failed")?;
    place(&stderr, "third: deployment cancelled")?;
    place(&stderr, "2 of 3 release(s) did not converge")?;

    // The committed releases stay and only the rest is attempted again.
    let (exit, stdout, _) =
        fixture.up(&[&names[..], &["--continue-on-error", "--json"]].concat())?;
    assert_eq!(exit?, ExitCode::from(1));
    let report: Value = serde_json::from_str(&stdout)?;
    let outcomes = report
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("outcome")?.as_str())
        .collect::<Vec<_>>();
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes.first(), Some(&"unchanged"));
    assert_eq!(outcomes.last(), Some(&"converged"));
    Ok(())
}

#[test]
#[trace("FR-162-AC-3")]
fn an_interrupted_deployment_reports_and_exits_as_interrupted() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture
        .host
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (exit, stdout, _) = fixture.up(&["first"])?;
    let error = exit.err().ok_or("the deployment was not interrupted")?;
    assert_eq!(error.exit_code(), ExitCode::from(130));
    assert_eq!(stdout, "");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

fn cataloged(fixture: &mut Fixture, entries: &[&str]) -> Test {
    fixture.registry.archive = umbrella(&[("first", CONFIG), ("second", CONFIG)])?;
    let digest = sha256(&manifest(&fixture.registry.archive));
    let charts = entries
        .iter()
        .map(|entry| chart(entry, &digest))
        .collect::<Result<Vec<_>, _>>()?;
    fixture.registry.charts.replace(charts);
    Ok(())
}

fn resolved(fixture: &Fixture, names: &[&str]) -> Result<(Vec<String>, String), Box<dyn Error>> {
    let names = names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let catalog = fixture.catalog()?;
    let (releases, _, stderr) = Streams::capture(|output| {
        halt::catalog_releases(
            &catalog,
            &fixture.registry,
            &names,
            names.is_empty(),
            output,
        )
    });
    let line = |key: &ReleaseKey| format!("{}/{}", key.namespace(), key.name().as_str());
    Ok((releases?.iter().map(line).collect(), stderr))
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-2", "FR-162-AC-7")]
fn a_halt_selects_each_release_once_in_dependent_order() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &[
            "service/store@1.0.0#system",
            "service/identity@1.0.0#auth",
            "app/suite@1.0.0#apps",
            "service/first@1.0.0#apps",
            "service/extra@1.0.0#custom",
        ],
    )?;
    let (releases, stderr) = resolved(&fixture, &["suite", "first"])?;
    assert_eq!(releases, ["apps/suite", "apps/first", "apps/second"]);
    assert_eq!(stderr, "");
    let (releases, _) = resolved(&fixture, &[])?;
    assert_eq!(
        releases,
        [
            "apps/first",
            "apps/suite",
            "apps/second",
            "auth/identity",
            "system/store",
            "custom/extra",
        ]
    );
    // The recorded catalog and the stored package serve every later selection.
    assert_eq!(fixture.registry.reads.get(), 1);
    fixture.registry.unavailable.set(true);
    assert_eq!(resolved(&fixture, &["suite"])?.0.len(), 3);
    assert!(resolved(&fixture, &["missing"]).is_err());
    assert_eq!(fixture.registry.reads.get(), 1);
    fs::remove_dir_all(
        fixture
            .inputs(&fixture.parse(&["local", "list"])?)?
            .roots
            .cache()
            .join("deployments/charts"),
    )?;
    let (releases, stderr) = resolved(&fixture, &["suite"])?;
    assert_eq!(releases, ["apps/suite"]);
    place(&stderr, "Older child releases of suite are not selected")?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-3", "FR-161-AC-5")]
fn a_halt_removes_the_selected_releases_and_reports_absent_ones() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("other", &[CONFIG])?;
    cataloged(
        &mut fixture,
        &["app/suite@1.0.0#apps", "service/other@1.0.0#apps"],
    )?;
    assert_eq!(fixture.up(&["first", "other"])?.0?, ExitCode::SUCCESS);
    fixture.api.state().insert(
        "/api/v1/namespaces/apps/persistentvolumeclaims/data",
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "data"}}),
    );

    let (exit, stdout, stderr) = fixture.halt(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    for line in [
        "apps/suite  — absent",
        "apps/first  — removed",
        "apps/second  — absent",
        "Halted 3 release(s).",
    ] {
        place(&stdout, line)?;
    }
    {
        let state = fixture.api.state();
        assert!(
            state
                .get("/api/v1/namespaces/apps/configmaps/first")
                .is_none()
        );
        assert!(
            state
                .get("/api/v1/namespaces/apps/configmaps/other")
                .is_some()
        );
        assert!(
            state
                .get("/api/v1/namespaces/apps/persistentvolumeclaims/data")
                .is_some()
        );
    }

    let (exit, stdout, _) = fixture.halt(&[])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "apps/other  — removed")?;
    place(&stdout, "Deleted 1 persistent volume claim(s).")?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-2", "FR-161-AC-6")]
fn an_unconfirmed_or_ambiguous_halt_has_no_effect() -> Test {
    let fixture = Fixture::new()?;
    for (route, expected) in [
        (&["all", "first", "--yes"][..], DeployErrorCode::Invalid),
        (&["--from-source", "--yes"], DeployErrorCode::Unavailable),
        (&["all", "--src", "--yes"], DeployErrorCode::Unavailable),
        // The test process has no terminal.
        (&[], DeployErrorCode::Unavailable),
        (&["all"], DeployErrorCode::Unavailable),
    ] {
        for spelling in [&["down"][..], &["local", "halt"]] {
            let args = fixture.parse(&[spelling, route].concat())?;
            let (result, stdout, _) = Streams::capture(|output| halt::run(&args, output));
            assert!(
                matches!(&result, Err(HostError::Deployment(error)) if error.code() == expected),
                "{route:?}"
            );
            assert_eq!(stdout, "");
        }
    }
    let selection = Selection {
        names: vec!["all".to_owned()],
        complete: true,
        releases: vec![ReleaseKey::new(
            ix_deploy::ReleaseName::try_new("first")?,
            Namespace::try_new("apps")?,
        )],
    };
    let (confirmed, stdout, stderr) = Streams::capture(|output| halt::confirm(&selection, output));
    assert!(!confirmed?);
    place(&stdout, "apps/first")?;
    place(&stdout, "1 release(s) will be uninstalled.")?;
    place(&stderr, "No releases uninstalled.")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-4", "FR-162-AC-7")]
fn a_list_groups_filters_and_warns_when_nothing_matches() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &[
            "service/zebra@2.0.0#apps",
            "service/alpha@1.0.0#apps",
            "app/suite@3.0.0#apps",
        ],
    )?;
    if let Some(chart) = fixture.registry.charts.borrow_mut().first_mut() {
        chart.metadata.category = Some("data".to_owned());
        chart.metadata.tags = vec!["store".to_owned()];
    }
    let catalog = fixture.catalog()?;
    let shown = |filters: Filters<'_>| -> Result<String, Box<dyn Error>> {
        let found = catalog.load(&fixture.registry, DiscoveryMode::CacheFirst)?;
        let (exit, stdout, _) = Streams::capture(|output| catalog::show(&found, &filters, output));
        assert_eq!(exit?, ExitCode::SUCCESS);
        Ok(stdout)
    };
    let none = || Filters {
        role: None,
        category: None,
        tag: None,
    };
    let all = shown(none())?;
    let order = ["data", "zebra", "alpha", "suite"]
        .iter()
        .map(|name| place(&all, name))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(order.is_sorted(), "{all}");
    place(&all, "3 deployable(s). The catalog is current.")?;
    let services = shown(Filters {
        role: Some(DeployableRole::Service),
        tag: Some("core"),
        ..none()
    })?;
    assert!(services.contains("alpha"));
    assert!(!services.contains("zebra") && !services.contains("suite"));
    let empty = shown(Filters {
        category: Some("data"),
        tag: Some("core"),
        ..none()
    })?;
    place(&empty, "No deployables found.")?;
    // Only the first of these reads reached the registry.
    assert_eq!(fixture.registry.reads.get(), 1);
    Ok(())
}

#[test]
#[trace("FR-162-AC-5")]
fn a_refresh_shows_changed_versions_and_keeps_the_former_catalog_on_failure() -> Test {
    let mut fixture = Fixture::new()?;
    let catalog = fixture.catalog()?;
    let refreshed = |fixture: &Fixture| -> Result<String, Box<dyn Error>> {
        let found = catalog.load(&fixture.registry, DiscoveryMode::Refresh)?;
        let (exit, stdout, _) = Streams::capture(|output| catalog::show_changes(&found, output));
        assert_eq!(exit?, ExitCode::SUCCESS);
        Ok(stdout)
    };
    cataloged(&mut fixture, &["service/alpha@1.0.0#apps"])?;
    place(&refreshed(&fixture)?, "service:alpha  — (new) 1.0.0")?;
    place(
        &refreshed(&fixture)?,
        "Registry up to date. 1 deployable(s).",
    )?;
    cataloged(
        &mut fixture,
        &["service/alpha@1.1.0#apps", "app/suite@3.0.0#apps"],
    )?;
    let changed = refreshed(&fixture)?;
    place(&changed, "service:alpha  — 1.0.0 -> 1.1.0")?;
    place(&changed, "app:suite  — (new) 3.0.0")?;
    place(&changed, "Refreshed: 2 chart(s) updated.")?;
    fixture.registry.unavailable.set(true);
    assert!(refreshed(&fixture).is_err());
    let kept = catalog.load(&fixture.registry, DiscoveryMode::Offline)?;
    assert_eq!(kept.charts.len(), 2);
    Ok(())
}

/// Keyring with one stored registry token that counts its reads.
#[derive(Default)]
struct Vault(Cell<usize>);

impl Keyring for &Vault {
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.0.set(self.0.get() + 1);
        Ok(Some(SecretValue::new("stored")))
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(Presence::Present)
    }

    fn set(&self, _: &CredentialAddress, _: &SecretValue) -> Result<(), SecretsError> {
        Ok(())
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        Ok(DeleteStatus::AlreadyAbsent)
    }
}

#[test]
#[trace("FR-162-AC-7")]
fn the_registry_token_comes_from_the_first_set_source() -> Test {
    const NAMES: [&str; 5] = [
        "IX_GHCR_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GHCR_TOKEN",
        "CR_PAT",
    ];
    let root = TempDir::new()?;
    let vault = Vault::default();
    let resolve = |own: Option<&'static str>, compatible| -> Result<_, Box<dyn Error>> {
        let session = Session::new(
            BackendMode::Keyring,
            &vault,
            AgeStores::new(root.path().to_owned(), None),
            |name: &str| (name == "IX_GHCR_TOKEN").then_some(own?.into()),
        );
        let tokens = RegistryTokens {
            session: &session,
            compatible,
        };
        tokens.registry_credential(&GhcrOrganization::try_new("agent-ix")?)?;
        Ok(tokens
            .token()?
            .map(|token| token.expose_secret().to_owned()))
    };
    assert_eq!(resolve(Some("own"), unread)?.as_deref(), Some("own"));
    assert_eq!(
        resolve(None, || Ok(Some(SecretValue::new(" compatible \n"))))?.as_deref(),
        Some("compatible")
    );
    assert_eq!(vault.0.get(), 0);
    assert_eq!(resolve(None, || Ok(None))?.as_deref(), Some("stored"));
    for (index, first) in NAMES.iter().enumerate().skip(1) {
        let set = NAMES.get(index..).ok_or("no names")?;
        let found =
            crate::secrets::compatible_ghcr_value(|name| set.contains(&name).then(|| name.into()))?;
        assert_eq!(found.as_ref().map(SecretValue::expose_secret), Some(*first));
    }
    Ok(())
}

/// A lower source that must not be read while a higher one is set.
fn unread() -> Result<Option<SecretValue>, SecretsError> {
    Err(ix_secrets::SecretsErrorCode::EnvironmentInvalid.into())
}

#[test]
#[trace("FR-113-AC-1", "FR-113-AC-3")]
fn a_chart_secret_comes_from_the_environment_and_is_never_shown() -> Test {
    const SENTINEL: &str = "synthetic-password";
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fs::write(
        fixture.root.path().join("dev/first/ix-local.secrets.yaml"),
        "secrets:\n  - name: first\n    keys:\n      - secretKey: password\n        env: FIRST_PASSWORD\n        prompt: Password\n",
    )?;
    // Without a value or a terminal the plan stops before its first effect.
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    let error = exit.err().ok_or("the plan was not refused")?;
    assert!(error.to_string().contains("apps/first"), "{error}");
    assert_eq!(stdout, "");
    assert!(!stderr.contains("running"), "{stderr}");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    fixture.password = Some(SENTINEL);
    let (exit, stdout, stderr) = fixture.up(&["first", "--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(
        fixture
            .api
            .state()
            .get("/api/v1/namespaces/apps/secrets/first")
            .is_some()
    );
    assert!(!stdout.contains(SENTINEL) && !stderr.contains(SENTINEL));
    Ok(())
}

#[test]
#[trace("FR-129-AC-3", "FR-129-AC-4")]
fn a_deployment_carries_and_confirms_only_the_recorded_exposure() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[CONFIG])?;
    let revisions = |fixture: &Fixture, name: &str| {
        let state = fixture.api.state();
        (1..9)
            .take_while(|number| {
                let secret = format!("sh.helm.release.v1.{name}.v{number}");
                state
                    .get(&format!("/api/v1/namespaces/apps/secrets/{secret}"))
                    .is_some()
            })
            .count()
    };
    let calls = |fixture: &Fixture| std::mem::take(&mut *fixture.tunnel.calls.borrow_mut());
    assert_eq!(fixture.up(&["first", "second"])?.0?, ExitCode::SUCCESS);
    assert_eq!(
        calls(&fixture),
        [
            "prepare first",
            "prepare second",
            "finish first",
            "finish second"
        ]
    );

    // A refused route stops the deployment before Helm and confirms what was prepared.
    fixture.api.take_writes();
    let values = json!({"ix-service": {"ingress": {"exposeOnTunnel": true}}});
    fixture.tunnel.values.insert("first", values);
    fixture.tunnel.failing = Some("prepare second");
    let (exit, stdout, _) = fixture.up(&["first", "second"])?;
    let refused = exit.err().ok_or("the deployment was not refused")?;
    assert!(matches!(refused, HostError::Tunnel(_)), "{refused}");
    assert_eq!(stdout, "");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    assert_eq!(
        calls(&fixture),
        ["prepare first", "prepare second", "finish first"]
    );

    // The exposure values reach only their release and stay part of its intent.
    fixture.tunnel.failing = None;
    for _ in 0..2 {
        assert_eq!(fixture.up(&["first", "second"])?.0?, ExitCode::SUCCESS);
        assert_eq!(revisions(&fixture, "first"), 2);
        assert_eq!(revisions(&fixture, "second"), 1);
    }
    fixture.tunnel.failing = Some("finish first");
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: unchanged")?;
    place(
        &stderr,
        "The tunnel exposure of apps/first is not confirmed",
    )?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-8")]
fn an_exposure_follows_only_a_complete_deployment() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[WORKLOAD])?;
    let exposed = |fixture: &Fixture| {
        let calls = std::mem::take(&mut *fixture.tunnel.calls.borrow_mut());
        calls
            .into_iter()
            .filter(|call| call.starts_with("expose"))
            .collect::<Vec<_>>()
    };
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, _) = fixture.up(&["first", "second", "--expose"])?;
    assert_eq!(exit?, ExitCode::from(1));
    assert!(!stdout.contains("public.test"));
    assert_eq!(exposed(&fixture), [] as [String; 0]);

    let (exit, stdout, _) = fixture.up(&["first", "--expose"])?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    place(&stdout, "https://first.public.test")?;
    assert_eq!(exposed(&fixture), ["expose first"]);

    fixture.tunnel.failing = Some("expose first");
    let (exit, stdout, stderr) = fixture.up(&["first", "--expose"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: unchanged")?;
    place(&stderr, "The release is deployed but not exposed")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-8", "FR-123-AC-4")]
fn this_distribution_refuses_an_exposure_before_cluster_access() -> Test {
    let fixture = Fixture::new()?;
    for (route, unadmitted) in [
        (&["up", "first", "--expose"][..], true),
        (&["up", "first", "second", "--expose"], true),
        (&["up", "first", "--expose", "--src"], false),
    ] {
        let args = fixture.parse(route)?;
        let (result, stdout, _) = Streams::capture(|output| super::run(&args, output));
        match result {
            Err(HostError::Tunnel(error)) => {
                assert!(unadmitted);
                assert_eq!(error.code(), ix_tunnel::ErrorCode::Unadmitted);
            }
            Err(HostError::Deployment(error)) => {
                assert!(!unadmitted);
                assert_eq!(error.code(), DeployErrorCode::Invalid);
            }
            other => return Err(format!("unexpected result: {other:?}").into()),
        }
        assert_eq!(stdout, "");
    }
    Ok(())
}

#[test]
#[trace(
    "FR-162-AC-1",
    "FR-162-AC-7",
    "FR-107-AC-3",
    "FR-113-AC-3",
    "FR-161-AC-1"
)]
fn an_image_umbrella_shows_its_children_and_pulls_with_the_stored_token() -> Test {
    const TOKEN: &str = "synthetic-registry-token";
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    let private = WORKLOAD
        .replace(
            "      containers:",
            "      imagePullSecrets:\n        - name: ghcr-creds\n      containers:",
        )
        .replace("image: NAME:1", "image: ghcr.io/agent-ix/NAME:1");
    fixture.registry.archive = umbrella(&[("first", WORKLOAD), ("second", &private)])?;
    let digest = sha256(&manifest(&fixture.registry.archive));
    fixture
        .registry
        .charts
        .replace(vec![chart("app/suite@1.0.0#apps", &digest)?]);

    // Without a token the pull Secret has no source, and nothing is written.
    let (exit, _, _) = fixture.deploy(&["suite"])?;
    assert!(matches!(exit, Err(HostError::Deployment(_))));
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    fixture.token = Some(TOKEN);
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, stderr) = fixture.deploy(&["suite"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stderr, "suite/first: readiness done")?;
    place(&stderr, "suite/second: readiness failed")?;
    assert!(
        fixture
            .api
            .state()
            .get("/api/v1/namespaces/apps/secrets/ghcr-creds")
            .is_some()
    );
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));
    // The recorded catalog and the stored package served the second plan.
    assert_eq!(fixture.registry.reads.get(), 1);

    let (exit, stdout, _) = fixture.halt(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "apps/suite  — removed")?;
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Live apply, recovery and halt through the request gate and a synthetic API.
//!
//! Every scenario runs with a synthetic Helm client. Set `IX_TEST_HELM` to the absolute
//! path of a Helm 3 or Helm 4 binary to run the ignored test, which repeats them with
//! the real client.

mod inputs;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiConnection, ApiReadiness, Cluster, CommandRequest, CommandResult, Context, Environment,
    Executor, Program, Target,
};
use ix_secrets::SecretValue;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::kube::Api;
use super::synthetic_helm::{self, with_state};
use super::{CHART, Test, cluster_reply, planned_for, write};
use crate::*;

const APPS: &str = "/api/v1/namespaces/apps";
const DEPLOYMENT: &str = "/apis/apps/v1/namespaces/apps/deployments/demo";
const REVISION: &str = "/api/v1/namespaces/apps/secrets/sh.helm.release.v1.demo";
const HELM: &str = "IX_TEST_HELM";

/// Image identities that the synthetic Docker daemon and kind nodes report.
#[derive(Default)]
struct Images {
    /// Configuration digest of the last build.
    built: Option<char>,
    /// The daemon names images by another digest than the node runtime.
    manifest_store: bool,
    loaded: Option<char>,
}

fn digest(fill: char) -> String {
    format!("sha256:{}", fill.to_string().repeat(64))
}

struct Host {
    /// Real Helm binary, or the synthetic client.
    helm: Option<PathBuf>,
    images: Mutex<Images>,
    /// Digest that the next `make build` produces.
    build: Mutex<char>,
    calls: Mutex<Vec<String>>,
    start: Instant,
    elapsed: AtomicU64,
    cancelled: AtomicBool,
}

impl Host {
    fn helm(&self, args: &[&str], config: Option<&OsStr>) -> io::Result<CommandResult> {
        if let Some(binary) = &self.helm {
            let mut cache = config.unwrap_or_default().to_owned();
            cache.push(".cache");
            let output = Command::new("timeout")
                .arg("30")
                .arg(binary)
                .args(args)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("KUBECONFIG", config.unwrap_or_default())
                .env("KUBECACHEDIR", cache)
                .output()?;
            if std::env::var_os("IX_TEST_VERBOSE").is_some() && !output.stderr.is_empty() {
                eprintln!("{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            }
            return Ok(CommandResult {
                code: output.status.code(),
                stdout: output.stdout,
            });
        }
        let config = Path::new(config.unwrap_or_default());
        let result = match args {
            ["version", ..] => Ok("v3.19.0+fixture".to_owned()),
            ["template", _, chart, ..] => synthetic_helm::template(Path::new(chart)),
            ["upgrade", ..] => synthetic_helm::upgrade(args, config).map(|()| String::new()),
            ["uninstall", ..] => synthetic_helm::uninstall(args, config).map(|()| String::new()),
            _ => Err("unsupported command".into()),
        };
        Ok(CommandResult {
            code: Some(i32::from(result.is_err())),
            stdout: result.unwrap_or_default().into_bytes(),
        })
    }

    fn provider(&self, program: Program, args: &[&str]) -> Option<String> {
        let mut images = self.images.lock().unwrap_or_else(PoisonError::into_inner);
        match (program, args) {
            (Program::Make, ["-C", _, "build", ..]) => {
                images.built = Some(*self.build.lock().unwrap_or_else(PoisonError::into_inner));
                Some(String::new())
            }
            (Program::Docker, ["image", "inspect", ..]) => images
                .built
                .map(|built| digest(if images.manifest_store { 'f' } else { built })),
            (Program::Docker, ["exec", _, "crictl", ..]) => {
                let rows = images
                    .loaded
                    .map(|loaded| {
                        json!({"id": digest(loaded), "repoTags": ["docker.io/library/demo:dev"]})
                    })
                    .into_iter()
                    .collect::<Vec<_>>();
                Some(json!({ "images": rows }).to_string())
            }
            (Program::Docker, ["image", "save", "--output", path, ..]) => {
                let manifest = json!([{
                    "Config": format!("blobs/sha256/{}", images.built?.to_string().repeat(64)),
                    "RepoTags": ["demo:dev"], "Layers": [],
                }])
                .to_string();
                let mut archive = tar::Builder::new(fs::File::create(path).ok()?);
                let mut header = tar::Header::new_gnu();
                header.set_size(manifest.len().try_into().ok()?);
                header.set_cksum();
                archive
                    .append_data(&mut header, "manifest.json", manifest.as_bytes())
                    .ok()?;
                archive.finish().ok()?;
                Some(String::new())
            }
            (Program::Kind, ["load", "image-archive", path, ..]) => {
                fs::metadata(path).ok()?;
                images.loaded = images.built;
                Some(String::new())
            }
            _ => cluster_reply(program, args),
        }
    }
}

impl Executor for Host {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, ix_cluster::Error> {
        self.check_cancelled()?;
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap_or_default())
            .collect::<Vec<_>>();
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("{:?} {}", request.program, args.join(" ")));
        if request.program == Program::Helm {
            return self.helm(&args, request.kubeconfig).map_err(|_| {
                ix_cluster::Error::new(ix_cluster::ErrorCode::Provider, "no fixture Helm")
            });
        }
        let reply = self.provider(request.program, &args);
        Ok(CommandResult {
            code: Some(i32::from(reply.is_none())),
            stdout: reply.unwrap_or_default().into_bytes(),
        })
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, ix_cluster::Error> {
        Ok(ApiConnection::Connected)
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, ix_cluster::Error> {
        Ok(ApiReadiness::Ready)
    }

    fn check_cancelled(&self) -> Result<(), ix_cluster::Error> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(ix_cluster::Error::new(
                ix_cluster::ErrorCode::Interrupted,
                "canceled",
            ))
        } else {
            Ok(())
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.elapsed.load(Ordering::Relaxed))
    }

    fn pause(&self, duration: Duration) {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.elapsed.fetch_add(millis, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Sources {
    environment: BTreeMap<String, String>,
    token: Option<String>,
    lookups: Vec<String>,
}

impl CredentialSource for Sources {
    fn environment(&mut self, name: &str) -> Result<Option<SecretValue>, DeployError> {
        self.lookups.push(name.to_owned());
        Ok(self
            .environment
            .get(name)
            .map(|value| SecretValue::new(&**value)))
    }

    fn prompt(&mut self, question: &str) -> Result<Option<SecretValue>, DeployError> {
        self.lookups.push(format!("prompt {question}"));
        Ok(None)
    }

    fn registry_token(&mut self) -> Result<Option<SecretValue>, DeployError> {
        self.lookups.push("registry".to_owned());
        Ok(self.token.as_deref().map(SecretValue::new))
    }
}

#[derive(Default)]
struct Events(Vec<DeployEvent>);

impl DeployProgress for Events {
    fn event(&mut self, event: DeployEvent) {
        self.0.push(event);
    }
}

/// One operator host with its checkouts and a synthetic cluster.
struct Fixture {
    root: TempDir,
    host: Host,
    api: Api,
    sources: Sources,
    events: Events,
}

impl Fixture {
    fn new(helm: Option<&Path>) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            root: TempDir::new()?,
            host: Host {
                helm: helm.map(Path::to_owned),
                images: Mutex::default(),
                build: Mutex::new('1'),
                calls: Mutex::default(),
                start: Instant::now(),
                elapsed: AtomicU64::new(0),
                cancelled: AtomicBool::new(false),
            },
            api: Api::new(),
            sources: Sources::default(),
            events: Events::default(),
        })
    }

    /// Write the templates of one service checkout, replacing earlier ones.
    fn chart(&self, service: &str, templates: &[(&str, &str)]) -> io::Result<()> {
        let chart = self.root.path().join(format!("dev/{service}/helm"));
        write(&chart.join("Chart.yaml"), CHART)?;
        write(&chart.join("values.yaml"), "value: default\n")?;
        let directory = chart.join("templates");
        if directory.exists() {
            fs::remove_dir_all(&directory)?;
        }
        for (name, text) in templates {
            write(&directory.join(format!("{name}.yaml")), text)?;
        }
        Ok(())
    }

    fn session<T>(
        &mut self,
        work: impl FnOnce(&mut LiveSession<'_, '_, Host>, &Host, &str) -> Result<T, DeployError>,
    ) -> Result<T, Box<dyn std::error::Error>> {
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
        let bound = cluster.deployment_context()?;
        let guard = cluster.guard_deployment(&bound)?;
        let mut session = LiveSession::new(
            LiveParts {
                executor: &self.host,
                cluster: &cluster,
                guard: &guard,
                api: &self.api,
                credentials: &mut self.sources,
                progress: &mut self.events,
            },
            LiveOptions {
                watchers: NonZeroUsize::new(4).ok_or("no watcher")?,
                rollout: Duration::from_secs(10),
            },
        );
        Ok(work(&mut session, &self.host, &bound.identity())?)
    }

    /// Plan and apply source checkouts as one invocation.
    fn apply(&mut self, services: &[&str]) -> Result<Vec<ApplyReport>, Box<dyn std::error::Error>> {
        let (root, api) = (self.root.path().to_owned(), self.api.clone());
        self.session(|session, host, cluster| {
            let plan = planned_for(cluster, &root, services, |_| {})?;
            Helm::new(host)
                .prepare_apply(&api, plan)?
                .apply(session, true)
        })
    }

    fn halt(
        &mut self,
        services: &[(&str, &str)],
        claims: bool,
    ) -> Result<HaltReport, Box<dyn std::error::Error>> {
        let releases = services
            .iter()
            .map(|(name, namespace)| {
                Ok(ReleaseKey::new(
                    ReleaseName::try_new(name)?,
                    ix_discovery::Namespace::try_new(namespace)?,
                ))
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        self.session(|session, _, _| session.halt(&releases, claims))
    }

    fn calls(&self, program: &str) -> Vec<String> {
        let calls = self
            .host
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        calls
            .iter()
            .filter(|call| call.starts_with(program))
            .cloned()
            .collect()
    }
}

fn outcomes(reports: &[ApplyReport]) -> Vec<Outcome> {
    reports.iter().map(|report| report.outcome).collect()
}

fn text<'v>(object: Option<&'v Value>, pointer: &str) -> Option<&'v str> {
    object?.pointer(pointer)?.as_str()
}

const CONFIG: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\ndata:\n  mode: first\n  former: value\n";
const OLD: &str =
    "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: old\ndata:\n  kept: \"no\"\n";

fn workload(name: &str, image: &str) -> String {
    format!(
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  selector:\n    matchLabels:\n      app: {name}\n  template:\n    metadata:\n      labels:\n        app: {name}\n    spec:\n      containers:\n        - name: main\n          image: {image}\n"
    )
}

fn hook(name: &str, phases: &str, policy: &str) -> String {
    format!(
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: {name}\n  annotations:\n    helm.sh/hook: {phases}\n    helm.sh/hook-delete-policy: {policy}\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n        - name: main\n          image: job\n"
    )
}

fn converges_and_upgrades(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[
            ("config", CONFIG),
            ("old", OLD),
            ("workload", &workload("demo", "demo:1")),
        ],
    )?;
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
    {
        let state = fixture.api.state();
        assert_eq!(
            state.paths(),
            [
                "/api/v1/namespaces/apps",
                "/api/v1/namespaces/apps/configmaps/old",
                "/api/v1/namespaces/apps/configmaps/settings",
                DEPLOYMENT,
            ]
        );
        let label = text(
            state.get(&format!("{REVISION}.v1")),
            "/metadata/labels/ix.agent-ix.org~1intent",
        )
        .unwrap_or_default();
        assert_eq!(label.len(), 45, "{label}");
    }

    // An equal retry changes nothing.
    fixture.api.take_writes();
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Unchanged]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    let changed = CONFIG
        .replace("first", "second")
        .replace("  former: value\n", "");
    fixture.chart(
        "demo",
        &[
            ("config", &changed),
            ("workload", &workload("demo", "demo:2")),
        ],
    )?;
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(2));
    let state = fixture.api.state();
    assert_eq!(
        state.paths(),
        [
            "/api/v1/namespaces/apps",
            "/api/v1/namespaces/apps/configmaps/settings",
            DEPLOYMENT,
        ]
    );
    let settings = state.get(&format!("{APPS}/configmaps/settings"));
    assert_eq!(text(settings, "/data/mode"), Some("second"));
    assert_eq!(
        text(
            state.get(DEPLOYMENT),
            "/spec/template/spec/containers/0/image"
        ),
        Some("demo:2")
    );
    assert_eq!(
        text(
            state.get(&format!("{REVISION}.v1")),
            "/metadata/labels/status"
        ),
        Some("superseded")
    );
    assert_eq!(state.unguarded, [] as [String; 0]);
    if helm.is_some() {
        // Only the real client removes a field that the new chart no longer has.
        assert_eq!(text(settings, "/data/former"), None);
    }
    Ok(())
}

fn keeps_objects_that_changed_after_their_observation(helm: Option<&Path>) -> Test {
    // Another writer replaces the object just before its patch arrives.
    let mut fixture = Fixture::new(helm)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.apply(&["demo"])?;
    fixture.chart("demo", &[("config", &CONFIG.replace("first", "second"))])?;
    let path = format!("{APPS}/configmaps/settings");
    let target = path.clone();
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == format!("PATCH {target}")
            && let Some(mut object) = state.remove(&target)
        {
            object["data"] = json!({"mode": "foreign"});
            state.insert(&target, object);
        }
    }));
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Failed]);
    fixture.api.state().interference = None;
    assert_eq!(
        text(fixture.api.state().get(&path), "/data/mode"),
        Some("foreign")
    );
    // The replacement still carries the ownership of this release, so a retry repairs it.
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    assert_eq!(
        text(fixture.api.state().get(&path), "/data/mode"),
        Some("second")
    );

    // Another writer occupies a name that was observed absent.
    let mut fixture = Fixture::new(helm)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    let target = path.clone();
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line.starts_with("POST ")
            && line.ends_with("/configmaps")
            && state.get(&target).is_none()
        {
            state.insert(
                &target,
                json!({"apiVersion": "v1", "kind": "ConfigMap",
                       "metadata": {"name": "settings"}, "data": {"mode": "foreign"}}),
            );
        }
    }));
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Failed]);
    fixture.api.state().interference = None;
    assert_eq!(
        text(fixture.api.state().get(&path), "/data/mode"),
        Some("foreign")
    );
    // The foreign object now refuses the whole plan before a write.
    fixture.api.take_writes();
    assert!(fixture.apply(&["demo"]).is_err());
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

fn refuses_a_render_that_differs_in_the_live_cluster(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[(
            "config",
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\ndata:\n  value: {{ randAlphaNum 8 | quote }}\n",
        )],
    )?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Failed]);
    assert_eq!(fixture.api.take_writes(), ["POST /api/v1/namespaces"]);
    Ok(())
}

fn runs_and_cleans_up_hooks(helm: Option<&Path>) -> Test {
    let jobs = "/apis/batch/v1/namespaces/apps/jobs";
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[
            ("config", CONFIG),
            (
                "clean",
                &hook(
                    "clean",
                    "pre-install",
                    "before-hook-creation,hook-succeeded",
                ),
            ),
            (
                "kept",
                &hook("kept", "post-install", "before-hook-creation"),
            ),
        ],
    )?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    let writes = fixture.api.take_writes();
    let job_writes = writes
        .iter()
        .filter(|write| write.contains("/jobs"))
        .collect::<Vec<_>>();
    // The cleanup before the first create of each hook never reaches the API.
    assert_eq!(
        job_writes,
        [
            &format!("POST {jobs}"),
            &format!("DELETE {jobs}/clean"),
            &format!("POST {jobs}"),
        ]
    );
    let state = fixture.api.state();
    assert!(state.get(&format!("{jobs}/clean")).is_none());
    assert!(state.get(&format!("{jobs}/kept")).is_some());
    assert_eq!(state.unguarded, [] as [String; 0]);
    drop(state);

    // Another writer replaces the hook before its cleanup.
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[("clean", &hook("clean", "pre-install", "hook-succeeded"))],
    )?;
    let target = format!("{jobs}/clean");
    let replaced = target.clone();
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        // The endpoint reads the hook again before it admits the deletion.
        if line == format!("GET {replaced}") {
            if let Some(object) = state.remove(&replaced) {
                state.insert(&replaced, object);
            }
        }
    }));
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Failed]);
    assert!(fixture.api.state().get(&target).is_some());

    // A failed hook of this release is replaced by the next attempt.
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[(
            "again",
            &hook("again", "pre-install,pre-upgrade", "before-hook-creation"),
        )],
    )?;
    fixture
        .api
        .state()
        .jobs
        .insert("again".to_owned(), "Failed");
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Failed]);
    fixture.api.state().jobs.clear();
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    assert_eq!(fixture.api.state().unguarded, [] as [String; 0]);
    Ok(())
}

fn halts_only_owned_objects(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    fixture.chart(
        "demo",
        &[
            ("config", CONFIG),
            ("old", OLD),
            (
                "last",
                &hook("last", "pre-delete", "before-hook-creation,hook-succeeded"),
            ),
        ],
    )?;
    let claim = "/api/v1/namespaces/apps/persistentvolumeclaims/data";
    let other = CHART.replace("apps", "other");
    write(
        &fixture.root.path().join("dev/other/helm/Chart.yaml"),
        &other,
    )?;
    write(
        &fixture.root.path().join("dev/other/helm/values.yaml"),
        "value: default\n",
    )?;
    write(
        &fixture
            .root
            .path()
            .join("dev/other/helm/templates/config.yaml"),
        CONFIG,
    )?;
    assert_eq!(
        outcomes(&fixture.apply(&["demo", "other"])?),
        [Outcome::Converged; 2]
    );
    {
        let mut state = fixture.api.state();
        for (name, namespace, volume) in [("data", "apps", "first"), ("data", "other", "second")] {
            let path = format!("/api/v1/namespaces/{namespace}/persistentvolumeclaims/{name}");
            let stored = state.insert(
                &path,
                json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                       "metadata": {"name": name}, "spec": {"volumeName": volume}}),
            );
            state.insert(
                &format!("/api/v1/persistentvolumes/{volume}"),
                json!({"apiVersion": "v1", "kind": "PersistentVolume", "metadata": {"name": volume},
                       "spec": {"claimRef": {"namespace": namespace, "name": name,
                                             "uid": stored.pointer("/metadata/uid")}},
                       "status": {"phase": "Released"}}),
            );
        }
        // Another owner took over one recorded name.
        let foreign = format!("{APPS}/configmaps/old");
        state.remove(&foreign);
        state.insert(
            &foreign,
            json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "old"}}),
        );
    }
    fixture.api.take_writes();
    let report = fixture.halt(
        &[("demo", "apps"), ("demo", "apps"), ("gone", "apps")],
        true,
    )?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(
        report
            .releases
            .iter()
            .map(|row| row.outcome)
            .collect::<Vec<_>>(),
        [
            HaltOutcome::Removed,
            HaltOutcome::Absent,
            HaltOutcome::Absent
        ]
    );
    assert_eq!(
        report
            .releases
            .first()
            .map(|row| row.kept.iter().map(ObjectKey::name).collect::<Vec<_>>()),
        Some(vec!["old"])
    );
    assert_eq!(report.claims.len(), 1);
    assert_eq!(report.volumes, ["first"]);
    let state = fixture.api.state();
    assert!(state.get(claim).is_none());
    assert_eq!(
        state.paths(),
        [
            "/api/v1/namespaces/apps",
            "/api/v1/namespaces/apps/configmaps/old",
            "/api/v1/namespaces/other",
            "/api/v1/namespaces/other/configmaps/settings",
            "/api/v1/namespaces/other/persistentvolumeclaims/data",
            "/api/v1/persistentvolumes/first",
            "/api/v1/persistentvolumes/second",
        ]
    );
    assert!(state.get(&format!("{REVISION}.v1")).is_none());
    assert_eq!(state.unguarded, [] as [String; 0]);
    let claimed = |volume: &str| {
        state
            .get(&format!("/api/v1/persistentvolumes/{volume}"))
            .is_some_and(|volume| volume.pointer("/spec/claimRef").is_some())
    };
    assert!(!claimed("first") && claimed("second"));
    Ok(())
}

fn recovers_failed_and_unfinished_revisions(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.apply(&["demo"])?;
    let path = format!("{REVISION}.v1");
    let change = |fixture: &Fixture, state: &str| -> Test {
        let secret = with_state(fixture.api.state().get(&path).ok_or("no revision")?, state)?;
        fixture.api.state().update(&path, |stored| *stored = secret);
        Ok(())
    };
    change(&fixture, "pending-upgrade")?;
    fixture.api.take_writes();
    let refused = fixture.apply(&["demo"]);
    assert!(
        refused.is_err_and(|error| error.to_string().contains("ix local halt demo")),
        "an unfinished revision names its recovery"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    change(&fixture, "failed")?;
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(2));
    Ok(())
}

type Scenario = fn(Option<&Path>) -> Test;

#[test]
#[trace("FR-160-AC-2", "FR-110-AC-1", "FR-112-AC-2", "FR-112-AC-4")]
fn a_release_installs_then_matches_then_upgrades_with_a_prune() -> Test {
    converges_and_upgrades(None)
}

#[test]
#[trace("FR-160-AC-4", "FR-112-AC-2", "FR-112-AC-4")]
fn a_changed_or_occupied_object_survives_the_apply() -> Test {
    keeps_objects_that_changed_after_their_observation(None)
}

#[test]
#[trace("FR-160-AC-5")]
fn another_live_render_writes_no_object() -> Test {
    refuses_a_render_that_differs_in_the_live_cluster(None)
}

#[test]
#[trace("FR-160-AC-6", "FR-112-AC-3")]
fn hooks_are_cleaned_up_only_under_their_own_identity() -> Test {
    runs_and_cleans_up_hooks(None)
}

#[test]
#[trace("FR-161-AC-3", "FR-161-AC-5")]
fn halt_removes_owned_objects_and_the_claims_of_its_namespaces() -> Test {
    halts_only_owned_objects(None)
}

#[test]
#[trace("FR-110-AC-2", "FR-161-AC-3")]
fn failed_and_unfinished_revisions_have_a_recovery() -> Test {
    recovers_failed_and_unfinished_revisions(None)
}

#[test]
#[ignore = "needs a Helm binary in IX_TEST_HELM"]
#[trace(
    "FR-160-AC-2",
    "FR-160-AC-4",
    "FR-160-AC-5",
    "FR-160-AC-6",
    "FR-161-AC-3"
)]
fn real_helm_passes_every_live_scenario() -> Test {
    let helm = std::env::var_os(HELM)
        .map(PathBuf::from)
        .ok_or("set IX_TEST_HELM to a Helm binary")?;
    let scenarios: [(&str, Scenario); 6] = [
        ("upgrade", converges_and_upgrades),
        (
            "conflicts",
            keeps_objects_that_changed_after_their_observation,
        ),
        ("render", refuses_a_render_that_differs_in_the_live_cluster),
        ("hooks", runs_and_cleans_up_hooks),
        ("halt", halts_only_owned_objects),
        ("recovery", recovers_failed_and_unfinished_revisions),
    ];
    for (name, scenario) in scenarios {
        scenario(Some(&helm)).map_err(|error| format!("{name}: {error}"))?;
    }
    Ok(())
}

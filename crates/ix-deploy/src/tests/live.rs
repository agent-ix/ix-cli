// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Live apply, recovery and halt through the request gate and a synthetic API.
//!
//! Every scenario runs with a synthetic Helm client. Set `IX_TEST_HELM` to the absolute
//! path of a Helm 3 or Helm 4 binary to run the ignored test, which repeats them with
//! the real client.

#[cfg(unix)]
mod events;
#[cfg(unix)]
mod halt;
#[cfg(unix)]
mod inputs;
#[cfg(unix)]
mod operator;
#[cfg(unix)]
mod preflight;
#[cfg(unix)]
mod restart_identity;
#[cfg(unix)]
mod shared;
#[cfg(unix)]
mod state;
#[cfg(unix)]
mod tunnel;
mod unsupported;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ix_cluster::{Cluster, Environment, ReleaseDegraded, ReleaseState, ReleaseUnknown, Target};
use ix_secrets::SecretValue;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{CHART, Test, planned_for, write};
use crate::synthetic::{Api, Host, with_state};
use crate::*;

const APPS: &str = "/api/v1/namespaces/apps";
const DEPLOYMENT: &str = "/apis/apps/v1/namespaces/apps/deployments/demo";
const REVISION: &str = "/api/v1/namespaces/apps/secrets/sh.helm.release.v1.demo";
const HELM: &str = "IX_TEST_HELM";
/// A local socket whose path is absolute on the test platform.
const DOCKER: &str = if cfg!(windows) {
    "unix://C:/synthetic/docker.sock"
} else {
    "unix:///synthetic/docker.sock"
};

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
            host: Host::new(helm),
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
                docker_host: Some(DOCKER.as_ref()),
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
                receipts: None,
                certificate_hosts: None,
                certificate_timeout: Duration::ZERO,
            },
            LiveOptions {
                watchers: NonZeroUsize::new(4).ok_or("no watcher")?,
                rollout: Duration::from_secs(10),
            },
        );
        Ok(work(
            &mut session,
            &self.host,
            &bound.identity().to_string(),
        )?)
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

    /// The states that an apply observes before its first effect, in plan order.
    fn states(
        &mut self,
        services: &[&str],
    ) -> Result<Vec<ReleaseState>, Box<dyn std::error::Error>> {
        let (root, api) = (self.root.path().to_owned(), self.api.clone());
        self.session(|session, host, cluster| {
            let plan = planned_for(cluster, &root, services, |_| {})?;
            let plan = Helm::new(host).prepare_apply(&api, plan)?;
            let states = session.preflight(&plan)?;
            Ok(plan
                .releases()
                .iter()
                .filter_map(|release| states.get(release.key()).copied())
                .collect())
        })
    }

    fn halt(
        &mut self,
        services: &[(&str, &str)],
        claims: bool,
    ) -> Result<HaltReport, Box<dyn std::error::Error>> {
        let releases = targets(services)?;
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

/// Halt targets of fixture checkouts, which all share the chart `demo`.
fn targets(services: &[(&str, &str)]) -> Result<Vec<HaltTarget>, Box<dyn std::error::Error>> {
    services
        .iter()
        .map(|(name, namespace)| {
            Ok(HaltTarget {
                key: ReleaseKey::new(
                    ReleaseName::try_new(name)?,
                    ix_discovery::Namespace::try_new(namespace)?,
                ),
                chart: "demo".to_owned(),
            })
        })
        .collect()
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

fn a_status_update_does_not_refuse_the_write(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    let other = "/apis/apps/v1/namespaces/apps/deployments/other";
    fixture.chart(
        "demo",
        &[
            ("main", &workload("demo", "demo:1")),
            ("other", &workload("other", "demo:1")),
        ],
    )?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    fixture.chart("demo", &[("main", &workload("demo", "demo:2"))])?;
    // The controller updates both objects between their observation and each write.
    let writes = [
        format!("POST {APPS}/secrets"),
        format!("PATCH {DEPLOYMENT}"),
        format!("DELETE {other}"),
    ];
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if writes.iter().any(|write| write == line) {
            for path in [DEPLOYMENT, other] {
                state.update(path, |object| {
                    object["status"]["conditions"] =
                        json!([{"type": "Available", "status": "True"}]);
                });
            }
        }
    }));
    let reports = fixture.apply(&["demo"]);
    fixture.api.state().interference = None;
    // The API double updates the status before every attempt, so the attempts run out.
    assert_eq!(outcomes(&reports?), [Outcome::Failed]);

    let mut late = [DEPLOYMENT, other].map(|path| (path, false));
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        for (path, updated) in &mut late {
            if !*updated && !line.starts_with("GET") && line.ends_with(*path) {
                *updated = true;
                state.update(path, |object| {
                    object["status"]["conditions"] = json!([]);
                });
            }
        }
    }));
    let reports = fixture.apply(&["demo"])?;
    fixture.api.state().interference = None;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    let state = fixture.api.state();
    assert_eq!(
        text(
            state.get(DEPLOYMENT),
            "/spec/template/spec/containers/0/image"
        ),
        Some("demo:2")
    );
    assert!(state.get(other).is_none());
    assert_eq!(state.unguarded, [] as [String; 0]);
    Ok(())
}

/// Templates with unquoted scalars that YAML 1.2 reads differently from Helm.
fn unquoted(mode: &str, cpu: &str, immutable: &str) -> [(&'static str, String); 2] {
    let workload = workload("demo", "demo:1");
    [
        ("config", format!("{CONFIG}{immutable}")),
        (
            "workload",
            format!(
                "{workload}          resources:\n            limits:\n              cpu: {cpu}\n      volumes:\n        - name: settings\n          configMap:\n            name: settings\n            defaultMode: {mode}\n"
            ),
        ),
    ]
}

fn installs_and_upgrades_unquoted_scalars(helm: Option<&Path>) -> Test {
    const MODE: &str = "/spec/template/spec/volumes/0/configMap/defaultMode";
    const CPU: &str = "/spec/template/spec/containers/0/resources/limits/cpu";
    let mut fixture = Fixture::new(helm)?;
    let mut apply = |mode, cpu, immutable| -> Result<_, Box<dyn std::error::Error>> {
        let templates = unquoted(mode, cpu, immutable);
        fixture.chart(
            "demo",
            &templates.each_ref().map(|(name, text)| (*name, &**text)),
        )?;
        let outcomes = outcomes(&fixture.apply(&["demo"])?);
        let state = fixture.api.state();
        let read = |path: &str, field| state.get(path)?.pointer(field).cloned();
        let settings = format!("{APPS}/configmaps/settings");
        Ok((
            outcomes,
            [
                read(DEPLOYMENT, MODE),
                read(DEPLOYMENT, CPU),
                read(&settings, "/immutable"),
            ],
        ))
    };
    let installed = apply("0755", "1.0", "")?;
    assert_eq!(installed.0, [Outcome::Converged]);
    assert_eq!(installed.1, [Some(json!(493)), Some(json!(1)), None]);
    let upgraded = apply("0644", "2.0", "immutable: yes\n")?;
    assert_eq!(upgraded.0, [Outcome::Converged]);
    let current = [Some(json!(420)), Some(json!(2)), Some(json!(true))];
    assert_eq!(upgraded.1, current);
    if helm.is_none() {
        // The synthetic client sends another mode than this one.
        let refused = apply("0700", "2.0", "immutable: yes\n")?;
        assert_eq!(refused.0, [Outcome::Failed]);
        assert_eq!(refused.1, current);
    }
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
        if line == format!("GET {replaced}")
            && let Some(object) = state.remove(&replaced)
        {
            state.insert(&replaced, object);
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

#[allow(
    clippy::too_many_lines,
    reason = "one scenario runs with the synthetic and the real Helm client"
)]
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
    let refused = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&refused), [Outcome::Indeterminate]);
    assert!(
        refused.iter().all(|report| report
            .to_string()
            .contains("Run ix local halt demo --namespace apps to remove it.")),
        "an unfinished revision names its recovery: {refused:?}"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    for expected in [ReleaseState::Halted {}, ReleaseState::Absent {}] {
        let report = fixture.halt(&[("demo", "apps")], false)?;
        assert!(report.succeeded(), "{report:?}");
        assert_eq!(
            report
                .releases
                .iter()
                .map(|row| row.state)
                .collect::<Vec<_>>(),
            [expected]
        );
    }
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    change(&fixture, "failed")?;
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(2));
    Ok(())
}

type Scenario = fn(Option<&Path>) -> Test;

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-2", "FR-110-AC-1", "FR-112-AC-2", "FR-112-AC-4")]
fn a_release_installs_then_matches_then_upgrades_with_a_prune() -> Test {
    converges_and_upgrades(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-4", "FR-112-AC-2", "FR-112-AC-4")]
fn a_changed_or_occupied_object_survives_the_apply() -> Test {
    keeps_objects_that_changed_after_their_observation(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-4")]
fn an_object_with_only_a_new_status_is_still_written() -> Test {
    a_status_update_does_not_refuse_the_write(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-110-AC-6", "FR-210-AC-5")]
fn a_release_without_an_intent_is_upgraded_once_and_a_foreign_one_never() -> Test {
    const INTENT: &str = "/metadata/labels/ix.agent-ix.org~1intent";
    const VALUE: &str = "input-sentinel";
    let mut fixture = Fixture::new(None)?;
    let config = CONFIG.replace("first", VALUE);
    fixture.chart("demo", &[("config", &config)])?;
    fixture.apply(&["demo"])?;
    fixture
        .api
        .state()
        .update(&format!("{REVISION}.v1"), |secret| {
            secret["metadata"]["labels"]
                .as_object_mut()
                .map(|labels| labels.remove("ix.agent-ix.org/intent"));
        });
    assert_eq!(
        fixture.states(&["demo"])?,
        [ReleaseState::Degraded {
            reason: ReleaseDegraded::IntentDiffers
        }]
    );
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(2));
    fixture.api.take_writes();
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Unchanged]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    let secret = fixture.api.state().get(&format!("{REVISION}.v2")).cloned();
    assert!(text(secret.as_ref(), INTENT).is_some());
    assert!(
        !format!(
            "{:?}",
            secret.and_then(|secret| secret.pointer("/metadata").cloned())
        )
        .contains(VALUE)
    );

    // The same release name with another chart belongs to someone else.
    let chart = fixture.root.path().join("dev/demo/helm/Chart.yaml");
    write(&chart, CHART.replace("name: demo", "name: other"))?;
    let refused = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&refused), [Outcome::Failed]);
    assert!(
        refused
            .iter()
            .all(|report| report.to_string().contains("belongs to another chart")),
        "{refused:?}"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-11")]
fn unquoted_scalars_pass_the_gate_with_the_value_of_helm_and_no_other() -> Test {
    installs_and_upgrades_unquoted_scalars(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-5")]
fn another_live_render_writes_no_object() -> Test {
    refuses_a_render_that_differs_in_the_live_cluster(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-160-AC-6", "FR-112-AC-3")]
fn hooks_are_cleaned_up_only_under_their_own_identity() -> Test {
    runs_and_cleans_up_hooks(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-161-AC-3", "FR-161-AC-5")]
fn halt_removes_owned_objects_and_the_claims_of_its_namespaces() -> Test {
    halts_only_owned_objects(None)
}

#[test]
#[cfg(unix)]
#[trace("FR-110-AC-2", "FR-161-AC-3", "FR-210-AC-3")]
fn failed_and_unfinished_revisions_have_a_recovery() -> Test {
    recovers_failed_and_unfinished_revisions(None)
}

#[test]
#[cfg(unix)]
#[ignore = "needs a Helm binary in IX_TEST_HELM"]
#[trace(
    "FR-160-AC-2",
    "FR-160-AC-4",
    "FR-160-AC-5",
    "FR-160-AC-6",
    "FR-160-AC-11",
    "FR-161-AC-3",
    "FR-215-AC-1",
    "FR-217-AC-1"
)]
fn real_helm_passes_every_live_scenario() -> Test {
    let helm = std::env::var_os(HELM)
        .map(PathBuf::from)
        .ok_or("set IX_TEST_HELM to a Helm binary")?;
    let scenarios: [(&str, Scenario); 11] = [
        ("upgrade", converges_and_upgrades),
        (
            "conflicts",
            keeps_objects_that_changed_after_their_observation,
        ),
        ("status", a_status_update_does_not_refuse_the_write),
        ("former", halt::removes_objects_of_the_former_revision),
        ("render", refuses_a_render_that_differs_in_the_live_cluster),
        ("scalars", installs_and_upgrades_unquoted_scalars),
        ("hooks", runs_and_cleans_up_hooks),
        ("halt", halts_only_owned_objects),
        ("recovery", recovers_failed_and_unfinished_revisions),
        ("operator", operator::installs_and_halts_the_whole_profile),
        ("shared", shared::installs_and_halts_the_shared_objects),
    ];
    for (name, scenario) in scenarios {
        scenario(Some(&helm)).map_err(|error| format!("{name}: {error}"))?;
    }
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003 on real Docker and kind: source deployment, halt, power and teardown.
//!
//! The run creates two clusters with unique names and deletes them when it ends.
//! It never reads the operator's kubeconfig or configuration.

#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::{ClusterState, LocalReport, NotReadReason, Observed, ReleaseState};
use ix_trace_rs::trace;
use tempfile::TempDir;

type Test<T = ()> = Result<T, Box<dyn Error>>;

const STORE: &str = r"apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: data
spec:
  accessModes: [ReadWriteOnce]
  resources:
    requests:
      storage: 32Mi
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: store
spec:
  replicas: 1
  strategy: {type: Recreate}
  selector:
    matchLabels: {app: store}
  template:
    metadata:
      labels: {app: store}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sh, -c, 'test -f /data/marker || echo {{ .Values.marker }} > /data/marker; sleep 100000']
          env:
            - name: TOKEN
              valueFrom: {secretKeyRef: {name: store-login, key: token}}
          volumeMounts: [{name: data, mountPath: /data}]
      volumes:
        - name: data
          persistentVolumeClaim: {claimName: data}
";

const API: &str = r"apiVersion: v1
kind: ConfigMap
metadata:
  name: settings
data:
  marker: {{ .Values.marker | quote }}
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: api
spec:
  replicas: 1
  selector:
    matchLabels: {app: api}
  template:
    metadata:
      labels: {app: api}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sh, -c, 'sleep 100000']
";

const CONTRACT: &str = "secrets:\n  - name: store-login\n    keys:\n      - secretKey: token\n        generate: uuidV4\n";

fn run(command: &mut Command) -> Test<String> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!("{command:?}: {}", text(&output)).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn text(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Two disposable clusters and the isolated state of one operator.
struct Lab {
    root: TempDir,
    target: String,
    sentinel: String,
}

impl Lab {
    fn create() -> Test<Self> {
        let id = std::process::id();
        let lab = Self {
            root: TempDir::new()?,
            target: format!("ix-it-{id}-target"),
            sentinel: format!("ix-it-{id}-sentinel"),
        };
        // The target is created last, so the sentinel is never current by accident.
        for name in [&lab.sentinel, &lab.target] {
            run(Command::new("kind")
                .args(["create", "cluster", "--wait", "180s", "--name", name])
                .arg("--kubeconfig")
                .arg(lab.kubeconfig()))?;
        }
        lab.chart("store", "data", STORE)?;
        lab.chart("api", "apps", API)?;
        fs::write(lab.path("dev/store/ix-local.secrets.yaml"), CONTRACT)?;
        fs::create_dir(lab.path("home"))?;
        Ok(lab)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn kubeconfig(&self) -> PathBuf {
        self.path("kubeconfig")
    }

    fn chart(&self, name: &str, namespace: &str, templates: &str) -> Test {
        let helm = self.path("dev").join(name).join("helm");
        fs::create_dir_all(helm.join("templates"))?;
        fs::write(
            helm.join("Chart.yaml"),
            format!(
                "apiVersion: v2\nname: {name}\nversion: 1.0.0\nannotations:\n  org.agent-ix.namespace: {namespace}\n"
            ),
        )?;
        fs::write(helm.join("values.yaml"), "marker: from-chart\n")?;
        fs::write(helm.join("templates/all.yaml"), templates)?;
        Ok(())
    }

    fn ix_with(&self, kubeconfig: &Path, args: &[&str]) -> Test<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_ix"))
            .args(args)
            .current_dir(self.root.path())
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("share"))
            .env("KUBECONFIG", kubeconfig)
            .env("IX_DEV_DIR", self.path("dev"))
            .env("IX_KIND_CLUSTER_NAME", &self.target)
            .env("NO_COLOR", "1")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("IX_CONFIG_ROOT")
            .output()?)
    }

    /// Run one route that succeeds and return its standard output.
    fn ix(&self, args: &[&str]) -> Test<String> {
        let output = self.ix_with(&self.kubeconfig(), args)?;
        if !output.status.success() {
            return Err(format!("ix {args:?}: {}", text(&output)).into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    /// The machine form of the local status, which every read must have proved.
    fn report(&self) -> Test<LocalReport> {
        let report: LocalReport = serde_json::from_str(&self.ix(&["local", "status", "--json"])?)?;
        if report.complete() {
            Ok(report)
        } else {
            Err(format!("incomplete report: {report:?}").into())
        }
    }

    /// Observe one cluster without the program under test.
    fn kubectl(&self, cluster: &str, args: &[&str]) -> Test<String> {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.kubeconfig())
            .arg("--context")
            .arg(format!("kind-{cluster}"))
            .args(args))
    }

    fn names(&self, namespace: &str, kind: &str) -> Test<String> {
        self.kubectl(&self.target, &["get", kind, "-n", namespace, "-o", "name"])
    }

    /// The claims of one namespace after the pods of a halted release have ended.
    ///
    /// Kubernetes keeps a deleted claim until no pod uses it, and a named halt does
    /// not wait for that.
    fn remaining_claims(&self, namespace: &str) -> Test<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let claims = self.names(namespace, "persistentvolumeclaims")?;
            if claims.lines().count() <= 1 || Instant::now() >= deadline {
                return Ok(claims.trim().to_owned());
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Number of Helm revisions in one namespace.
    fn revisions(&self, namespace: &str) -> Test<usize> {
        Ok(self
            .kubectl(
                &self.target,
                &[
                    "get",
                    "secrets",
                    "-n",
                    namespace,
                    "-l",
                    "owner=helm",
                    "-o",
                    "name",
                ],
            )?
            .lines()
            .count())
    }

    /// The content of the store volume, read through its pod.
    ///
    /// After a node restart the recorded rollout is older than the restart, and the
    /// kubelet refuses `exec` until it has observed the pod again.
    fn marker(&self) -> Test<String> {
        self.kubectl(
            &self.target,
            &[
                "rollout",
                "status",
                "deployment/store",
                "-n",
                "data",
                "--timeout=180s",
            ],
        )?;
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let marker = self.kubectl(
                &self.target,
                &[
                    "exec",
                    "-n",
                    "data",
                    "deployment/store",
                    "--",
                    "cat",
                    "/data/marker",
                ],
            );
            if marker.is_ok() || Instant::now() >= deadline {
                return marker;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn login(&self) -> Test<String> {
        self.kubectl(
            &self.target,
            &[
                "get",
                "secret",
                "store-login",
                "-n",
                "data",
                "-o",
                "jsonpath={.data.token}",
            ],
        )
    }

    fn node_id(cluster: &str) -> Test<String> {
        run(Command::new("docker").args([
            "inspect",
            "--format",
            "{{.Id}}",
            &format!("{cluster}-control-plane"),
        ]))
    }

    fn use_context(&self, cluster: &str) -> Test {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.kubeconfig())
            .args(["config", "use-context", &format!("kind-{cluster}")]))?;
        Ok(())
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in [&self.target, &self.sentinel] {
            let deleted = Command::new("kind")
                .args(["delete", "cluster", "--name", name, "--kubeconfig"])
                .arg(self.kubeconfig())
                .status();
            if !deleted.is_ok_and(|status| status.success()) {
                eprintln!("delete the test cluster by hand: {name}");
            }
        }
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one ordered run on one pair of clusters"
)]
#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace(
    "FR-109-AC-2",
    "FR-110-AC-1",
    "FR-161-AC-1",
    "FR-161-AC-3",
    "FR-068-AC-1",
    "FR-065-AC-2",
    "FR-069-AC-2",
    "FR-069-AC-3",
    "FR-190-AC-2",
    "FR-209-AC-2",
    "FR-210-AC-6"
)]
fn source_releases_live_through_up_power_halt_and_teardown() -> Test {
    let lab = Lab::create()?;
    let sentinel_before = lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?;
    let up = ["local", "up", "--from-source", "store", "api"];
    let halt = ["local", "halt", "--from-source", "store", "api"];

    // Every route after this point must ignore the current context.
    lab.use_context(&lab.sentinel)?;
    lab.ix(&["local", "up", "--from-source", "store", "api", "--plan"])?;
    assert_eq!(lab.revisions("data")? + lab.revisions("apps")?, 0);

    let first = lab.ix(&up)?;
    assert!(first.contains("data/store: converged"), "{first}");
    assert!(first.contains("apps/api: converged"), "{first}");
    assert_eq!(lab.marker()?.trim(), "from-chart");
    let login = lab.login()?;
    assert!(!first.contains(&login), "the report shows a credential");

    let repeated = lab.ix(&up)?;
    assert!(repeated.contains("data/store: unchanged"), "{repeated}");
    assert!(repeated.contains("apps/api: unchanged"), "{repeated}");
    assert_eq!((lab.revisions("data")?, lab.revisions("apps")?), (1, 1));
    assert_eq!(lab.login()?, login);

    let node = Lab::node_id(&lab.target)?;
    let status = lab.ix(&["local", "status"])?;
    assert!(
        status.contains(&format!("{}-control-plane", lab.target)),
        "{status}"
    );

    let report = lab.report()?;
    assert_eq!(report.cluster.state, ClusterState::Ready, "{report:?}");
    let Observed::Read { value: apps } = &report.apps else {
        return Err(format!("the apps were not read: {report:?}").into());
    };
    for (namespace, name, claims) in [("data", "store", 1), ("apps", "api", 0)] {
        let app = apps
            .iter()
            .find(|app| app.namespace == namespace && app.name == name)
            .ok_or("a deployed app is missing from the report")?;
        assert_eq!(app.state, ReleaseState::Ready {}, "{app:?}");
        assert!(
            matches!(&app.volumes, Observed::Read { value } if value.len() == claims),
            "{app:?}"
        );
        assert!(
            app.images
                .iter()
                .all(|image| matches!(image.digest, Observed::Read { .. })),
            "{app:?}"
        );
    }

    for action in ["stop", "stop"] {
        lab.ix(&["local", "cluster", action])?;
    }
    let halted = lab.report()?;
    assert_eq!(halted.cluster.state, ClusterState::Halted);
    assert_eq!(
        halted.apps,
        Observed::NotRead {
            reason: NotReadReason::ClusterHalted
        }
    );
    for action in ["start", "start"] {
        lab.ix(&["local", "cluster", action])?;
    }
    assert_eq!(Lab::node_id(&lab.target)?, node);
    assert_eq!(lab.marker()?.trim(), "from-chart");
    assert_eq!((lab.revisions("data")?, lab.revisions("apps")?), (1, 1));

    let forged = lab.path("forged");
    fs::copy(lab.kubeconfig(), &forged)?;
    let sentinel_context = format!("kind-{}", lab.sentinel);
    run(Command::new("kubectl")
        .arg("--kubeconfig")
        .arg(&forged)
        .args(["config", "set-context", &format!("kind-{}", lab.target)])
        .arg(format!("--cluster={sentinel_context}"))
        .arg(format!("--user={sentinel_context}")))?;
    let refused = lab.ix_with(&forged, &["local", "cluster", "status"])?;
    assert!(!refused.status.success(), "{}", text(&refused));

    // A claim that no release renders survives a named halt.
    let claim = lab.path("claim.yaml");
    fs::write(
        &claim,
        "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata: {name: operator}\nspec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 8Mi}}}\n",
    )?;
    let claim = claim.to_str().ok_or("claim path")?;
    lab.kubectl(&lab.target, &["apply", "-n", "data", "-f", claim])?;

    lab.ix(&halt)?;
    assert_eq!((lab.revisions("data")?, lab.revisions("apps")?), (0, 0));
    assert_eq!(lab.names("data", "deployments")?, "");
    assert_eq!(lab.names("apps", "deployments")?, "");
    assert_eq!(
        lab.remaining_claims("data")?,
        "persistentvolumeclaim/operator"
    );
    // A halt of absent releases succeeds, and the cluster stays usable.
    lab.ix(&halt)?;
    let again = lab.ix(&up)?;
    assert!(again.contains("data/store: converged"), "{again}");

    lab.ix(&["local", "cluster", "down", "--yes"])?;
    lab.ix(&["local", "cluster", "down", "--yes"])?;
    assert_eq!(lab.report()?.cluster.state, ClusterState::Absent);
    let clusters = run(Command::new("kind").args(["get", "clusters"]))?;
    assert!(
        !clusters.lines().any(|name| name == lab.target),
        "{clusters}"
    );
    assert!(
        clusters.lines().any(|name| name == lab.sentinel),
        "{clusters}"
    );
    assert_eq!(
        lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?,
        sentinel_before
    );
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003 on real Docker and kind: the lifecycle of a local environment.
//!
//! Most tests create two clusters with unique names and delete them when they end.
//! No test reads the operator's kubeconfig or configuration. Another test lets the
//! throwaway command create and delete its own clusters. The tests take turns, so
//! that a host never carries the clusters of two.

#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

#[path = "support/approval.rs"]
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed fixture IO fails the test"
)]
mod approval;
#[path = "local_kind/bootstrap.rs"]
mod bootstrap;
#[path = "support/package.rs"]
mod package;
#[path = "local_kind/plans.rs"]
mod plans;
#[path = "local_kind/published.rs"]
mod published;
#[path = "local_kind/rotation.rs"]
mod rotation;
#[path = "local_kind/shorthand.rs"]
mod shorthand;
#[path = "support/stack.rs"]
#[allow(dead_code, reason = "one profile of the synthetic stack is deployed")]
mod stack;
#[path = "local_kind/teardown.rs"]
mod teardown;
#[path = "local_kind/terminal.rs"]
mod terminal;
#[path = "local_kind/tunnel.rs"]
mod tunnel;

use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ix_cluster::{ClusterState, LocalReport, NotReadReason, Observed, ReleaseState};
use ix_discovery::{
    Chart, ChartCache, ChartSource, DiscoveryError, DiscoveryMode, GhcrOrganization,
};
use ix_marketplace::CatalogSources;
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
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: api
spec:
  ingressClassName: lan
  rules:
    - host: api.lan.test
      http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: api, port: {number: 80}}}}]}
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

/// The turn of one test on the host, until the file is closed.
///
/// A file lock also excludes a test that runs in another process. Take it before
/// the clusters, so that it is dropped after them.
fn host_turn() -> Test<File> {
    let file = File::create(Path::new(env!("CARGO_TARGET_TMPDIR")).join("local-kind.lock"))?;
    file.lock()?;
    Ok(file)
}

/// Whether a deletion succeeded within a few attempts.
///
/// Docker on a busy host can fail to stop a node that it stops a moment later.
fn deleted(mut delete: impl FnMut() -> io::Result<ExitStatus>) -> bool {
    const ATTEMPTS: u32 = 5;
    for attempt in 1..=ATTEMPTS {
        match delete() {
            Ok(status) if status.success() => return true,
            outcome => eprintln!("deletion attempt {attempt} of {ATTEMPTS}: {outcome:?}"),
        }
        if attempt < ATTEMPTS {
            thread::sleep(Duration::from_secs(15));
        }
    }
    false
}

/// Two disposable clusters and the isolated state of one operator.
struct Lab {
    root: TempDir,
    target: String,
    sentinel: String,
}

impl Lab {
    fn create() -> Test<Self> {
        let lab = Self::without_target()?;
        lab.cluster(&lab.target, &[])?;
        // A slow download would use the time that a workload has to become ready.
        run(Command::new("docker").args([
            "exec",
            &format!("{}-control-plane", lab.target),
            "crictl",
            "pull",
            "docker.io/library/busybox:1.36",
        ]))?;
        Ok(lab)
    }

    /// Create only the sentinel, for a test that creates its own target.
    fn without_target() -> Test<Self> {
        // Only a failed test shows this. The node of an exhausted host exits at its start,
        // or keeps its pods pending.
        let limit = fs::read_to_string("/proc/sys/fs/inotify/max_user_instances")?;
        eprintln!("fs.inotify.max_user_instances = {}", limit.trim());
        let id = std::process::id();
        let lab = Self {
            root: TempDir::new()?,
            target: format!("ix-it-{id}-target"),
            sentinel: format!("ix-it-{id}-sentinel"),
        };
        lab.cluster(&lab.sentinel, &[])?;
        lab.chart("store", "data", STORE)?;
        lab.chart("api", "apps", API)?;
        fs::write(lab.path("dev/store/ix-local.secrets.yaml"), CONTRACT)?;
        fs::create_dir(lab.path("home"))?;
        Ok(lab)
    }

    /// Create one cluster, which becomes the current context.
    fn cluster(&self, name: &str, flags: &[&str]) -> Test {
        run(Command::new("kind")
            .args(["create", "cluster", "--wait", "180s", "--name", name])
            .args(flags)
            .arg("--kubeconfig")
            .arg(self.kubeconfig()))?;
        Ok(())
    }

    /// Write one operator file below the user root. ix refuses one that others can read.
    fn operator_file(&self, name: &str, text: &str) -> Test {
        let file = self.path("config/ix").join(name);
        let directory = file.parent().ok_or("a file without a directory")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        fs::write(&file, text)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        Ok(())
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
        Ok(self.command(args).env("KUBECONFIG", kubeconfig).output()?)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        self.isolate(&mut command);
        command.args(args);
        command
    }

    /// Give one `ix` program the state of this operator.
    fn isolate(&self, command: &mut Command) {
        command
            .current_dir(self.root.path())
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("share"))
            .env("KUBECONFIG", self.kubeconfig())
            .env("IX_DEV_DIR", self.path("dev"))
            .env("IX_KIND_CLUSTER_NAME", &self.target)
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("NO_COLOR", "1")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("IX_CONFIG_ROOT");
    }

    /// Put a shell script in front of one provider, and return the `PATH` that finds it.
    ///
    /// The script ends with the real program, so every effect stays real. The variable
    /// `lab` names the directory of the test.
    fn shim(&self, program: &str, script: &str) -> Test<OsString> {
        let path = std::env::var_os("PATH").ok_or("no PATH")?;
        let real = std::env::split_paths(&path)
            .map(|directory| directory.join(program))
            .find(|file| file.is_file())
            .ok_or("the provider is not on PATH")?;
        let bin = self.path("shims").join(program);
        fs::create_dir_all(&bin)?;
        let file = bin.join(program);
        fs::write(
            &file,
            format!(
                "#!/bin/sh\nlab='{}'\n{script}\nexec '{}' \"$@\"\n",
                self.root.path().display(),
                real.display()
            ),
        )?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        Ok(std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&path)),
        )?)
    }

    /// Wait until a condition holds that a running program brings about.
    fn until(&self, what: &str, mut holds: impl FnMut(&Self) -> Test<bool>) -> Test {
        let deadline = Instant::now() + Duration::from_secs(300);
        while !holds(self)? {
            if Instant::now() >= deadline {
                return Err(format!("{what} did not happen in time").into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Run one route that is refused with this exit code, and return its diagnostics.
    fn refused(&self, args: &[&str], code: i32) -> Test<String> {
        let output = self.command(args).output()?;
        if output.status.code() != Some(code) {
            return Err(format!("ix {args:?}, expected {code}: {}", text(&output)).into());
        }
        Ok(text(&output))
    }

    /// Run one route that succeeds and return its standard output.
    fn ix(&self, args: &[&str]) -> Test<String> {
        let output = self.ix_with(&self.kubeconfig(), args)?;
        if !output.status.success() {
            let (shown, workloads) = (text(&output), self.workloads());
            return Err(format!("ix {args:?}: {shown}\n{workloads}").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    /// The pods and warnings of the target, for the message of a failed test.
    fn workloads(&self) -> String {
        [
            &["get", "pods", "-A"][..],
            &["get", "events", "-A", "--field-selector", "type=Warning"],
        ]
        .map(|args| {
            self.kubectl(&self.target, args)
                .unwrap_or_else(|error| error.to_string())
        })
        .join("\n")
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

    /// The first report of a ready cluster.
    ///
    /// On a busy host a control plane pod can restart, and until it is ready again
    /// `degraded` is the correct state.
    fn ready_report(&self) -> Test<LocalReport> {
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let report = self.report()?;
            if report.cluster.state == ClusterState::Ready {
                return Ok(report);
            }
            if Instant::now() >= deadline {
                return Err(format!("the cluster did not become ready: {report:?}").into());
            }
            thread::sleep(Duration::from_secs(2));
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
            if !deleted(|| {
                Command::new("kind")
                    .args(["delete", "cluster", "--name", name, "--kubeconfig"])
                    .arg(self.kubeconfig())
                    .status()
            }) {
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
    "FR-210-AC-6",
    "FR-055-AC-7",
    "FR-129-AC-1",
    "IT-003-SC-06"
)]
fn source_releases_live_through_up_power_halt_and_teardown() -> Test {
    let _turn = host_turn()?;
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

    let report = lab.ready_report()?;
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

    let class = lab.path("class.yaml");
    fs::write(
        &class,
        "apiVersion: networking.k8s.io/v1\nkind: IngressClass\nmetadata: {name: lan}\nspec: {controller: lan.test/none}\n",
    )?;
    let class = class.to_str().ok_or("class path")?;
    lab.kubectl(&lab.target, &["apply", "-f", class])?;

    // The tunnel starts with the cluster and fails, because no routing profile exists.
    lab.operator_file("config.d/local.yaml", "tunnel:\n  autoStart: true\n")?;
    let ingress = || {
        lab.kubectl(
            &lab.target,
            &["get", "ingressclasses,ingress", "-A", "-o", "json"],
        )
    };
    let routes = ingress()?;
    for kind in ["IngressClass", "Ingress"] {
        let row = format!("\"kind\": \"{kind}\"");
        assert!(routes.contains(&row), "{routes}");
    }
    let node_name = format!("{}-control-plane", lab.target);
    // Docker, and not the program under test, tells what each command changed.
    let power = |field: &str| {
        run(Command::new("docker").args([
            "inspect",
            "--format",
            &format!("{{{{.State.{field}}}}}"),
            &node_name,
        ]))
    };
    let running = power("StartedAt")?;
    let mut ends = Vec::new();
    for action in ["stop", "stop"] {
        let stopped = lab.ix(&["local", "cluster", action])?;
        assert!(stopped.contains(&node_name), "{stopped}");
        assert!(stopped.contains("Stopped all nodes."), "{stopped}");
        assert_eq!(power("Status")?.trim(), "exited");
        ends.push(power("FinishedAt")?);
    }
    assert_eq!(
        ends.first(),
        ends.last(),
        "the second stop changed the node"
    );
    let halted = lab.report()?;
    assert_eq!(halted.cluster.state, ClusterState::Halted);
    assert_eq!(
        halted.apps,
        Observed::NotRead {
            reason: NotReadReason::ClusterHalted
        }
    );
    let mut starts = Vec::new();
    for action in ["start", "start"] {
        let output = lab.command(&["local", "cluster", action]).output()?;
        let shown = text(&output);
        assert!(output.status.success(), "{shown}");
        assert!(shown.contains(&node_name), "{shown}");
        assert!(shown.contains("Started all nodes."), "{shown}");
        assert!(
            shown.contains("routing profile"),
            "no tunnel warning: {shown}"
        );
        assert_eq!(power("Status")?.trim(), "running");
        starts.push(power("StartedAt")?);
    }
    assert_ne!(starts.first(), Some(&running), "the node did not restart");
    assert_eq!(
        starts.first(),
        starts.last(),
        "the second start restarted the node"
    );
    assert_eq!(Lab::node_id(&lab.target)?, node);
    assert_eq!(ingress()?, routes);
    assert_eq!(lab.marker()?.trim(), "from-chart");
    lab.ready_report()?;

    // Neither status route changes a release or the kubeconfig.
    let untouched = || -> Test<_> {
        let kinds = "deployments,configmaps,secrets,persistentvolumeclaims,ingresses";
        let columns = "custom-columns=:kind,:metadata.name,:metadata.resourceVersion";
        let mut objects = String::new();
        for namespace in ["data", "apps"] {
            objects +=
                &lab.kubectl(&lab.target, &["get", kinds, "-n", namespace, "-o", columns])?;
        }
        Ok((objects, fs::read(lab.kubeconfig())?))
    };
    let before = untouched()?;
    assert!(before.0.contains("Deployment"), "{}", before.0);
    lab.until("a healthy report of the cluster", |lab| {
        let cluster = lab.ix(&["local", "cluster", "status"])?;
        assert!(cluster.contains(&node_name), "{cluster}");
        Ok(cluster.contains("All pods healthy."))
    })?;
    let report = lab.ready_report()?;
    assert!(matches!(report.apps, Observed::Read { .. }), "{report:?}");
    assert_eq!(untouched()?, before);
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

/// A registry without charts, so that init has no default release.
struct NoCharts;

impl ChartSource for NoCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(Vec::new())
    }
}

/// The isolated state of an operator who runs throwaway clusters.
struct Operator(TempDir);

impl Operator {
    /// Install a synthetic stack whose charts have no workload.
    fn create() -> Test<Self> {
        let operator = Self(TempDir::new()?);
        for directory in ["home", "work"] {
            fs::create_dir(operator.path(directory))?;
        }
        // ix refuses a configuration directory that a group can write.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(operator.path("state/config.d"))?;
        fs::write(
            operator.path("state/config.d/local.yaml"),
            "cluster:\n  defaultTags: []\n",
        )?;
        ChartCache::new(operator.path("state/cache/deployments/metadata")).load(
            &NoCharts,
            &GhcrOrganization::try_new("agent-ix")?,
            DiscoveryMode::CacheFirst,
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        )?;
        CatalogSources::new(operator.path("state/marketplace"))
            .add(package::source(operator.0.path())?)?;
        stack::publish_services(operator.0.path(), "1.0.0")?;
        stack::publish_stack(operator.0.path(), "1.0.0", stack::API_DEFAULTS)?;
        let installed = approval::answer(operator.ix(&["install", stack::STACK]), "y");
        assert!(installed.status.success(), "{installed:?}");
        Ok(operator)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.path().join(relative)
    }

    fn ix(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .arg("--config-root")
            .arg(self.path("state"))
            .arg("--no-project-config")
            .args(args)
            .current_dir(self.path("work"))
            .stdin(Stdio::null())
            .env("HOME", self.path("home"))
            .env("IX_OFFICIAL_CATALOG", "off")
            // The value has the form of a token and opens nothing.
            .env("IX_GHCR_TOKEN", "synthetic")
            // An everyday cluster keeps its data here.
            .env("IX_VAULT_KEYS_DIR", self.path("everyday"))
            .env("NO_COLOR", "1")
            // A busy host pulls and starts the infrastructure images slowly.
            .env("IX_CERT_MANAGER_TIMEOUT_SECONDS", "600")
            .env("IX_INGRESS_NGINX_TIMEOUT_SECONDS", "600")
            .env("IX_CERT_WAIT_TIMEOUT_SECONDS", "600")
            .env_remove("KUBECONFIG")
            .env_remove("IX_KIND_CLUSTER_NAME")
            .env_remove("IX_CONFIG_ROOT");
        command
    }

    /// `ix local ephemeral run` of one shell script.
    fn ephemeral(&self, script: &str) -> Command {
        self.ix(&[
            "local",
            "ephemeral",
            "run",
            "--skip-auth",
            "--profile",
            &format!("{}:development", stack::STACK),
            "--logs-dir",
            "logs",
            "--",
            "/bin/sh",
            "-euc",
            script,
        ])
    }

    /// Nothing of the named cluster is left.
    fn assert_gone(&self, name: &str) -> Test {
        assert!(name.starts_with("ix-e2e-"), "{name}");
        let clusters = run(Command::new("kind").args(["get", "clusters"]))?;
        assert!(!clusters.lines().any(|line| line == name), "{clusters}");
        for place in [".ix/clusters", ".cache/ix/ephemeral"] {
            let path = self.path("home").join(place).join(name);
            assert!(!path.exists(), "{}", path.display());
        }
        assert!(!self.path("everyday").exists());
        Ok(())
    }
}

impl Drop for Operator {
    fn drop(&mut self) {
        // Only a failed test leaves a record behind.
        if !deleted(|| self.ix(&["local", "ephemeral", "cleanup"]).status()) {
            eprintln!("delete the throwaway test clusters by hand");
        }
    }
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two throwaway clusters"]
#[trace(
    "FR-185-AC-1",
    "FR-185-AC-2",
    "FR-185-AC-7",
    "FR-185-AC-8",
    "FR-184-AC-4"
)]
fn a_throwaway_environment_deploys_runs_and_leaves_nothing() -> Test {
    let _turn = host_turn()?;
    let operator = Operator::create()?;
    // The node writes files that this user cannot delete.
    let output = operator
        .ephemeral(
            r#"echo "$IX_KIND_CLUSTER_NAME" > name
            helm list -A -q --kube-context "$IX_KUBE_CONTEXT" > releases
            data="$HOME/.ix/clusters/$IX_KIND_CLUSTER_NAME/vault-keys"
            docker exec "$IX_KIND_CLUSTER_NAME-control-plane" \
                sh -c 'mkdir -m 700 "$1/closed" && echo x > "$1/closed/key"' sh "$data"
            test -d "$data/closed"
            ! ls "$data/closed" 2>/dev/null
            curl -s -o /dev/null "$IX_CLUSTER_HTTP_URL""#,
        )
        .output()?;
    assert!(output.status.success(), "{}", text(&output));
    let name = fs::read_to_string(operator.path("work/name"))?;
    operator.assert_gone(name.trim())?;
    let releases = fs::read_to_string(operator.path("work/releases"))?;
    let mut releases: Vec<_> = releases.lines().collect();
    releases.sort_unstable();
    assert_eq!(releases, ["api", "store"]);
    let states = String::from_utf8(output.stderr)?;
    assert!(
        states.contains(&format!("ephemeral {}: deleted", name.trim())),
        "{states}"
    );

    // An interrupt during the command ends it, saves diagnostics and deletes the cluster.
    fs::remove_file(operator.path("work/name"))?;
    let mut child = operator
        .ephemeral(r#"echo "$IX_KIND_CLUSTER_NAME" > name.part; mv name.part name; sleep 3000"#)
        .spawn()?;
    // Each stage has its own limit. This one bounds the start as a whole.
    let deadline = Instant::now() + Duration::from_secs(3600);
    while !operator.path("work/name").exists() && Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Err(format!("the run ended early: {status}").into());
        }
        thread::sleep(Duration::from_millis(200));
    }
    // A late run is interrupted too, because cleanup leaves the cluster of a live run.
    let started = operator.path("work/name").exists();
    run(Command::new("/bin/kill").args(["-INT", &child.id().to_string()]))?;
    let ended = child.wait()?;
    assert!(started, "the command did not start: {ended}");
    assert_eq!(ended.code(), Some(130));
    let name = fs::read_to_string(operator.path("work/name"))?;
    operator.assert_gone(name.trim())?;
    assert!(fs::read_to_string(operator.path("work/logs/pods.txt"))?.contains("kube-system"));
    Ok(())
}

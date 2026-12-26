// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Two clusters at once on real Docker and kind.
//!
//! Every cluster has a unique name and chosen ports, so the everyday cluster is not
//! touched. The operator's kubeconfig and configuration are never read.

#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

#[path = "support/package.rs"]
mod package;
#[path = "support/stack.rs"]
#[allow(dead_code, reason = "one profile of the synthetic stack is deployed")]
mod stack;

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ix_cluster::{LocalReport, Observed};
use ix_discovery::{
    Chart, ChartCache, ChartSource, DiscoveryError, DiscoveryMode, GhcrOrganization,
};
use ix_marketplace::CatalogSources;
use ix_trace_rs::trace;
use tempfile::TempDir;

type Test<T = ()> = Result<T, Box<dyn Error>>;

/// Each test creates two clusters, so the tests take turns.
static CLUSTERS: Mutex<()> = Mutex::new(());

const DOMAIN: &str = "pair.test";

/// A web server whose page is written once to a volume of its cluster.
const WEB: &str = r#"apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: NAME
spec:
  accessModes: [ReadWriteOnce]
  resources:
    requests:
      storage: 16Mi
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: NAME
spec:
  replicas: 1
  strategy: {type: Recreate}
  selector:
    matchLabels: {app: NAME}
  template:
    metadata:
      labels: {app: NAME}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sh, -c, 'test -f /data/index.html || echo "{{ .Values.marker }} $(date +%s%N)" > /data/index.html; exec httpd -f -p 8080 -h /data']
          volumeMounts: [{name: data, mountPath: /data}]
      volumes:
        - name: data
          persistentVolumeClaim: {claimName: NAME}
---
apiVersion: v1
kind: Service
metadata:
  name: NAME
spec:
  selector: {app: NAME}
  ports: [{port: 80, targetPort: 8080}]
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: NAME
spec:
  ingressClassName: nginx
  tls:
    - hosts: [NAME.pair.test]
  rules:
    - host: NAME.pair.test
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service: {name: NAME, port: {number: 80}}
"#;

fn text(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn run(command: &mut Command) -> Test<String> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!("{command:?}: {}", text(&output)).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// A registry without charts, so that init has no default release.
struct NoCharts;

impl ChartSource for NoCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(Vec::new())
    }
}

/// The isolated state of one operator.
struct Operator(TempDir);

impl Operator {
    fn create() -> Test<Self> {
        let operator = Self(TempDir::new()?);
        for directory in ["home", "state/config.d", "work"] {
            fs::create_dir_all(operator.path(directory))?;
        }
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
            .env("IX_INTERNAL_BASE_DOMAINS", DOMAIN)
            .env("NO_COLOR", "1")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("KUBECONFIG")
            .env_remove("IX_KIND_CLUSTER_NAME")
            .env_remove("IX_CONFIG_ROOT");
        command
    }
}

/// Clusters of one operator that share a kubeconfig. Each is deleted when the test ends.
struct Pair {
    operator: Operator,
    names: [String; 2],
}

impl Pair {
    fn create() -> Test<Self> {
        let operator = Operator::create()?;
        let id = std::process::id();
        let pair = Self {
            operator,
            names: [
                format!("ix-pair-{id}-first"),
                format!("ix-pair-{id}-second"),
            ],
        };
        let mut settings = String::new();
        for name in &pair.names {
            settings.push_str(&format!("{name}:\n  httpPort: auto\n  httpsPort: auto\n"));
            pair.chart(name, "web")?;
        }
        pair.chart(&pair.names[0], "extra")?;
        let file = pair.operator.path("state/config.d/clusters.yaml");
        fs::write(&file, settings)?;
        fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(pair)
    }

    /// A source checkout of one web server, whose page names its cluster.
    fn chart(&self, cluster: &str, name: &str) -> Test {
        let helm = self
            .operator
            .path("dev")
            .join(cluster)
            .join(name)
            .join("helm");
        fs::create_dir_all(helm.join("templates"))?;
        fs::write(
            helm.join("Chart.yaml"),
            format!(
                "apiVersion: v2\nname: {name}\nversion: 1.0.0\nannotations:\n  org.agent-ix.namespace: apps\n"
            ),
        )?;
        fs::write(helm.join("values.yaml"), format!("marker: {cluster}\n"))?;
        fs::write(helm.join("templates/all.yaml"), WEB.replace("NAME", name))?;
        Ok(())
    }

    fn kubeconfig(&self) -> PathBuf {
        self.operator.path("kubeconfig")
    }

    /// Run one route on one cluster and return its standard output.
    fn ix(&self, cluster: &str, args: &[&str]) -> Result<String, String> {
        let mut command = self.operator.ix(args);
        command
            .env("KUBECONFIG", self.kubeconfig())
            .env("IX_KIND_CLUSTER_NAME", cluster)
            .env("IX_DEV_DIR", self.operator.path("dev").join(cluster));
        run(&mut command).map_err(|error| error.to_string())
    }

    /// Run the same kind of route on both clusters at the same time.
    fn both(&self, routes: [&[&str]; 2]) -> Test<[String; 2]> {
        let [first, second] = &self.names;
        let (one, two) = thread::scope(|scope| {
            let one = scope.spawn(|| self.ix(first, routes[0]));
            let two = self.ix(second, routes[1]);
            (one.join(), two)
        });
        Ok([one.map_err(|_| "a route panicked")??, two?])
    }

    /// The kubeconfig entry of one cluster.
    fn entry(&self, cluster: &str) -> Test<String> {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.kubeconfig())
            .args(["config", "view", "--raw", "--minify", "--context"])
            .arg(format!("kind-{cluster}"))
            .args(["-o", "jsonpath={.clusters}{.users}{.contexts}"]))
    }

    /// Every settings file with its text.
    fn settings(&self) -> Test<Vec<(PathBuf, String)>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(self.operator.path("state/config.d"))? {
            let path = entry?.path();
            let text = fs::read_to_string(&path)?;
            files.push((path, text));
        }
        files.sort();
        Ok(files)
    }

    /// The names of the apps that the local list reports in the namespace `apps`.
    fn apps(&self, cluster: &str) -> Test<BTreeSet<String>> {
        let report: LocalReport =
            serde_json::from_str(&self.ix(cluster, &["local", "list", "--json"])?)?;
        let Observed::Read { value } = &report.apps else {
            return Err(format!("the apps were not read: {report:?}").into());
        };
        Ok(value
            .iter()
            .filter(|app| app.namespace == "apps")
            .map(|app| app.name.clone())
            .collect())
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        for name in &self.names {
            let deleted = Command::new("kind")
                .args(["delete", "cluster", "--name", name])
                .arg("--kubeconfig")
                .arg(self.operator.path("kubeconfig"))
                .status();
            if !deleted.is_ok_and(|status| status.success()) {
                eprintln!("delete the test cluster {name} by hand");
            }
        }
    }
}

/// The page that an app serves over HTTPS on a port of this host.
fn page(app: &str, port: &str) -> Test<String> {
    let host = format!("{app}.{DOMAIN}");
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        // The controller takes a moment to route a new ingress.
        let answer = run(Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--fail",
                "--insecure",
                "--max-time",
                "10",
            ])
            .args(["--resolve", &format!("{host}:{port}:127.0.0.1")])
            .arg(format!("https://{host}:{port}/")));
        match answer {
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_secs(2)),
            answer => return answer,
        }
    }
}

/// The HTTPS port that init printed for the cluster that it created.
fn https_port(init: &str) -> Test<String> {
    init.lines()
        .find_map(|line| line.strip_prefix("HTTPS: https://127.0.0.1:"))
        .map(str::to_owned)
        .ok_or_else(|| format!("no HTTPS address in:\n{init}").into())
}

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and curl; creates two disposable clusters"]
#[trace("FR-184-AC-5", "FR-162-AC-9", "FR-065-AC-5", "FR-190-AC-6")]
fn two_clusters_serve_https_and_deleting_one_leaves_the_other() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let [first, second] = &pair.names;
    let init: &[&str] = &["local", "init", "--skip-auth"];
    let [one, two] = pair.both([init, init])?;
    let (port, other) = (https_port(&one)?, https_port(&two)?);
    assert_ne!(port, other);

    let [one, two] = pair.both([
        &["local", "up", "web", "extra", "--from-source"],
        &["local", "up", "web", "--from-source"],
    ])?;
    for (output, name, port) in [(&one, first, &port), (&two, second, &other)] {
        let address = format!("https://web.{DOMAIN}:{port}");
        assert!(output.contains(&address), "{output}");
        assert!(output.contains(&format!("Cluster: {name}")), "{output}");
    }
    let served = page("web", &port)?;
    assert!(served.starts_with(first.as_str()), "{served}");
    assert!(page("web", &other)?.starts_with(second.as_str()));

    let data = pair.operator.path("home/.ix/clusters").join(first);
    fs::write(data.join("marker"), "kept")?;
    let (entry, settings) = (pair.entry(first)?, pair.settings()?);
    let deleted = pair.ix(second, &["local", "cluster", "down", "--yes"])?;
    assert!(deleted.contains(second.as_str()), "{deleted}");
    let clusters = run(Command::new("kind").args(["get", "clusters"]))?;
    assert!(!clusters.lines().any(|line| line == second), "{clusters}");
    assert_eq!(page("web", &port)?, served);
    assert_eq!(fs::read_to_string(data.join("marker"))?, "kept");
    assert_eq!(pair.entry(first)?, entry);
    assert_eq!(pair.settings()?, settings);

    // Delete the first cluster and restore only one of its two apps.
    let all = BTreeSet::from(["extra".to_owned(), "web".to_owned()]);
    assert_eq!(pair.apps(first)?, all);
    pair.ix(first, &["local", "cluster", "down", "--yes"])?;
    pair.ix(first, init)?;
    assert_eq!(pair.apps(first)?, BTreeSet::new());
    pair.ix(first, &["local", "up", "web", "--from-source"])?;
    assert_eq!(pair.apps(first)?, BTreeSet::from(["web".to_owned()]));
    Ok(())
}

/// A script that reports its cluster and waits for the other run. The run with the first
/// name then ends. The other one waits for that cluster to go and uses its own.
const RENDEZVOUS: &str = r#"
    echo "$IX_CLUSTER_HTTP_URL" > "$MEETING/$IX_KIND_CLUSTER_NAME"
    wait_for() {
        tries=0
        until "$@"; do
            tries=$((tries + 1))
            test "$tries" -lt 900
            sleep 1
        done
    }
    both() { test "$(ls "$MEETING" | wc -l)" -eq 2; }
    wait_for both
    first="$(ls "$MEETING" | head -n 1)"
    test "$IX_KIND_CLUSTER_NAME" != "$first" || exit 0
    gone() { ! kind get clusters | grep -qx "$first"; }
    wait_for gone
    test "$(cat "$MEETING/$first")" != "$IX_CLUSTER_HTTP_URL"
    curl -s -o /dev/null "$IX_CLUSTER_HTTP_URL"
    helm list -A -q --kube-context "$IX_KUBE_CONTEXT" | grep -qx api
    echo survived > "$MEETING.done"
"#;

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and curl; creates two throwaway clusters"]
#[trace("FR-185-AC-9")]
fn two_throwaway_runs_at_once_do_not_disturb_each_other() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let operator = Operator::create()?;
    CatalogSources::new(operator.path("state/marketplace"))
        .add(package::source(operator.0.path())?)?;
    stack::publish_services(operator.0.path(), "1.0.0")?;
    stack::publish_stack(operator.0.path(), "1.0.0", stack::API_DEFAULTS)?;
    run(operator
        .ix(&["install", stack::STACK])
        .env("IX_APPROVED_RELEASE", format!("{}@1.0.0", stack::STACK)))?;
    let meeting = operator.path("meeting");
    fs::create_dir(&meeting)?;

    let spawn = |logs: &str| {
        operator
            .ix(&[
                "local",
                "ephemeral",
                "run",
                "--skip-auth",
                "--logs-dir",
                logs,
            ])
            .args(["--profile", &format!("{}:development", stack::STACK)])
            .args(["--", "/bin/sh", "-euc", RENDEZVOUS])
            .env("MEETING", &meeting)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let runs = [spawn("logs-one")?, spawn("logs-two")?];
    let outputs = thread::scope(|scope| {
        let waits = runs.map(|child| scope.spawn(|| child.wait_with_output()));
        waits.map(|wait| wait.join())
    });
    let mut succeeded = 0;
    for output in outputs {
        let output = output.map_err(|_| "a run panicked")??;
        succeeded += usize::from(output.status.success());
        if !output.status.success() {
            eprintln!("{}", text(&output));
        }
    }
    let cleaned = run(&mut operator.ix(&["local", "ephemeral", "cleanup"]));
    assert_eq!(succeeded, 2);
    cleaned?;
    assert!(operator.path("meeting.done").exists());
    let clusters = run(Command::new("kind").args(["get", "clusters"]))?;
    for entry in fs::read_dir(&meeting)? {
        let name = entry?.file_name();
        assert!(!clusters.lines().any(|line| *line == *name), "{clusters}");
    }
    Ok(())
}

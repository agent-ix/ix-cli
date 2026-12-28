// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Two clusters at once on real Docker and kind.
//!
//! Every cluster has a unique name and chosen ports, so the everyday cluster is not
//! touched. The operator's kubeconfig and configuration are never read.

#![forbid(unsafe_code)]
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "support/approval.rs"]
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed fixture IO fails the test"
)]
mod approval;
#[path = "support/charts.rs"]
mod charts;
#[path = "support/no_charts.rs"]
mod no_charts;
#[path = "support/package.rs"]
mod package;
#[path = "support/stack.rs"]
#[allow(dead_code, reason = "one profile of the synthetic stack is deployed")]
mod stack;

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ix_cluster::{LocalReport, Observed};
use ix_discovery::{ChartCache, ChartPackages, DeployableRole, DiscoveryMode};
use ix_marketplace::CatalogSources;
use ix_trace_rs::trace;
use tempfile::TempDir;

use charts::Published;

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

/// The isolated state of one operator.
struct Operator(TempDir);

impl Operator {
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
        operator.settings("local.yaml", "cluster:\n  defaultTags: []\n")?;
        no_charts::store(&operator.path("state/cache"))?;
        Ok(operator)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.path().join(relative)
    }

    /// Put one chart in the host cache, as a discovery and a download would.
    fn publish(&self, published: &Published) -> Test {
        let pin = &published.chart.pin;
        let cache = self.path("state/cache/deployments");
        ChartPackages::new(cache.join("charts")).package(Some(published), pin.clone())?;
        ChartCache::new(cache.join("metadata")).load(
            published,
            &pin.organization,
            DiscoveryMode::Refresh,
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        )?;
        Ok(())
    }

    /// Write one settings file. ix reads only a file that no other user can read.
    fn settings(&self, name: &str, text: &str) -> Test {
        let file = self.path("state/config.d").join(name);
        fs::write(&file, text)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
        Ok(())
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
            // Two clusters at once pull and start the infrastructure images slowly.
            .env("IX_CERT_MANAGER_TIMEOUT_SECONDS", "600")
            .env("IX_INGRESS_NGINX_TIMEOUT_SECONDS", "600")
            .env("IX_CERT_WAIT_TIMEOUT_SECONDS", "600")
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
            let _ = write!(settings, "{name}:\n  httpPort: auto\n  httpsPort: auto\n");
            pair.chart(name, "web")?;
        }
        pair.chart(&pair.names[0], "extra")?;
        pair.operator.settings("clusters.yaml", &settings)?;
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

    /// One route on one cluster.
    fn route(&self, cluster: &str, args: &[&str]) -> Command {
        let mut command = self.operator.ix(args);
        command
            .env("KUBECONFIG", self.kubeconfig())
            .env("IX_KIND_CLUSTER_NAME", cluster)
            .env("IX_DEV_DIR", self.operator.path("dev").join(cluster));
        command
    }

    /// Run one route on one cluster and return its standard output.
    fn ix(&self, cluster: &str, args: &[&str]) -> Result<String, String> {
        run(&mut self.route(cluster, args)).map_err(|error| error.to_string())
    }

    /// Site values of the web server below one configuration directory.
    fn site(&self, root: &str, marker: &str) -> Test {
        let values = self.operator.path(root).join("values.d");
        fs::create_dir_all(&values)?;
        fs::write(values.join("web.yaml"), format!("marker: {marker}\n"))?;
        Ok(())
    }

    /// Identity and revision of the two issued certificate Secrets.
    fn certificates(&self, cluster: &str) -> Test<[String; 2]> {
        let read = |namespace: &str, name: &str| {
            run(Command::new("kubectl")
                .arg("--kubeconfig")
                .arg(self.kubeconfig())
                .args(["--context", &format!("kind-{cluster}"), "-n", namespace])
                .args(["get", "secret", name, "-o"])
                .arg("jsonpath={.metadata.uid}/{.metadata.resourceVersion}"))
        };
        Ok([
            read("default", "ix-dev-wildcard-tls")?,
            read("ingress-nginx", "ix-tls")?,
        ])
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

    /// Run `kubectl` on one cluster and return its standard output.
    fn kubectl(&self, cluster: &str, args: &[&str]) -> Test<String> {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.kubeconfig())
            .args(["--context", &format!("kind-{cluster}")])
            .args(args))
    }

    /// Start the registry and the PostgreSQL server of one cluster, and push the archived image.
    fn serve_providers(&self, name: &str, images: &Path) -> Test {
        run(Command::new("kind")
            .args(["load", "image-archive", "--name", name])
            .arg(images))?;
        let database = self.operator.path("work/database.yaml");
        fs::write(&database, DATABASE)?;
        self.kubectl(
            name,
            &[
                "apply",
                "-f",
                database.to_str().ok_or("a path is not text")?,
            ],
        )?;
        self.kubectl(
            name,
            &[
                "-n",
                "platform",
                "wait",
                "--for=condition=Ready",
                "pod/postgres",
                "pod/registry",
                "--timeout=300s",
            ],
        )?;
        // `init` pulls an image of the tag `latest` at every start, so it must be in a registry.
        for args in [
            &["tag", IDENTITY_IMAGE, "localhost:5000/identity:latest"][..],
            &["push", "--plain-http", "localhost:5000/identity:latest"],
        ] {
            run(Command::new("docker")
                .args(["exec", &format!("{name}-control-plane")])
                .args(["ctr", "-n", "k8s.io", "images"])
                .args(args))?;
        }
        Ok(())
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

    /// The full app identities, retaining duplicates, reported for the selected cluster.
    fn apps(&self, cluster: &str) -> Test<Vec<(String, String)>> {
        let report: LocalReport =
            serde_json::from_str(&self.ix(cluster, &["local", "list", "--json"])?)?;
        assert_eq!(report.cluster.name, cluster);
        let Observed::Read { value } = &report.apps else {
            return Err(format!("the apps were not read: {report:?}").into());
        };
        let mut identities = value
            .iter()
            .map(|app| (app.namespace.clone(), app.name.clone()))
            .collect::<Vec<_>>();
        identities.sort();
        Ok(identities)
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
#[trace(
    "FR-184-AC-5",
    "FR-184-AC-7",
    "FR-162-AC-9",
    "FR-065-AC-5",
    "FR-190-AC-6"
)]
fn two_clusters_serve_https_and_deleting_one_leaves_the_other() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let [first, second] = &pair.names;
    let init: &[&str] = &["local", "init", "--skip-auth"];
    let [one, two] = pair.both([init, init])?;
    let (port, other) = (https_port(&one)?, https_port(&two)?);
    assert_ne!(port, other);
    let (baseline, other_baseline) = (pair.apps(first)?, pair.apps(second)?);

    // The shared site values belong to the everyday cluster, so neither page shows them.
    pair.site("state", "shared")?;
    let own = format!("{second}-own-values");
    pair.site(&format!("state/clusters/{second}"), &own)?;

    let [one, two] = pair.both([
        &["local", "up", "web", "extra", "--from-source"],
        &["local", "up", "web", "--from-source"],
    ])?;
    for (output, name, port) in [(&one, first, &port), (&two, second, &other)] {
        let address = format!("https://web.{DOMAIN}:{port}");
        assert!(output.contains(&address), "{output}");
        assert!(output.contains(&format!("Cluster: {name}")), "{output}");
    }
    let mut expected_first = baseline.clone();
    expected_first.extend([
        ("apps".to_owned(), "extra".to_owned()),
        ("apps".to_owned(), "web".to_owned()),
    ]);
    expected_first.sort();
    let mut expected_second = other_baseline.clone();
    expected_second.push(("apps".to_owned(), "web".to_owned()));
    expected_second.sort();
    assert_eq!(
        pair.apps(second)?,
        expected_second,
        "full inventory for {second}"
    );
    let served = page("web", &port)?;
    assert!(served.starts_with(first.as_str()), "{served}");
    assert!(page("web", &other)?.starts_with(&own));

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
    assert_eq!(
        pair.apps(first)?,
        expected_first,
        "full inventory for surviving cluster {first}"
    );

    // Delete the first cluster and restore only one of its two apps.
    pair.ix(first, &["local", "cluster", "down", "--yes"])?;
    pair.ix(first, init)?;
    let recreated_baseline = pair.apps(first)?;
    assert_eq!(
        recreated_baseline, baseline,
        "baseline after recreating {first}"
    );
    pair.ix(first, &["local", "up", "web", "--from-source"])?;
    let mut restored = recreated_baseline;
    restored.push(("apps".to_owned(), "web".to_owned()));
    restored.sort();
    assert_eq!(
        pair.apps(first)?,
        restored,
        "partial restore inventory for {first}"
    );
    Ok(())
}

const APP_RESPONSE: &str = "paired-app-response";
const PROBE_MANIFEST: &str = r#"apiVersion: v1
kind: ConfigMap
metadata: {name: pair-probe}
data: {index.html: "paired-app-response"}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: pair-probe}
spec:
  replicas: 1
  selector: {matchLabels: {app: pair-probe}}
  template:
    metadata: {labels: {app: pair-probe}}
    spec:
      containers:
        - name: nginx
          image: nginx:1.27
          volumeMounts: [{name: page, mountPath: /usr/share/nginx/html}]
      volumes: [{name: page, configMap: {name: pair-probe}}]
---
apiVersion: v1
kind: Service
metadata: {name: pair-probe}
spec:
  selector: {app: pair-probe}
  ports: [{port: 80, targetPort: 80}]
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: pair-probe}
spec:
  ingressClassName: nginx
  rules:
    - host: probe.pair.test
      http:
        paths:
          - path: /
            pathType: Prefix
            backend: {service: {name: pair-probe, port: {number: 80}}}
"#;

fn install_probe(context: &str, response: &str) -> Test {
    let mut apply = Command::new("kubectl")
        .args(["--context", context, "apply", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    apply
        .stdin
        .take()
        .ok_or("kubectl stdin was unavailable")?
        .write_all(PROBE_MANIFEST.replace(APP_RESPONSE, response).as_bytes())?;
    let output = apply.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("kubectl apply failed: {}", text(&output)).into());
    }
    Ok(())
}

fn probe(base: &str) -> Test<String> {
    run(Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--max-time", "10"])
        .args(["--header", "Host: probe.pair.test"])
        .arg(base))
}

fn wait_for_probe(base: &str, expected: &str) -> Test {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if probe(base).is_ok_and(|body| body.trim() == expected) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("fixture app did not answer at {base}").into());
        }
        thread::sleep(Duration::from_secs(2));
    }
    Ok(())
}

fn wait_for_peer(meeting: &std::path::Path) -> Test<Vec<String>> {
    let both_deadline = Instant::now() + Duration::from_secs(180);
    while fs::read_dir(meeting)?.count() < 2 {
        if Instant::now() >= both_deadline {
            return Err("the other fixture child did not become ready".into());
        }
        thread::sleep(Duration::from_secs(1));
    }
    let mut names = fs::read_dir(meeting)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    Ok(names)
}

fn wait_for_cluster_removal(first: &str) -> Test {
    let gone_deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let clusters = run(Command::new("kind").args(["get", "clusters"]))?;
        if !clusters.lines().any(|line| line == first) {
            break;
        }
        if Instant::now() >= gone_deadline {
            return Err(format!("first cluster {first} was not deleted").into());
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

fn fixture_child() -> Test {
    let name = std::env::var("IX_KIND_CLUSTER_NAME")?;
    let context = std::env::var("IX_KUBE_CONTEXT")?;
    let base = std::env::var("IX_CLUSTER_HTTP_URL")?;
    let meeting = PathBuf::from(std::env::var_os("MEETING").ok_or("missing MEETING")?);
    let expected = format!("{APP_RESPONSE}:{name}");
    install_probe(&context, &expected)?;
    wait_for_probe(&base, &expected)?;
    fs::write(meeting.join(&name), &base)?;
    let names = wait_for_peer(&meeting)?;
    let peer = names
        .iter()
        .find(|peer| *peer != &name)
        .ok_or("no peer cluster name")?;
    let peer_base = fs::read_to_string(meeting.join(peer))?;
    if peer_base.trim() == base {
        return Err("both fixture children selected the same cluster URL".into());
    }
    if names.first() == Some(&name) {
        return Ok(());
    }
    let first = names.first().ok_or("no first cluster name")?;
    wait_for_cluster_removal(first)?;
    if probe(&base)?.trim() != expected {
        return Err("survivor app response changed after peer cleanup".into());
    }
    fs::write(meeting.with_extension("done"), name)?;
    Ok(())
}

#[test]
#[ignore = "invoked as the Rust child fixture by the paired kind acceptance test"]
fn ephemeral_probe_child() -> Test {
    fixture_child()
}

/// An operator with the synthetic stack installed, whose profile a throwaway cluster deploys.
fn stack_operator() -> Test<Operator> {
    let operator = Operator::create()?;
    CatalogSources::new(operator.path("state/marketplace"))
        .add(package::source(operator.0.path())?)?;
    stack::publish_services(operator.0.path(), "1.0.0")?;
    stack::publish_stack(operator.0.path(), "1.0.0", stack::API_DEFAULTS)?;
    let installed = approval::answer(operator.ix(&["install", stack::STACK]), "y");
    assert!(installed.status.success(), "{installed:?}");
    Ok(operator)
}

/// Run the end-to-end suite of another repository unchanged, such as `platform-test-kit`.
#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and an executable suite in IX_TEST_SUITE; creates one throwaway cluster"]
#[trace("FR-185-AC-1")]
fn a_given_suite_passes_in_a_throwaway_cluster() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let suite = std::env::var_os("IX_TEST_SUITE").ok_or("set IX_TEST_SUITE to an executable")?;
    let operator = stack_operator()?;
    let status = operator
        .ix(&["local", "ephemeral", "run", "--skip-auth"])
        .args(["--profile", &format!("{}:development", stack::STACK)])
        .arg("--")
        .arg(suite)
        .status()?;
    run(&mut operator.ix(&["local", "ephemeral", "cleanup"]))?;
    assert!(status.success(), "{status}");
    Ok(())
}

/// Asks the identity service of its own cluster for its health, and names its image.
const HEALTH: &str = r#"set -eu
port="${IX_CLUSTER_HTTPS_URL##*:}"
curl --silent --show-error --fail --insecure --max-time 30 --retry 10 --retry-all-errors \
  --resolve "identity.pair.test:$port:127.0.0.1" "https://identity.pair.test:$port/health" > "$ANSWER"
kubectl --context "$IX_KUBE_CONTEXT" -n auth get pods -l app.kubernetes.io/instance=identity \
  -o jsonpath='{.items[*].status.containerStatuses[*].imageID}' > "$ANSWER.image""#;

/// The default releases and identity come from the registry, as on the machine of an operator.
#[test]
#[ignore = "needs a token that can read the packages of agent-ix in IX_TEST_GHCR_TOKEN, Docker and curl; creates one throwaway cluster"]
#[trace("FR-185-AC-10")]
fn a_throwaway_run_serves_the_identity_service_of_the_registry() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let token = std::env::var_os("IX_TEST_GHCR_TOKEN").ok_or("set IX_TEST_GHCR_TOKEN")?;
    let operator = stack_operator()?;
    fs::remove_dir_all(operator.path("state/cache/deployments"))?;
    operator.settings(
        "local.yaml",
        "domain:\n  publicBaseUrl: https://identity.pair.test\n",
    )?;
    let (answer, logs) = (operator.path("answer"), operator.path("logs"));
    let status = operator
        .ix(&["local", "ephemeral", "run", "--logs-dir"])
        .arg(&logs)
        .args(["--profile", &format!("{}:development", stack::STACK)])
        .args(["--", "/bin/sh", "-c", HEALTH])
        .env("IX_GHCR_TOKEN", token)
        .env("ANSWER", &answer)
        .status()?;
    if !status.success() {
        // A run that failed before its first pod saved no logs.
        for entry in fs::read_dir(&logs).into_iter().flatten() {
            let file = entry?.path();
            // ix removed the secrets of the cluster from these files.
            eprintln!("{}:\n{}", file.display(), fs::read_to_string(&file)?);
        }
    }
    run(&mut operator.ix(&["local", "ephemeral", "cleanup"]))?;
    assert!(status.success(), "{status}");
    let image = fs::read_to_string(answer.with_extension("image"))?;
    eprintln!("{} from {image}", fs::read_to_string(&answer)?);
    assert!(image.contains("ghcr.io/agent-ix/identity@"), "{image}");
    Ok(())
}

/// The kind clusters of this host that a throwaway run made.
fn throwaway_clusters() -> Test<Vec<String>> {
    Ok(run(Command::new("kind").args(["get", "clusters"]))?
        .lines()
        .filter(|line| line.starts_with("ix-e2e-"))
        .map(str::to_owned)
        .collect())
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates one throwaway cluster"]
#[trace("FR-185-AC-4")]
fn a_killed_run_leaves_nothing_after_cleanup() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let operator = stack_operator()?;
    let (running, stopped) = (operator.path("running"), operator.path("stopped"));
    let mut child = operator
        .ix(&["local", "ephemeral", "run", "--skip-auth"])
        .args(["--profile", &format!("{}:development", stack::STACK)])
        .args(["--", "/bin/sh", "-c"])
        .arg("echo \"$IX_KIND_CLUSTER_NAME\" > \"$RUNNING\"; while ! test -e \"$STOPPED\"; do sleep 1; done")
        .env("RUNNING", &running)
        .env("STOPPED", &stopped)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_mins(30);
    let name = loop {
        let name = fs::read_to_string(&running).unwrap_or_default();
        if !name.trim().is_empty() {
            break name.trim().to_owned();
        }
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            run(&mut operator.ix(&["local", "ephemeral", "cleanup"]))?;
            return Err("the run did not start its command".into());
        }
        thread::sleep(Duration::from_millis(500));
    };
    // SIGKILL, so the run cannot delete its own cluster.
    child.kill()?;
    child.wait()?;
    fs::write(&stopped, "")?;
    let left = throwaway_clusters()?.contains(&name);
    let cleaned = run(&mut operator.ix(&["local", "ephemeral", "cleanup"]));
    assert!(left, "the killed run had no cluster {name}");
    assert!(cleaned?.contains(&name));
    let after = throwaway_clusters()?;
    assert!(!after.contains(&name), "{after:?}");
    assert!(!operator.path("home/.ix/clusters").join(&name).exists());
    Ok(())
}

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and curl; creates two throwaway clusters"]
#[trace("FR-185-AC-9")]
fn two_throwaway_runs_at_once_do_not_disturb_each_other() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let operator = stack_operator()?;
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
            .arg("--")
            .arg(std::env::current_exe()?)
            .args([
                "--exact",
                "ephemeral_probe_child",
                "--ignored",
                "--nocapture",
            ])
            .env("MEETING", &meeting)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let runs = [spawn("logs-one")?, spawn("logs-two")?];
    let outputs = thread::scope(|scope| {
        let waits = runs.map(|child| scope.spawn(|| child.wait_with_output()));
        waits.map(std::thread::ScopedJoinHandle::join)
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

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates one disposable cluster"]
#[trace("FR-066-AC-4", "FR-070-AC-2")]
fn an_interrupted_init_resumes_and_a_covered_certificate_is_not_reissued() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let name = &pair.names[0];
    let init: &[&str] = &["local", "init", "--skip-auth"];

    let mut first = pair
        .route(name, init)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // The exported entry shows that the cluster exists and its infrastructure does not.
    let deadline = Instant::now() + Duration::from_secs(300);
    while pair.entry(name).is_err() {
        if first.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = first.kill();
            first.wait()?;
            return Err("init did not reach its infrastructure phase".into());
        }
        thread::sleep(Duration::from_millis(200));
    }
    run(Command::new("kill").args(["-INT", &first.id().to_string()]))?;
    assert!(!first.wait()?.success(), "the interrupted init succeeded");
    let node = || {
        run(Command::new("docker")
            .args(["inspect", "--format", "{{.Id}}"])
            .arg(format!("{name}-control-plane")))
    };
    let before = node()?;

    pair.ix(name, init)?;
    assert_eq!(node()?, before, "the retry replaced the cluster");

    let issued = pair.certificates(name)?;
    pair.ix(name, &["local", "cluster", "refresh-cert", "--if-needed"])?;
    assert_eq!(pair.certificates(name)?, issued);

    // One more LAN suffix leaves both certificates without coverage, so both are reissued.
    run(pair
        .route(name, &["local", "cluster", "refresh-cert"])
        .env("IX_INTERNAL_BASE_DOMAINS", format!("{DOMAIN},second.test")))?;
    let reissued = pair.certificates(name)?;
    assert!(
        reissued
            .iter()
            .zip(&issued)
            .all(|(now, before)| now != before),
        "{issued:?} {reissued:?}"
    );
    Ok(())
}

/// An identity service with the parts that init uses: the settings, the container and the
/// administrator command. Only the program behind the command is synthetic.
const IDENTITY: &str = r#"apiVersion: v1
kind: ConfigMap
metadata:
  name: identity-config
data:
  IDENTITY_PUBLIC_BASE_URL: {{ .Values.global.publicBaseUrl | quote }}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: identity-program
data:
  python: |
    #!/bin/sh
    # python -m identity.cli init-admin --output json --email ADDRESS
    test "$2 $3" = "identity.cli init-admin" || exit 64
    if ! mkdir /state/admin 2> /dev/null; then
      echo '{"error":"admin_exists"}' >&2
      exit 2
    fi
    expires=$(date -u -d "@$(($(date +%s) + 3600))" +%Y-%m-%dT%H:%M:%SZ)
    printf '{"user_id":"d55b9574-9bd5-4d8a-98fb-25706ded5d1c","email":"%s","username":"admin",' "$7"
    printf '"password":"synthetic-once","expires_at":"%s","login_url":"http://ignored.test"}' "$expires"
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: identity
spec:
  selector:
    matchLabels: {app: identity}
  template:
    metadata:
      labels: {app: identity}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: fastapi
          image: busybox:1.36
          command: [sh, -c, 'echo "$IDENTITY_PUBLIC_BASE_URL" > /state/index.html; exec httpd -f -p 8080 -h /state']
          env: [{name: PATH, value: "/program:/bin:/usr/bin"}]
          envFrom: [{secretRef: {name: identity-secrets, optional: true}}, {configMapRef: {name: identity-config}}]
          volumeMounts: [{name: program, mountPath: /program}, {name: state, mountPath: /state}]
      volumes:
        - name: program
          configMap: {name: identity-program, defaultMode: 365}
        - name: state
          emptyDir: {}
---
apiVersion: v1
kind: Service
metadata:
  name: identity
spec:
  selector: {app: identity}
  ports: [{port: 80, targetPort: 8080}]
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: identity
spec:
  ingressClassName: nginx
  tls:
    - hosts: [identity.pair.test]
  rules:
    - host: identity.pair.test
      http:
        paths:
          - path: /
            pathType: Prefix
            backend: {service: {name: identity, port: {number: 80}}}
"#;

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and curl; creates one disposable cluster"]
#[trace("FR-055-AC-6", "FR-096-AC-1", "FR-096-AC-4", "FR-184-AC-6")]
fn an_init_with_identity_seeds_the_administrator_once() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let name = &pair.names[0];
    pair.operator.publish(&Published::new(
        "auth",
        "auth",
        &[
            ("Chart.yaml", "apiVersion: v2\nname: auth\nversion: 1.0.0\n"),
            ("values.yaml", "global: {}\n"),
            ("templates/identity.yaml", IDENTITY),
        ],
    )?)?;
    pair.operator.settings(
        "local.yaml",
        "domain:\n  publicBaseUrl: https://identity.pair.test\n",
    )?;
    let init = pair.ix(name, &["local", "init"])?;
    let port = https_port(&init)?;
    // The links of identity and the published login name the port of this cluster.
    let address = format!("https://identity.pair.test:{port}");
    assert_eq!(page("identity", &port)?.trim(), address);
    assert!(init.contains(&format!("{address}/login")), "{init}");
    assert!(init.contains("admin@pair.test"), "{init}");
    let published = || {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(pair.kubeconfig())
            .args(["--context", &format!("kind-{name}"), "-n", "system"])
            .args(["get", "secret", "admin-bootstrap", "-o"])
            .arg("go-template={{.metadata.uid}} {{.metadata.resourceVersion}} {{base64decode .data.password}} {{base64decode .data.login_url}}"))
    };
    let first = published()?;
    assert!(
        first.ends_with(&format!(" synthetic-once {address}/login")),
        "{first}"
    );

    // A second init cannot prove the earlier seed, so it says so and changes no credential.
    let again = pair.route(name, &["local", "init"]).output()?;
    assert!(!again.status.success(), "{}", text(&again));
    assert!(
        text(&again).contains("An administrator already exists."),
        "{}",
        text(&again)
    );
    assert_eq!(published()?, first);
    Ok(())
}

/// The name of the identity image in the archive.
const IDENTITY_IMAGE: &str = "ghcr.io/agent-ix/identity:latest";

/// The label of the identity pods in the real chart.
const IDENTITY_PODS: &str = "app.kubernetes.io/instance=identity";

/// The PostgreSQL server and the administrator Secret that the identity chart expects, and a
/// registry that only the node itself reaches.
const DATABASE: &str = r"apiVersion: v1
kind: Secret
metadata: {name: postgres-secret, namespace: auth}
stringData: {POSTGRES_PASSWORD: synthetic}
---
apiVersion: v1
kind: Pod
metadata: {name: postgres, namespace: platform, labels: {app: postgres}}
spec:
  containers:
    - name: postgres
      image: postgres:16-alpine
      env: [{name: POSTGRES_PASSWORD, value: synthetic}]
      readinessProbe:
        exec: {command: [pg_isready, -h, 127.0.0.1, -U, postgres]}
        periodSeconds: 2
---
apiVersion: v1
kind: Service
metadata: {name: postgres, namespace: platform}
spec:
  selector: {app: postgres}
  ports: [{port: 5432}]
---
apiVersion: v1
kind: Pod
metadata: {name: registry, namespace: platform}
spec:
  hostNetwork: true
  containers:
    - name: registry
      image: registry:2
      env: [{name: REGISTRY_HTTP_ADDR, value: '127.0.0.1:5000'}]
";

/// `IX_IDENTITY_INPUTS` is a directory with `auth.tgz`, the packaged umbrella chart of version
/// `IX_IDENTITY_CHART_VERSION`, and `images.tar`, a Docker archive with [`IDENTITY_IMAGE`].
#[test]
#[ignore = "needs IX_IDENTITY_INPUTS, IX_IDENTITY_CHART_VERSION, Docker, kind, kubectl, Helm and curl; creates one disposable cluster"]
#[trace("FR-055-AC-6", "FR-096-AC-1", "FR-096-AC-4", "FR-184-AC-6")]
fn an_init_installs_the_real_identity_chart() -> Test {
    let inputs = PathBuf::from(std::env::var("IX_IDENTITY_INPUTS")?).canonicalize()?;
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let name = &pair.names[0];
    let kubectl = |args: &[&str]| pair.kubectl(name, args);
    // The database and the image must be there before the identity release.
    let port = https_port(&pair.ix(name, &["local", "init", "--skip-auth"])?)?;
    pair.serve_providers(name, &inputs.join("images.tar"))?;
    pair.operator.publish(&Published::packaged(
        "auth",
        &std::env::var("IX_IDENTITY_CHART_VERSION")?,
        DeployableRole::App,
        "auth",
        fs::read(inputs.join("auth.tgz"))?,
    )?)?;
    pair.operator.settings(
        "local.yaml",
        "domain:\n  publicBaseUrl: https://identity.pair.test\n",
    )?;
    // Only identity takes part in init. The other two services have no image here.
    let values = pair
        .operator
        .path(&format!("state/clusters/{name}/values.d"));
    fs::create_dir_all(&values)?;
    fs::write(
        values.join("auth.yaml"),
        "auth-service: {ix-service: {replicaCount: 0}}\npermission-service: {ix-service: {replicaCount: 0}}\n",
    )?;
    let route = || {
        let mut init = pair.route(name, &["local", "init"]);
        init.env("IX_IMAGE_REGISTRY", "localhost:5000");
        init
    };
    let init = run(&mut route()).map_err(|error| {
        let pods = kubectl(&["-n", "auth", "describe", "pods", "-l", IDENTITY_PODS]);
        let logs = kubectl(&["-n", "auth", "logs", "-l", IDENTITY_PODS, "--tail=40"]);
        format!("{error}\n{pods:?}\n{logs:?}")
    })?;
    let address = format!("https://identity.pair.test:{port}");
    assert!(init.contains(&format!("{address}/login")), "{init}");
    let origin = kubectl(&[
        "-n",
        "auth",
        "get",
        "configmap",
        "identity-config",
        "-o",
        "jsonpath={.data.IDENTITY_PUBLIC_BASE_URL}",
    ])?;
    assert_eq!(origin, address);
    let host = format!("identity.{DOMAIN}");
    run(Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--insecure",
            "--max-time",
            "30",
        ])
        .args(["--retry", "10", "--retry-all-errors", "--resolve"])
        .arg(format!("{host}:{port}:127.0.0.1"))
        .arg(format!("{address}/health")))?;

    let administrators = || {
        kubectl(&[
            "-n",
            "platform",
            "exec",
            "postgres",
            "--",
            "psql",
            "-U",
            "postgres",
            "-d",
            "identity",
            "-At",
            "-c",
            r#"SELECT username, email, temp_credential_origin FROM "user""#,
        ])
    };
    let seeded = administrators()?;
    assert_eq!(seeded.trim(), "admin|admin@pair.test|admin_bootstrap");
    let secret = || {
        kubectl(&[
            "-n",
            "system",
            "get",
            "secret",
            "admin-bootstrap",
            "-o",
            "jsonpath={.metadata.uid}/{.metadata.resourceVersion}",
        ])
    };
    let published = secret()?;

    let again = route().output()?;
    assert!(!again.status.success(), "{}", text(&again));
    assert!(
        text(&again).contains("An administrator already exists."),
        "{}",
        text(&again)
    );
    assert_eq!((administrators()?, secret()?), (seeded, published));
    Ok(())
}

/// The pinned releases that init installs.
const RELEASES: [(&str, &str); 2] = [
    (
        "manager.yaml",
        "https://github.com/jetstack/cert-manager/releases/download/v1.14.5/cert-manager.yaml",
    ),
    (
        "ingress.yaml",
        "https://raw.githubusercontent.com/kubernetes/ingress-nginx/controller-v1.15.1/deploy/static/provider/kind/deploy.yaml",
    ),
];

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and curl; creates one disposable cluster"]
#[trace("FR-066-AC-6", "FR-066-AC-8")]
fn an_offline_init_repairs_a_cluster_without_a_network() -> Test {
    let _turn = CLUSTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let pair = Pair::create()?;
    let name = &pair.names[0];
    let node = format!("{name}-control-plane");
    let port = https_port(&pair.ix(name, &["local", "init", "--skip-auth"])?)?;
    let kubectl = |args: &[&str]| {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(pair.kubeconfig())
            .args(["--context", &format!("kind-{name}")])
            .args(args))
    };

    // Everything that a network supplied is now local: two manifests and one selected chart.
    for (file, url) in RELEASES {
        let release = run(Command::new("curl").args(["--fail", "--silent", "--location", url]))?;
        let cached = release.replace("imagePullPolicy: IfNotPresent", "imagePullPolicy: Never");
        assert_ne!(cached, release);
        fs::write(pair.operator.path(file), cached)?;
    }
    let published = Published::new(
        "web",
        "apps",
        &[
            ("Chart.yaml", "apiVersion: v2\nname: web\nversion: 1.0.0\n"),
            ("values.yaml", "marker: offline\n"),
            ("templates/all.yaml", &WEB.replace("NAME", "web")),
        ],
    )?;
    pair.operator.publish(&published)?;

    pair.operator
        .settings("local.yaml", "cluster:\n  extraApps: [web]\n")?;

    // The cluster lost its ingress controller, and neither side has a network.
    let deployments = ["get", "deployments", "-A", "-o", "name"];
    kubectl(&[
        "delete",
        "deployment",
        "ingress-nginx-controller",
        "-n",
        "ingress-nginx",
    ])?;
    let damaged = kubectl(&deployments)?;
    let inside = |args: &[&str]| run(Command::new("docker").args(["exec", &node]).args(args));
    let gateway = inside(&["ip", "route", "show", "default"])?;
    let gateway = gateway
        .split_whitespace()
        .nth(2)
        .ok_or("the node has no default route")?;
    // A dead gateway, because the Service addresses of the cluster also need a default route.
    let subnet = gateway.split('.').take(2).collect::<Vec<_>>().join(".");
    let dead = format!("{subnet}.255.250");
    let route = |via: &str| {
        inside(&[
            "ip", "route", "replace", "default", "via", via, "dev", "eth0",
        ])
    };
    route(&dead)?;
    assert!(inside(&["crictl", "pull", "busybox:1.35"]).is_err());
    let offline = || {
        let mut command = pair.route(name, &["local", "init", "--skip-auth", "--offline"]);
        for (flag, (file, _)) in ["--cert-manager-manifest", "--ingress-manifest"]
            .iter()
            .zip(RELEASES)
        {
            command.arg(flag).arg(pair.operator.path(file));
        }
        for proxy in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            command.env(proxy, "http://127.0.0.1:9");
        }
        command
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .env_remove("IX_GHCR_TOKEN");
        command
    };

    let refused = offline().output()?;
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("busybox:1.36"),
        "{}",
        text(&refused)
    );
    assert_eq!(kubectl(&deployments)?, damaged);

    route(gateway)?;
    inside(&["crictl", "pull", "busybox:1.36"])?;
    route(&dead)?;
    run(&mut offline())?;
    let policies = kubectl(&[
        "get",
        "deployments",
        "-A",
        "-l",
        "app.kubernetes.io/instance in (cert-manager, ingress-nginx)",
        "-o",
        "jsonpath={range .items[*]}{.spec.template.spec.containers[*].imagePullPolicy} {end}",
    ])?;
    assert_eq!(policies.trim(), ["Never"; 4].join(" "));
    assert!(page("web", &port)?.starts_with("offline"));
    Ok(())
}

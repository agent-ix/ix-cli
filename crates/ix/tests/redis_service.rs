// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Deploy the production Redis chart as an independent source service on Linux.
//!
//! Set `IX_REDIS_HOST` to the built ix executable and `IX_REDIS_DEV` to an isolated
//! development root. Stage the unchanged chart fixture under that root:
//! `git archive --prefix=redis/helm/ -o /absolute/chart.tar CHART_REVISION:helm/redis`
//! then `tar xf /absolute/chart.tar -C /absolute/dev`. The standalone chart belongs
//! at `redis/helm/Chart.yaml`. The nested chart path selects an umbrella whose
//! dependencies become the releases, and this service has none. Run only on a
//! dedicated Docker host with kind, kubectl and Helm. Prepare the chart image with
//! `docker image save --platform linux/amd64 -o /absolute/redis.tar redis:7` on
//! `x86_64` and set `IX_REDIS_IMAGE_ARCHIVE` to that absolute archive path.
//! The test also builds directly with rustc --test for an external host under test.

#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

type Test<T = ()> = Result<T, Box<dyn Error>>;

fn run(command: &mut Command) -> Test<String> {
    let output = command.stdin(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(format!(
            "{command:?} failed ({}): {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

enum Ownership {
    Created,
    Verified(String),
}

/// Only clusters created under the fresh, private kubeconfig are eligible for cleanup.
struct Lab {
    root: PathBuf,
    host: PathBuf,
    dev: PathBuf,
    target: String,
    guard: String,
    owned: BTreeMap<String, Ownership>,
}

impl Lab {
    fn create() -> Test<Self> {
        let host = fs::canonicalize(env::var_os("IX_REDIS_HOST").ok_or("missing IX_REDIS_HOST")?)?;
        let dev = fs::canonicalize(env::var_os("IX_REDIS_DEV").ok_or("missing IX_REDIS_DEV")?)?;
        let image = PathBuf::from(
            env::var_os("IX_REDIS_IMAGE_ARCHIVE").ok_or("missing IX_REDIS_IMAGE_ARCHIVE")?,
        );
        if !image.is_absolute() || !image.is_file() {
            return Err(
                "IX_REDIS_IMAGE_ARCHIVE must be an absolute path to an image archive".into(),
            );
        }
        let chart = dev.join("redis/helm");
        if !host.is_file()
            || !chart.join("Chart.yaml").is_file()
            || chart.join("redis/Chart.yaml").exists()
        {
            return Err("expected an ix executable and a standalone redis/helm/Chart.yaml".into());
        }
        let id = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let root = env::temp_dir().join(format!("ix-redis-{}", id.trim()));
        DirBuilder::new().mode(0o700).create(&root)?;
        let mut lab = Self {
            root,
            host,
            dev,
            target: format!("redis-{}", id.trim()),
            guard: format!("guard-{}", id.trim()),
            owned: BTreeMap::new(),
        };
        for name in [lab.target.clone(), lab.guard.clone()] {
            if !lab.nodes(&name)?.is_empty() {
                return Err(format!("cluster name already in use: {name}").into());
            }
            run(lab
                .command("kind")
                .args([
                    "create",
                    "cluster",
                    "--wait",
                    "180s",
                    "--name",
                    &name,
                    "--kubeconfig",
                ])
                .arg(lab.root.join("config")))?;
            lab.owned.insert(name.clone(), Ownership::Created);
            lab.verify_created(&name)?;
        }
        // Keep the guard current. Only the named target may receive a release.
        run(lab
            .command("kind")
            .args(["load", "image-archive"])
            .arg(image)
            .args(["--name", &lab.target]))?;
        Ok(lab)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.root)
            .env("KUBECONFIG", self.root.join("config"))
            .env("IX_DEV_DIR", &self.dev)
            .env("IX_KIND_CLUSTER_NAME", &self.target)
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("NO_COLOR", "1");
        command
    }

    fn ix(&self, args: &[&str]) -> Test<String> {
        let mut command = self.command("timeout");
        command.arg("480s").arg(&self.host).arg("local").args(args);
        let result = run(&mut command)?;
        eprintln!("ix local {args:?}: {result}");
        Ok(result)
    }

    fn kubectl(&self, cluster: &str, args: &[&str]) -> Test<String> {
        run(self
            .command("kubectl")
            .args([
                "--context",
                &format!("kind-{cluster}"),
                "--request-timeout=120s",
            ])
            .args(args))
    }

    fn platform(&self, args: &[&str]) -> Test<String> {
        self.kubectl(&self.target, &[&["-n", "platform"][..], args].concat())
    }

    fn pod(&self) -> Test<String> {
        self.platform(&["rollout", "status", "deployment/redis", "--timeout=120s"])?;
        let pod = self.platform(&["get", "pods", "-l", "app=redis", "-o", "name"])?;
        if !pod.starts_with("pod/redis-") || pod.lines().count() != 1 {
            return Err(format!("expected one Redis pod, found {pod:?}").into());
        }
        Ok(pod)
    }

    fn redis(&self, pod: &str, args: &[&str]) -> Test<String> {
        self.platform(
            &[
                &[
                    "exec",
                    pod,
                    "--",
                    "redis-cli",
                    "--raw",
                    "-h",
                    "redis.platform.svc.cluster.local",
                ][..],
                args,
            ]
            .concat(),
        )
    }

    /// The chart has no readiness probe. Wait for DNS, service endpoints and AOF replay.
    fn wait_for_redis(&self, pod: &str) -> Test {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let reply = self.redis(pod, &["PING"]);
            if matches!(&reply, Ok(value) if value == "PONG") {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("Redis did not answer through its Service: {reply:?}").into());
            }
            thread::sleep(Duration::from_secs(2));
        }
    }

    fn guard_marker(&self) -> Test<String> {
        self.kubectl(
            &self.guard,
            &[
                "get",
                "namespaces",
                "-o",
                "custom-columns=NAME:.metadata.name,UID:.metadata.uid",
                "--no-headers",
                "--sort-by=.metadata.name",
            ],
        )
    }

    fn nodes(&self, name: &str) -> Test<String> {
        run(self.command("timeout").args([
            "15s",
            "docker",
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("label=io.x-k8s.kind.cluster={name}"),
            "--format",
            "{{.ID}}",
        ]))
    }

    /// The unique cluster label and exact control-plane name must identify one container.
    fn node_id(&self, name: &str) -> Test<String> {
        let node = self.nodes(name)?;
        let control = run(self.command("timeout").args([
            "15s",
            "docker",
            "inspect",
            "--type=container",
            "--format",
            "{{.Id}}",
            &format!("{name}-control-plane"),
        ]))?;
        if node.len() != 64 || node != control {
            return Err(format!("expected exactly one kind node for {name}").into());
        }
        Ok(node)
    }

    fn verify_created(&mut self, name: &str) -> Test {
        let current = self.node_id(name)?;
        match self.owned.get_mut(name) {
            Some(state @ Ownership::Created) => *state = Ownership::Verified(current),
            Some(Ownership::Verified(expected)) if *expected == current => {}
            _ => return Err(format!("refusing cleanup of unowned cluster {name}").into()),
        }
        Ok(())
    }

    fn remove(&mut self, name: &str) -> Test {
        self.verify_created(name)?;
        run(self
            .command("timeout")
            .args([
                "60s",
                "kind",
                "delete",
                "cluster",
                "--name",
                name,
                "--kubeconfig",
            ])
            .arg(self.root.join("config")))?;
        Ok(())
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in self.owned.keys().cloned().collect::<Vec<_>>() {
            for attempt in 1..=3 {
                if let Err(error) = self.remove(&name) {
                    eprintln!("cleanup attempt {attempt} failed for {name}: {error}");
                }
                if self.nodes(&name).is_ok_and(|nodes| nodes.is_empty()) {
                    break;
                }
                if attempt == 3 {
                    eprintln!("could not confirm safe cleanup of {name}");
                } else {
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("temporary directory cleanup failed: {error}");
        }
    }
}

/// Trace: FR-065-AC-2, FR-069-AC-2, FR-110-AC-1, FR-161-AC-3
/// Provenance: AGE-2381, chart fixture FR-001-AC-3.
#[test]
#[ignore = "needs an isolated Docker host, the ix binary and production Redis chart"]
fn redis_service_survives_pod_replacement() -> Test {
    let mut lab = Lab::create()?;
    let before = lab.guard_marker()?;
    assert!(before.contains("kube-system"));
    let up = ["up", "--from-source", "redis"];
    let first_up = lab.ix(&up)?;
    let selected = format!("Cluster: {}", lab.target);
    assert!(first_up.lines().any(|line| line == selected));
    assert!(first_up.contains("platform/redis: converged"));
    let pod = lab.pod()?;
    lab.wait_for_redis(&pod)?;
    let restarts = [
        "get",
        &pod,
        "-o",
        "jsonpath={.status.containerStatuses[?(@.name=='redis')].restartCount}",
    ];
    let initial_restarts = lab.platform(&restarts)?.parse::<u32>()?;
    let claim = ["get", "pvc/redis-pvc", "-o", "jsonpath={.metadata.uid}"];
    let uid = lab.platform(&claim)?;
    assert!(!uid.is_empty());
    let revision = ["get", "secret", "-l", "owner=helm,name=redis", "-o", "name"];
    let first = lab.platform(&revision)?;
    assert_eq!(first, "secret/sh.helm.release.v1.redis.v1");
    // Display tables can wrap long kind names. Read the node identity from the API.
    assert!(
        lab.ix(&["status"])?
            .lines()
            .any(|line| line.trim().ends_with("All pods healthy."))
    );
    assert_eq!(
        lab.kubectl(&lab.target, &["get", "nodes", "-o", "name"])?,
        format!("node/{}-control-plane", lab.target)
    );
    let second_up = lab.ix(&up)?;
    assert!(second_up.lines().any(|line| line == selected));
    assert!(second_up.contains("platform/redis: unchanged"));
    assert_eq!(lab.platform(&revision)?, first);
    assert_eq!(lab.pod()?, pod);
    assert_eq!(lab.platform(&restarts)?.parse::<u32>()?, initial_restarts);
    assert_eq!(lab.redis(&pod, &["SET", "ix:probe", &lab.target])?, "OK");
    assert_eq!(lab.redis(&pod, &["GET", "ix:probe"])?, lab.target);

    lab.platform(&["delete", &pod, "--wait=true", "--timeout=120s"])?;
    let replacement = lab.pod()?;
    assert_ne!(replacement, pod);
    lab.wait_for_redis(&replacement)?;
    assert_eq!(lab.platform(&claim)?, uid);
    assert_eq!(lab.redis(&replacement, &["GET", "ix:probe"])?, lab.target);
    eprintln!("Redis DNS PING/SET/GET and recovery passed: {pod} -> {replacement}, PVC {uid}");

    lab.ix(&["halt", "--from-source", "redis"])?;
    assert_eq!(lab.platform(&revision)?, "");
    // A PVC remains protected until the last pod using it has terminated.
    lab.platform(&["wait", "--for=delete", &replacement, "--timeout=120s"])?;
    lab.platform(&["wait", "--for=delete", "pvc/redis-pvc", "--timeout=120s"])?;
    assert_eq!(
        lab.platform(&[
            "get",
            "deployment/redis",
            "service/redis",
            "pvc/redis-pvc",
            "--ignore-not-found",
            "-o",
            "name"
        ])?,
        ""
    );
    lab.verify_created(&lab.target.clone())?;
    lab.verify_created(&lab.guard.clone())?;
    lab.ix(&["cluster", "down", "--yes"])?;
    lab.owned.remove(&lab.target);
    assert_eq!(lab.guard_marker()?, before);
    lab.remove(&lab.guard.clone())?;
    lab.owned.clear();
    let clusters = run(lab.command("kind").args(["get", "clusters"]))?;
    assert!(
        !clusters
            .lines()
            .any(|name| name == lab.target || name == lab.guard)
    );
    Ok(())
}

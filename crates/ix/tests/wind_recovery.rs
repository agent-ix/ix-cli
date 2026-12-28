// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The two versions of the North Reach Wind recovery plan on the staged Rust host.
//! See docs/wind-recovery.md for the private inputs and the dedicated Linux runner.

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]
#![allow(
    clippy::indexing_slicing,
    reason = "a missing member of a JSON report reads as null"
)]

#[path = "support/approval.rs"]
#[allow(dead_code, reason = "one of two helpers is used")]
mod approval;
#[path = "support/no_charts.rs"]
mod no_charts;
#[path = "support/package.rs"]
mod package;
#[path = "wind_recovery/records.rs"]
mod records;
#[path = "support/stack.rs"]
#[allow(dead_code, reason = "one profile of the synthetic stack is deployed")]
mod stack;

use std::env;
use std::error::Error;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_marketplace::CatalogSources;
use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::TempDir;

type Test<T = ()> = Result<T, Box<dyn Error>>;
const NS: &str = "wind-recovery";
const HOLDER: &str = "deployment/custody";
const SERVICE: &str = "deployment/wind-lab";

fn run(command: &mut Command) -> Test<Vec<u8>> {
    let out = command.output()?;
    if !out.status.success() {
        return Err(format!(
            "{command:?} {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(out.stdout)
}
fn text(c: &mut Command) -> Test<String> {
    Ok(String::from_utf8(run(c)?)?.trim().to_owned())
}

/// The record namespace also selects the local checkout and its site values file.
fn fixture_repository() -> Test<String> {
    let repo = env::var("IX_WIND_REPO")?;
    let (owner, name) = repo
        .split_once('/')
        .ok_or("IX_WIND_REPO needs owner/name")?;
    for part in [owner, name] {
        if part.is_empty()
            || part.starts_with('-')
            || !part
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err("invalid recovery fixture name".into());
        }
    }
    Ok(repo)
}

enum Cluster {
    Absent,
    /// kind returned success, but the first Docker lookup can still fail.
    Created,
    Owned(String),
}

/// The only private key outside Kubernetes is the disposable evidence signer.
/// Nothing under the operator's home enters a command environment.
struct Lab {
    root: TempDir,
    inputs: PathBuf,
    name: String,
    repo: String,
    cluster: Cluster,
    evidence: PathBuf,
    /// Whether `ix local ephemeral run` makes and deletes the clusters.
    throwaway: bool,
    /// The run that holds the current throwaway cluster.
    holder: Option<Child>,
}

impl Lab {
    fn create(throwaway: bool) -> Test<Self> {
        let inputs = PathBuf::from(env::var("IX_WIND_INPUTS")?).canonicalize()?;
        let root = TempDir::new()?;
        let name = format!(
            "ix-wind-{}",
            root.path()
                .file_name()
                .ok_or("isolated name")?
                .to_string_lossy()
                .to_ascii_lowercase()
                .replace('.', "")
        );
        let evidence = inputs.join(format!("results-{name}"));
        fs::create_dir(&evidence)?;
        eprintln!("Wind evidence {}", evidence.display());
        let lab = Self {
            root,
            inputs,
            name,
            repo: fixture_repository()?,
            cluster: Cluster::Absent,
            evidence,
            throwaway,
            holder: None,
        };
        let tool = lab.inputs.join("ix");
        let report: Value =
            serde_json::from_slice(&run(lab.cmd(&tool).args(["version", "--json"]))?)?;
        assert_eq!(report["source_state"], "clean");
        fs::write(
            lab.evidence.join("identity.json"),
            serde_json::to_vec(&report)?,
        )?;
        let chart = lab.path("dev").join(lab.chart_name()?).join("helm");
        fs::create_dir_all(&chart)?;
        run(lab.cmd("cp").arg("-R").arg(lab.kit("helm/.")).arg(&chart))?;
        let image = fs::read_to_string(lab.kit("image-ref"))?;
        assert!(
            image
                .trim()
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"-.:/".contains(&v))
        );
        fs::write(
            chart.join("values.yaml"),
            format!("image: {}\nrecovery: false\n", image.trim()),
        )?;
        fs::create_dir_all(lab.path("config/ix/values.d"))?;
        Ok(lab)
    }
    fn chart_name(&self) -> Test<&str> {
        self.repo
            .split_once('/')
            .map(|(_, name)| name)
            .ok_or_else(|| "fixture chart name".into())
    }
    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }
    fn kit(&self, relative: &str) -> PathBuf {
        self.inputs.join("wind-kit").join(relative)
    }
    fn cmd(&self, name: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(name);
        c.env_clear()
            .current_dir(self.root.path())
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("IX_DEV_DIR", self.path("dev"))
            .env("IX_KIND_CLUSTER_NAME", &self.name)
            .env("KUBECONFIG", self.path("config.yaml"))
            .env("IX_UPDATE_CHECK", "false")
            .env("IX_OFFICIAL_CATALOG", "off")
            // A busy host can download the images slowly.
            .env("IX_CERT_MANAGER_TIMEOUT_SECONDS", "900")
            .env("IX_INGRESS_NGINX_TIMEOUT_SECONDS", "900")
            .env("IX_CERT_WAIT_TIMEOUT_SECONDS", "600")
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C");
        c
    }
    fn ix(&self, args: &[&str]) -> Test<String> {
        let mut c = self.cmd("timeout");
        c.arg("1800s")
            .arg(self.inputs.join("ix"))
            .arg("local")
            .args(args);
        let answer = text(&mut c)?;
        eprintln!("ix local {args:?}: {answer}");
        Ok(answer)
    }
    fn kube(&self, args: &[&str]) -> Command {
        let mut c = self.cmd("kubectl");
        c.args(["--context", &format!("kind-{}", self.name), "-n", NS])
            .args(args);
        c
    }
    fn nodes(&self) -> Test<String> {
        text(self.cmd("timeout").args([
            "15s",
            "docker",
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            &format!("label=io.x-k8s.kind.cluster={}", self.name),
        ]))
    }
    fn start(&mut self) -> Test {
        assert!(matches!(self.cluster, Cluster::Absent));
        if self.throwaway {
            self.hold_throwaway()?;
        } else {
            self.create_cluster()?;
        }
        self.cluster = Cluster::Created;
        let id = self.own_node()?;
        self.cluster = Cluster::Owned(id);
        run(self
            .cmd("kind")
            .args(["load", "image-archive"])
            .arg(self.kit("wind-image.tar"))
            .args(["--name", &self.name]))?;
        Ok(())
    }

    fn create_cluster(&self) -> Test {
        let node = env::var("IX_WIND_NODE")?;
        run(self.cmd("docker").args(["image", "inspect", &node]))?;
        assert!(self.nodes()?.is_empty());
        run(self
            .cmd("kind")
            .args([
                "create",
                "cluster",
                "--name",
                &self.name,
                "--image",
                &node,
                "--wait",
                "180s",
                "--kubeconfig",
            ])
            .arg(self.path("config.yaml")))?;
        Ok(())
    }

    /// Install the synthetic stack, whose profile the throwaway runs deploy. Their init has no
    /// default release.
    fn install_stack(&self) -> Test {
        let settings = self.path("config/ix/config.d");
        fs::DirBuilder::new().mode(0o700).create(&settings)?;
        // ix reads only a settings file that no other user can read.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(settings.join("local.yaml"))?
            .write_all(b"cluster:\n  defaultTags: []\n")?;
        // The run names the configuration root to its children, so their cache is below it.
        no_charts::store(&self.path("config/ix/cache"))?;
        let catalog = self.path("catalog");
        fs::create_dir(&catalog)?;
        CatalogSources::new(self.path("config/ix/marketplace")).add(package::source(&catalog)?)?;
        stack::publish_services(&catalog, "1.0.0")?;
        stack::publish_stack(&catalog, "1.0.0", stack::API_DEFAULTS)?;
        let mut install = self.cmd(self.inputs.join("ix"));
        install.args(["install", stack::STACK]);
        let installed = approval::answer(install, "y");
        assert!(installed.status.success(), "{installed:?}");
        Ok(())
    }

    /// Start one throwaway run, whose command waits while the drill uses the cluster.
    fn hold_throwaway(&mut self) -> Test {
        let ready = self.path("ready");
        let mut child = self
            .cmd(self.inputs.join("ix"))
            .args(["local", "ephemeral", "run", "--skip-auth", "--logs-dir"])
            .arg(self.evidence.join("throwaway-logs"))
            .args(["--profile", &format!("{}:development", stack::STACK)])
            .args(["--", "/bin/sh", "-c"])
            .arg("cp \"$KUBECONFIG\" \"$LAB_CONFIG\" && echo \"$IX_KIND_CLUSTER_NAME\" > \"$READY.new\" && mv \"$READY.new\" \"$READY\" && while ! test -e \"$LOST\"; do sleep 1; done")
            .env("LAB_CONFIG", self.path("config.yaml"))
            .env("READY", &ready)
            .env("LOST", self.path("lost"))
            // The value has the form of a token and opens nothing.
            .env("IX_GHCR_TOKEN", "synthetic")
            .env_remove("IX_KIND_CLUSTER_NAME")
            .env_remove("KUBECONFIG")
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_mins(30);
        while !ready.try_exists()? {
            if let Some(status) = child.try_wait()? {
                return Err(format!("the throwaway run ended early: {status}").into());
            }
            if Instant::now() >= deadline {
                self.holder = Some(child);
                return Err("the throwaway run did not start its command".into());
            }
            thread::sleep(Duration::from_secs(1));
        }
        self.holder = Some(child);
        fs::read_to_string(&ready)?
            .trim()
            .clone_into(&mut self.name);
        assert!(self.name.starts_with("ix-e2e-"), "{}", self.name);
        eprintln!("Throwaway cluster {}", self.name);
        Ok(())
    }

    /// End the current throwaway run, which deletes its cluster.
    fn release_throwaway(&mut self) -> Test {
        let Some(mut child) = self.holder.take() else {
            return Ok(());
        };
        fs::write(self.path("lost"), "")?;
        let status = child.wait()?;
        fs::remove_file(self.path("lost"))?;
        let _ = fs::remove_file(self.path("ready"));
        assert!(status.success(), "the throwaway run failed: {status}");
        Ok(())
    }
    fn own_node(&self) -> Test<String> {
        let id = self.nodes()?;
        let by_name = text(self.cmd("timeout").args([
            "15s",
            "docker",
            "inspect",
            "--type=container",
            "--format",
            "{{.Id}}",
            &format!("{}-control-plane", self.name),
        ]))?;
        if id.is_empty() || id != by_name {
            return Err("cluster label and control-plane identity differ".into());
        }
        if let Cluster::Owned(owned) = &self.cluster
            && id == *owned
        {
            return Ok(id);
        }
        if matches!(self.cluster, Cluster::Created) {
            return Ok(id);
        }
        Err("refusing to touch an unowned cluster".into())
    }

    fn down(&mut self) -> Test {
        self.own_node()?;
        if self.throwaway {
            self.release_throwaway()?;
        } else {
            self.ix(&["cluster", "down", "--yes"])?;
        }
        assert_eq!(self.nodes()?, "");
        self.cluster = Cluster::Absent;
        Ok(())
    }
    fn up(&self, recovery: bool) -> Test {
        let app = self.chart_name()?;
        let site = self.path("config/ix/values.d").join(format!("{app}.yaml"));
        if recovery {
            fs::write(&site, "recovery: true\n")?;
        } else if site.try_exists()? {
            fs::remove_file(&site)?;
        }
        let answer = self.ix(&["up", app, "--from-source", "--plan"])?;
        let site_reports = answer
            .lines()
            .filter(|line| line.starts_with("Site values:"))
            .collect::<Vec<_>>();
        let expected = if recovery {
            vec![format!("Site values: {}", site.display())]
        } else {
            Vec::new()
        };
        assert_eq!(site_reports, expected);
        self.ix(&["up", app, "--from-source"])?;
        let deployment = if recovery { HOLDER } else { SERVICE };
        run(&mut self.kube(&["rollout", "status", deployment, "--timeout=300s"]))?;
        Ok(())
    }
    fn custody(&self, args: &[&str]) -> Command {
        let mut c = self.kube(&["exec", HOLDER, "--"]);
        c.args(args);
        c
    }
    fn load(&self, target: &str, data: &[u8]) -> Test {
        let mut child = self
            .kube(&[
                "exec",
                "-i",
                HOLDER,
                "--",
                "tar",
                "-C",
                target,
                "--no-same-owner",
                "--no-overwrite-dir",
                "-xf",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let wrote = child.stdin.take().ok_or("no tar input")?.write_all(data);
        let status = child.wait()?;
        wrote?;
        assert!(status.success(), "restore into {target}: {status}");
        Ok(())
    }
    fn key_modes(&self) -> Test<Vec<u8>> {
        run(&mut self.custody(&[
            "stat",
            "-c",
            "%a",
            "/keys/signing.key",
            "/keys/signing.pub",
            "/keys/anchor.json",
        ]))
    }

    fn restore_package(&self, package: &[u8]) -> Test {
        run(&mut self.custody(&["mkdir", "/tmp/package"]))?;
        self.load("/tmp/package", package)
    }
    fn check(&self, keys: &str) -> Test<Output> {
        Ok(self
            .custody(&[
                "wind-lab",
                "custody",
                "--keys",
                keys,
                "check-backup",
                "--package",
                "/tmp/package",
            ])
            .output()?)
    }

    fn turbines(&self) -> Test {
        let result = await_readings(|| self.readings(), Duration::from_secs(1));
        if result.is_err() {
            self.save_diagnostics();
        }
        result
    }

    /// A reset can close kubectl itself. Give each probe its own forwarding session.
    fn readings(&self) -> Test<Output> {
        let mut child = self
            .kube(&[
                "port-forward",
                "--address",
                "127.0.0.1",
                "--pod-running-timeout=15s",
                SERVICE,
                ":8080",
            ])
            .stdout(Stdio::piped())
            .spawn()?;
        let result = self.fetch(&mut child);
        let _ = child.kill();
        child.wait()?;
        result
    }

    fn fetch(&self, child: &mut std::process::Child) -> Test<Output> {
        let mut line = String::new();
        // Kubectl also writes a notification for every connection to this pipe.
        // Keep the reader alive until curl has received its response.
        let mut notifications = BufReader::new(child.stdout.take().ok_or("port forward")?);
        notifications.read_line(&mut line)?;
        let bound = line
            .split_whitespace()
            .nth(2)
            .ok_or("forwarding address")?
            .parse::<std::net::SocketAddr>()?;
        assert!(bound.ip().is_loopback());
        Ok(self
            .cmd("curl")
            .args(["-fsS", "--max-time", "3", &format!("http://{bound}/state")])
            .output()?)
    }

    /// Keep event reasons and service diagnostics, never raw messages or credentials.
    fn save_diagnostics(&self) {
        let mut summary = String::new();
        for (label, args) in [
            (
                "events",
                &[
                    "get",
                    "events",
                    "--sort-by=.lastTimestamp",
                    "-o",
                    "custom-columns=TYPE:.type,WHY:.reason,KIND:.involvedObject.kind,NAME:.involvedObject.name",
                ][..],
            ),
            (
                "pods",
                &[
                    "get",
                    "pods",
                    "-o",
                    "custom-columns=NAME:.metadata.name,STATUS:.status.phase,RESTARTS:.status.containerStatuses[*].restartCount,WAIT:.status.containerStatuses[*].state.waiting.reason,LAST:.status.containerStatuses[*].lastState.terminated.reason",
                ][..],
            ),
        ] {
            summary.push_str(label);
            summary.push('\n');
            if let Ok(out) = self.kube(args).arg("--request-timeout=15s").output()
                && out.status.success()
            {
                for row in String::from_utf8_lossy(&out.stdout).lines().rev().take(50) {
                    if row.len() < 256
                        && row
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"- .:<>\t_".contains(&c))
                    {
                        summary.push_str(row);
                        summary.push('\n');
                    }
                }
            }
        }
        for flag in ["--previous=true", "--previous=false"] {
            if let Ok(out) = self
                .kube(&[
                    "logs",
                    SERVICE,
                    flag,
                    "--request-timeout=15s",
                    "--tail=50",
                    "--limit-bytes=8192",
                ])
                .output()
                && out.status.success()
            {
                summary.push_str(flag);
                summary.push('\n');
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let lower = line.to_ascii_lowercase();
                    let labels = [
                        "listening",
                        "memory",
                        "permission denied",
                        "failed",
                        "error",
                        "qemu",
                        "missing",
                        "public key",
                        "image",
                        "timeout",
                        "firmware",
                        "monitor",
                        "signature",
                    ];
                    let found = labels
                        .into_iter()
                        .filter(|term| lower.contains(term))
                        .collect::<Vec<_>>();
                    if !found.is_empty() {
                        summary.push_str(&found.join(" "));
                        summary.push('\n');
                    }
                }
            }
        }
        eprintln!("Wind deployment diagnostics: {summary}");
        if let Err(e) = fs::write(self.evidence.join("deployment.txt"), summary) {
            eprintln!("Unable to write deployment diagnostics: {e}");
        }
    }
}

fn await_readings(mut probe: impl FnMut() -> Test<Output>, spacing: Duration) -> Test {
    for attempt in 1..=30 {
        let result = probe()?;
        if result.status.success() {
            let body = result.stdout;
            let snapshot: Value = serde_json::from_slice(&body)?;
            let mut online: Vec<_> = snapshot["turbines"]
                .as_array()
                .ok_or("turbines")?
                .iter()
                .filter(|t| t["connected"] == true && !t["reading"].is_null())
                .filter_map(|t| t["turbine"].as_str())
                .collect();
            online.sort_unstable();
            if online == ["T-01", "T-02", "T-03", "T-04", "T-05", "T7"] {
                eprintln!("Reporting turbines: {online:?}");
                return Ok(());
            }
        } else if matches!(result.status.code(), Some(7 | 18 | 28 | 52 | 55 | 56)) {
            // Connection refused, truncated reply, timeout, empty reply, send or receive failure.
            eprintln!("Turbine probe {attempt}/30: {}", result.status);
        } else {
            return Err(format!("turbine probe refused: {}", result.status).into());
        }
        if attempt < 30 {
            thread::sleep(spacing);
        }
    }
    Err("turbine readings did not recover after 30 attempts".into())
}

fn require_missing_key(result: &Output) -> Test {
    let refusal = "the package is refused: there is no public key";
    let exit = 22;
    let record = std::str::from_utf8(&result.stderr)?.trim_end();
    // Some kubectl versions append the remote process status.
    if result.status.code() != Some(exit)
        || !result.stdout.is_empty()
        || !(record == refusal
            || record == format!("{refusal}\ncommand terminated with exit code {exit}"))
    {
        return Err(format!("expected a missing-key refusal, got {}", result.status).into());
    }
    Ok(())
}

/// Provenance: AGE-2381 recovery acceptance driver, local transport handling.
#[test]
fn turbine_poll_survives_a_connection_reset() -> Test {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;
    let mut attempts = 0;
    let online = ["T-01", "T-02", "T-03", "T-04", "T-05", "T7"].map(
        |turbine| serde_json::json!({"turbine":turbine,"connected":true,"reading":{"power_kw":42}}),
    );
    await_readings(
        || {
            attempts += 1;
            let (code, stdout) = match attempts {
                1 => (56, Vec::new()),
                2 => (
                    0,
                    serde_json::to_vec(&serde_json::json!({"turbines":online}))?,
                ),
                _ => return Err("extra request after recovery".into()),
            };
            Ok(Output {
                status: ExitStatus::from_raw(code << 8),
                stdout,
                stderr: Vec::new(),
            })
        },
        Duration::ZERO,
    )?;
    assert_eq!(attempts, 2);
    Ok(())
}

/// Provenance: AGE-2381 recovery drill. A half-second over target must not be signed as on time.
#[test]
fn subsecond_overrun_misses_the_recovery_deadline() -> Test {
    use records::minutes_within;
    let budget = Duration::from_secs(60);
    let fraction = Duration::from_millis(500);
    assert_eq!(minutes_within(budget, 1)?, 1);
    assert_eq!(minutes_within(budget + fraction, 2)?, 2);
    assert!(minutes_within(budget + fraction, 1).is_err());
    Ok(())
}

/// Provenance: AGE-2381 recovery drill. Only the custody program's refusal counts.
#[test]
fn unrelated_key_errors_do_not_count_as_the_expected_refusal() -> Test {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;
    let mut response = Output {
        status: ExitStatus::from_raw(22 << 8),
        stdout: Vec::new(),
        stderr: b"the package is refused: there is no public key\n".to_vec(),
    };
    require_missing_key(&response)?;
    response
        .stderr
        .extend_from_slice(b"command terminated with exit code 22\n");
    require_missing_key(&response)?;
    response.status = ExitStatus::from_raw(1 << 8);
    assert!(require_missing_key(&response).is_err());
    response.status = ExitStatus::from_raw(22 << 8);
    response.stderr = b"malformed public key\n".to_vec();
    assert!(require_missing_key(&response).is_err());
    Ok(())
}

impl Drop for Lab {
    fn drop(&mut self) {
        if self.throwaway {
            if let Err(error) = self.release_throwaway() {
                eprintln!("{error}");
            }
            // This deletes only a cluster that a run of this home left behind.
            let _ = self.ix(&["ephemeral", "cleanup"]);
            return;
        }
        if matches!(self.cluster, Cluster::Absent) {
            return;
        }
        for _ in 0..3 {
            if self.own_node().is_ok() {
                let _ = self
                    .cmd("timeout")
                    .args([
                        "60s",
                        "kind",
                        "delete",
                        "cluster",
                        "--name",
                        &self.name,
                        "--kubeconfig",
                    ])
                    .arg(self.path("config.yaml"))
                    .status();
            }
            if self.nodes().is_ok_and(|ids| ids.is_empty()) {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
        eprintln!("Could not confirm safe cleanup of {}", self.name);
    }
}

/// Provenance: AGE-2381 switch-over gate, two-plan recovery drill.
/// Deploy through Rust ix and lose the owned cluster. Require the missing-key
/// refusal, then a byte-identical custody report and six reporting turbines after
/// restoring with the protected key. Only that signed restore may count.
#[test]
#[ignore = "dedicated offline Docker runner, see docs/wind-recovery.md"]
fn wind_recovery_after_cluster_loss() -> Test {
    Lab::create(false)?.both_plans()
}

/// The same drill, in clusters that `ix local ephemeral run` makes. The end of one run is the
/// loss of its cluster, and the recovery takes place in the cluster of the next run.
#[test]
#[ignore = "dedicated Docker runner, see docs/wind-recovery.md"]
#[trace("FR-185-AC-1")]
fn wind_recovery_in_throwaway_clusters() -> Test {
    let mut lab = Lab::create(true)?;
    lab.install_stack()?;
    lab.both_plans()
}

impl Lab {
    fn both_plans(&mut self) -> Test {
        self.signer()?;
        let failed = self.drill(None)?;
        let passed = self.drill(Some(&failed))?;
        self.evidence(&failed, &passed)
    }

    /// The export stays in the test process. Neither tar stream goes into evidence.
    #[expect(
        clippy::too_many_lines,
        reason = "one ordered drill loses and restores one cluster"
    )]
    fn drill(&mut self, earlier: Option<&str>) -> Test<String> {
        let corrected = earlier.is_some();
        let folder = self.plan(corrected)?;
        let original_plan = self.query(&folder, false)?;
        records::order(&self.repo, &original_plan, corrected)?;
        self.start()?;
        let first = Instant::now();
        self.up(false)?;
        self.turbines()?;
        let saved = Instant::now();
        self.up(true)?;
        run(&mut self.custody(&["wind-lab", "custody", "backup", "--out", "/tmp/backup"]))?;
        let package = run(&mut self.custody(&["tar", "-C", "/tmp/backup", "-cf", "-", "."]))?;
        let report = run(&mut self.custody(&["wind-lab", "custody", "report"]))?;
        assert!(!package.is_empty() && !report.is_empty());
        let keys = if corrected {
            // Archive only the control program's files. Including "." makes tar
            // chmod the existing, kubelet-owned volume root on extraction.
            let modes = self.key_modes()?;
            let copy = run(&mut self.custody(&[
                "tar",
                "-C",
                "/keys",
                "-cf",
                "-",
                "--",
                "signing.key",
                "signing.pub",
                "anchor.json",
            ]))?;
            run(&mut self.custody(&["mkdir", "-m", "700", "/tmp/key-copy"]))?;
            self.load("/tmp/key-copy", &copy)?;
            self.restore_package(&package)?;
            let check = self.check("/tmp/key-copy")?;
            assert!(
                check.status.success(),
                "copied key: {}",
                String::from_utf8_lossy(&check.stderr)
            );
            Some((copy, modes))
        } else {
            None
        };
        self.up(false)?;
        self.turbines()?;
        self.refresh(&folder, &original_plan)?;
        let started = records::utc()?;
        let outage = Instant::now();
        let loss = if corrected {
            saved.elapsed()
        } else {
            first.elapsed()
        };
        let old = format!("{}, node {}", self.name, self.own_node()?);
        self.down()?;
        let plan = self.query(&folder, false)?;
        let steps = records::order(&self.repo, &plan, corrected)?;
        self.start()?;
        let new = format!("{}, node {}", self.name, self.own_node()?);
        assert_ne!(old, new);
        self.up(true)?;
        let cluster = records::utc()?;
        let mut finished = vec![Some(cluster)];
        if let Some((archive, modes)) = keys {
            let root = ["stat", "-c", "%u:%g:%a", "/keys"];
            let before = run(&mut self.custody(&root))?;
            self.load("/keys", &archive)?;
            assert_eq!(
                run(&mut self.custody(&root))?,
                before,
                "key volume ownership or permissions changed"
            );
            assert_eq!(self.key_modes()?, modes, "key file permissions changed");
            eprintln!(
                "Restored signing files with their original modes under the unchanged PVC root"
            );
            finished.push(Some(records::utc()?));
        } else {
            // A corrupt key can give the same diagnostic as an absent one.
            let entries = run(&mut self.custody(&["ls", "-A", "/keys"]))?;
            if !entries.is_empty() {
                return Err("the fresh key volume contains data".into());
            }
            finished.push(None);
        }
        self.restore_package(&package)?;
        let checked = self.check("/keys")?;

        if corrected {
            assert!(
                checked.status.success(),
                "protected package verification: {}",
                checked.status
            );
            run(&mut self.custody(&["wind-lab", "custody", "restore", "--from", "/tmp/package"]))?;
            assert_eq!(
                run(&mut self.custody(&["wind-lab", "custody", "report"]))?,
                report
            );
            finished.push(Some(records::utc()?));
            eprintln!("Restored custody report is byte-identical to the saved report");
            self.up(false)?;
            finished.push(Some(records::utc()?));
            self.turbines()?;
            finished.push(Some(records::utc()?));
        } else {
            require_missing_key(&checked)?;
            eprintln!("Unprotected plan refused: missing public key on the new node");
            finished.extend([Some(records::utc()?), None, None]);
        }
        let elapsed = outage.elapsed();
        let result = records::Measurement {
            started,
            ended: records::utc()?,
            old,
            new,
            loss,
            elapsed,
            finished,
        };
        self.down()?;
        self.sign(&folder, &steps, &result, earlier)
    }
}

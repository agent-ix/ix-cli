// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise deployment previews and Helm supervision with synthetic local providers.

#![cfg(unix)]
#![forbid(unsafe_code)]

#[path = "support/approval.rs"]
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "the terminal driver stops the test on a broken terminal"
)]
mod approval;
#[path = "support/package.rs"]
mod package;
#[path = "deployment/profiles.rs"]
mod profiles;
#[path = "support/stack.rs"]
mod stack;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::{
    Cancellation, Cluster, CommandRequest, Environment, ErrorCode, Executor as _, Program,
    SystemExecutor, Target,
};
use ix_discovery::{
    Chart, ChartArtifact, ChartCache, ChartPackages, ChartPin, ChartRepository, ChartSource,
    ChartTag, DeployableRole, DeploymentMetadata, DiscoveryError, DiscoveryMode, GhcrOrganization,
    Namespace, PublicChartSource,
};
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

type Test = Result<(), Box<dyn std::error::Error>>;

const SENTINEL: &str = "sensitive-sentinel";
/// Host exit status for rejected input.
const INVALID: i32 = 3;
const RENDER: &str = "---\n# Source: demo/templates/object.yaml\napiVersion: v1\nkind: Secret\nmetadata:\n  name: demo\nstringData:\n  password: sensitive-sentinel\n";

/// Temporary host state and provider programs that only replay recorded replies.
struct Host {
    root: TempDir,
}

impl Host {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let host = Self {
            root: TempDir::new()?,
        };
        let config = json!({
            "apiVersion": "v1", "kind": "Config", "current-context": "kind-example",
            "clusters": [{"name": "example", "cluster": {
                "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
            }}],
            "contexts": [{"name": "kind-example", "context": {"cluster": "example", "user": "admin"}}],
            "users": [{"name": "admin", "user": {"token": SENTINEL}}],
        })
        .to_string();
        let members = json!([{
            "Id": "a".repeat(64), "Name": "/example-control-plane",
            "Config": {"Labels": {"io.x-k8s.kind.cluster": "example"}},
            "State": {"Running": true}, "Mounts": [],
        }])
        .to_string();
        for (reply, text) in [
            ("docker-info---format", "fixture-daemon"),
            ("docker-inspect---type=container", &members),
            ("kind-get-clusters", "example\n"),
            ("kind-get-nodes", "example-control-plane\n"),
            ("kind-get-kubeconfig", &config),
            ("kubectl-config-view", &config),
            ("helm-list---max", "[]"),
            ("helm-template-demo", RENDER),
        ] {
            host.reply(reply, text)?;
        }
        for program in ["docker", "kind", "kubectl", "helm"] {
            let replies = host.path("replies");
            host.program(
                program,
                &format!(
                    "echo \"{program} $*\" >> '{log}'\necho {SENTINEL} >&2\nexec cat '{replies}'/{program}-$1-$2\n",
                    log = host.path("calls").display(),
                    replies = replies.display(),
                ),
            )?;
        }
        host.write(
            "dev/demo/helm/Chart.yaml",
            "name: demo\nannotations:\n  org.agent-ix.namespace: apps\n",
        )?;
        host.write("dev/demo/helm/values.yaml", "value: default\n")?;
        Ok(host)
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) -> io::Result<()> {
        let path = self.path(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)
    }

    fn reply(&self, name: &str, text: &str) -> io::Result<()> {
        self.write(&format!("replies/{name}"), text)
    }

    fn program(&self, name: &str, body: &str) -> io::Result<()> {
        let file = format!("bin/{name}");
        self.write(&file, format!("#!/bin/sh\n{body}"))?;
        fs::set_permissions(self.path(&file), fs::Permissions::from_mode(0o700))
    }

    /// A Helm that records its process and then never finishes.
    fn stalled_helm(&self) -> io::Result<()> {
        self.program(
            "helm",
            &format!(
                "echo $$ > '{}'\nexec sleep 60\n",
                self.path("pid").display()
            ),
        )
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .current_dir(self.root.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("IX_CONFIG_ROOT", self.path("config"))
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("IX_DEV_DIR", self.path("dev"))
            .env("IX_KIND_CLUSTER_NAME", "example")
            .env("DOCKER_HOST", "unix:///synthetic/docker.sock");
        command
    }

    fn up(&self, args: &[&str]) -> io::Result<Output> {
        self.command(env!("CARGO_BIN_EXE_ix"))
            .args(["local", "up", "--diagnostics-format=json"])
            .args(args)
            .output()
    }

    fn calls(&self) -> io::Result<String> {
        match fs::read_to_string(self.path("calls")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            result => result,
        }
    }

    fn stalled_process(&self) -> Result<String, io::Error> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(pid) = fs::read_to_string(self.path("pid"))
                && pid.ends_with('\n')
            {
                return Ok(pid.trim().to_owned());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other("the synthetic Helm did not start"))
    }
}

fn is_running(pid: &str) -> io::Result<bool> {
    let probe = Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()?;
    Ok(probe.success())
}

fn succeeded(output: &Output) -> Result<String, Box<dyn std::error::Error>> {
    let text = String::from_utf8(output.stdout.clone())?;
    let errors = String::from_utf8(output.stderr.clone())?;
    assert!(output.status.success(), "{errors}");
    assert!(!text.contains(SENTINEL) && !errors.contains(SENTINEL));
    Ok(text)
}

fn refused(output: &Output, code: i32) -> Result<String, Box<dyn std::error::Error>> {
    let errors = String::from_utf8(output.stderr.clone())?;
    assert_eq!(output.status.code(), Some(code), "{errors}");
    assert!(output.stdout.is_empty() && !errors.contains(SENTINEL));
    let diagnostic: Value = serde_json::from_str(&errors)?;
    Ok(diagnostic
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

fn sha256(bytes: &[u8]) -> Result<ArtifactDigest, Box<dyn std::error::Error>> {
    let mut value = "sha256:".to_owned();
    for byte in aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref() {
        write!(value, "{byte:02x}")?;
    }
    Ok(ArtifactDigest::try_new(&value)?)
}

/// One published service chart, for seeding the host cache through its own store.
struct Published {
    chart: Chart,
    manifest: Vec<u8>,
    package: Vec<u8>,
}

impl Published {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let chart = b"name: demo\n";
        let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        let mut header = tar::Header::new_gnu();
        header.set_size(chart.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, "demo/Chart.yaml", &chart[..])?;
        let package = archive.into_inner()?.finish()?;
        let manifest = json!({
            "schemaVersion": 2,
            "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
            "layers": [{
                "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
                "digest": sha256(&package)?.as_str(),
                "size": package.len(),
            }],
            "annotations": {
                "org.agent-ix.deployable": "service",
                "org.agent-ix.namespace": "apps",
            },
        })
        .to_string()
        .into_bytes();
        Ok(Self {
            chart: Chart {
                pin: ChartPin {
                    organization: GhcrOrganization::try_new("agent-ix")?,
                    repository: ChartRepository::try_new("charts/demo")?,
                    version: ChartTag::try_new("1.0.0")?,
                    digest: sha256(&manifest)?,
                },
                metadata: DeploymentMetadata {
                    role: DeployableRole::Service,
                    namespace: Namespace::try_new("apps")?,
                    title: None,
                    category: None,
                    tags: vec![],
                    source: None,
                    entry: None,
                },
            },
            manifest,
            package,
        })
    }
}

impl ChartSource for Published {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(vec![self.chart.clone()])
    }
}

impl PublicChartSource for Published {
    fn public_chart(
        &self,
        _: &GhcrOrganization,
        _: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        Ok(self.chart.clone())
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        ChartArtifact::verify(pin, self.manifest.clone(), self.package.clone())
    }
}

/// Flags in one recorded Helm call that a supported Helm major refuses.
fn refused_flags(call: &str) -> Vec<&str> {
    let command = call.strip_prefix("helm ").unwrap_or(call);
    let majors = include_str!("../../ix-deploy/src/tests/helm-flags.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.get(2..)?.split_once(": "))
        .filter(|(verb, _)| command.starts_with(verb))
        .map(|(_, flags)| {
            flags
                .split(' ')
                .map(|flag| flag.trim_end_matches('='))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(majors.len(), 2, "{call}");
    command
        .split(' ')
        .filter(|word| word.starts_with("--"))
        .filter(|word| !majors.iter().all(|flags| flags.contains(word)))
        .collect()
}

/// Computed string settings in one recorded Helm call.
fn settings(call: &str) -> BTreeMap<&str, &str> {
    call.split(" --set-string ")
        .skip(1)
        .filter_map(|setting| setting.split(' ').next()?.split_once('='))
        .collect()
}

#[test]
#[trace("FR-075-AC-6", "FR-108-AC-3")]
fn external_routing_follows_the_boolean_that_was_set() -> Test {
    let host = Host::new()?;
    let set = |key: &str, value: &str| {
        host.command(env!("CARGO_BIN_EXE_ix"))
            .args(["config", "set", "local", key, value])
            .output()
    };
    succeeded(&set("domain.external", "public.invalid")?)?;
    for (value, expected) in [("true", Some("true")), ("false", None)] {
        succeeded(&set("domain.enableExternal", value)?)?;
        host.write("calls", "")?;
        succeeded(&host.up(&["demo", "--from-source", "--offline", "--diff"])?)?;
        let calls = host.calls()?;
        let values = calls
            .lines()
            .find(|call| call.starts_with("helm template demo "))
            .map(settings)
            .ok_or("the chart was not rendered")?;
        assert_eq!(values.get("global.enableExternalHost").copied(), expected);
        assert_eq!(
            values.get("global.externalBaseDomain").copied(),
            expected.map(|_| "public.invalid")
        );
    }
    Ok(())
}

#[test]
#[trace("FR-108-AC-3")]
fn source_settings_hold_only_the_ingress_mount_tag_and_audience_keys() -> Test {
    let host = Host::new()?;
    host.write(
        "dev/auth-service/helm/Chart.yaml",
        "name: auth-service\nannotations:\n  org.agent-ix.namespace: auth\n",
    )?;
    host.write("dev/auth-service/helm/values.yaml", "value: default\n")?;
    host.reply(
        "helm-template-auth-service",
        &RENDER.replace("demo", "auth-service"),
    )?;
    let output = host
        .command(env!("CARGO_BIN_EXE_ix"))
        .env("IX_IMAGE_REGISTRY", "registry.invalid/images")
        .env("IX_INTERNAL_BASE_DOMAINS", "one.invalid, two.invalid")
        .env("IX_ENABLE_EXTERNAL_HOST", "true")
        .env("IX_EXTERNAL_BASE_DOMAIN", "public.invalid")
        .env("IX_PUBLIC_BASE_URL", "https://public.invalid")
        .env("IX_WORKSPACE_ROOT", "/srv/workspace")
        .args(["local", "up", "demo", "auth-service"])
        .args(["--from-source", "--offline", "--diff", "--tag", "v2"])
        .output()?;
    succeeded(&output)?;
    let home = |path: &str| host.path("home").join(path).display().to_string();
    let mounts = [
        ("workspace", "/srv/workspace".to_owned(), "/srv/workspace"),
        ("gcpCreds", home(".gcp"), "/var/ix/gcp"),
        (
            "dockerSock",
            "/var/run/docker.sock".to_owned(),
            "/var/run/docker-host/docker.sock",
        ),
        ("vaultKeys", home(".ix/vault-keys"), "/var/ix/vault-keys"),
        ("paperclipData", home(".ix/paperclip/data"), "/paperclip"),
        (
            "paperclipDb",
            home(".ix/paperclip/db"),
            "/var/lib/postgresql/data",
        ),
        ("ageVault", home(".ix/age-vault/data"), "/vault"),
    ];
    let mut expected = BTreeMap::from(
        [
            ("global.imageRegistry", "registry.invalid/images"),
            ("global.imageTag", "v2"),
            ("global.internalBaseDomain", "one.invalid"),
            ("global.extraBaseDomains[0]", "two.invalid"),
            ("global.enableExternalHost", "true"),
            ("global.externalBaseDomain", "public.invalid"),
            ("global.publicBaseUrl", "https://public.invalid"),
            ("global.hostMounts.workspace.envVar", "WORKSPACE_ROOT"),
            ("global.hostMounts.gcpCreds.readOnly", "true"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned())),
    );
    for (name, path, container) in mounts {
        let prefix = format!("global.hostMounts.{name}");
        expected.insert(format!("{prefix}.type"), "hostPath".to_owned());
        expected.insert(format!("{prefix}.hostPath"), path);
        expected.insert(format!("{prefix}.containerPath"), container.to_owned());
        if !matches!(name, "workspace" | "gcpCreds" | "dockerSock") {
            expected.insert(
                format!("{prefix}.hostPathType"),
                "DirectoryOrCreate".to_owned(),
            );
        }
    }
    let calls = host.calls()?;
    let sent = |name: &str| {
        let verb = format!("helm template {name} ");
        calls
            .lines()
            .find(|call| call.starts_with(&verb))
            .map(settings)
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(sent("demo"), expected);
    // Only auth-service receives the client audience allowlist.
    expected.insert("ix-service.config.enabled".to_owned(), "true".to_owned());
    expected.insert(
        "ix-service.config.data.AUTH_CLIENT_AUDIENCE_ALLOWLIST".to_owned(),
        r#"\{"filament-ui":["filament"]\,"ix-cli":["filament"]\}"#.to_owned(),
    );
    assert_eq!(sent("auth-service"), expected);
    Ok(())
}

#[test]
#[trace(
    "FR-105-AC-3",
    "FR-114-AC-1",
    "FR-114-AC-2",
    "FR-114-AC-3",
    "FR-114-AC-4",
    "FR-054-AC-2"
)]
fn source_previews_compare_the_live_release_and_never_write() -> Test {
    let host = Host::new()?;
    let changed = |options: &[&str]| -> Result<_, Box<dyn std::error::Error>> {
        let args = [&["demo", "--from-source", "--offline", "--json"], options].concat();
        let text = succeeded(&host.up(&args)?)?;
        let report: Value = serde_json::from_str(&text)?;
        Ok((
            report
                .pointer("/0/change")
                .and_then(Value::as_str)
                .map(str::to_owned),
            text,
        ))
    };
    assert_eq!(changed(&["--plan"])?.0, None);
    assert!(!host.calls()?.contains("helm "));
    assert_eq!(changed(&["--diff"])?.0.as_deref(), Some("install"));

    let row = json!([{
        "name": "demo", "namespace": "apps", "revision": "3",
        "status": "deployed", "chart": SENTINEL,
    }]);
    host.reply("helm-list---max", &row.to_string())?;
    host.reply("helm-get-manifest", RENDER)?;
    host.reply("helm-get-hooks", "")?;
    assert_eq!(changed(&["--diff"])?.0.as_deref(), Some("unchanged"));
    host.reply(
        "helm-get-manifest",
        &RENDER.replace(SENTINEL, "former-value"),
    )?;
    assert_eq!(changed(&["--diff"])?.0.as_deref(), Some("upgrade"));
    let (dry_run, report) = changed(&["--dry-run"])?;
    assert_eq!(dry_run.as_deref(), Some("upgrade"));
    let terminal = succeeded(&host.up(&["demo", "--from-source", "--offline", "--diff"])?)?;
    assert!(terminal.contains("upgrade apps/demo"));
    fs::remove_file(host.path("replies/helm-get-manifest"))?;
    assert_eq!(changed(&["--diff"])?.0.as_deref(), Some("indeterminate"));

    // A report is evidence for a reader and is never accepted as a selection.
    let replayed = host.up(&["--from-source", "--offline", "--plan", report.trim()])?;
    assert_eq!(refused(&replayed, INVALID)?, "deploy_invalid");
    let live = host.up(&["demo", "--from-source", "--offline"])?;
    assert_ne!(live.status.code(), Some(0));

    let calls = host.calls()?;
    let helm = calls.lines().filter(|call| call.starts_with("helm "));
    for call in helm {
        assert!(
            [
                "helm list --max",
                "helm get manifest",
                "helm get hooks",
                "helm template demo"
            ]
            .iter()
            .any(|read| call.starts_with(read)),
            "{call}"
        );
        assert!(refused_flags(call).is_empty(), "{call}");
    }
    Ok(())
}

#[test]
#[trace("FR-107-AC-2", "FR-114-AC-1", "FR-114-AC-2", "FR-054-AC-2")]
fn offline_image_previews_use_only_verified_stored_packages() -> Test {
    let host = Host::new()?;
    let explicit = "oci://ghcr.io/agent-ix/charts/demo";
    let miss = |selection: &str| -> Result<_, Box<dyn std::error::Error>> {
        refused(&host.up(&[selection, "--offline", "--plan"])?, 1)
    };
    assert_eq!(miss(explicit)?, "discovery_offline_cache_miss");
    assert_eq!(miss("demo")?, "discovery_offline_cache_miss");
    for malformed in [
        "oci://ghcr.io/agent-ix",
        "oci://registry.invalid/agent-ix/demo",
    ] {
        let output = host.up(&[malformed, "--offline", "--plan"])?;
        assert_eq!(refused(&output, INVALID)?, "deploy_invalid");
    }
    assert!(!host.calls()?.contains("helm "));

    let published = Published::new()?;
    let pin = &published.chart.pin;
    let cache = host.path("config/cache/deployments");
    let store = ChartPackages::new(cache.join("charts"));
    let stored = store.select(Some(&published), &pin.organization, &pin.repository)?;
    ChartCache::new(cache.join("metadata")).load(
        &published,
        &pin.organization,
        DiscoveryMode::Refresh,
        1,
    )?;
    for selection in [explicit, "demo"] {
        let text = succeeded(&host.up(&[selection, "--offline", "--diff", "--json"])?)?;
        let report: Value = serde_json::from_str(&text)?;
        let value = |pointer| report.pointer(pointer).and_then(Value::as_str);
        assert_eq!(value("/0/change"), Some("install"));
        assert_eq!(value("/0/key/namespace"), Some("apps"));
        assert!(value("/0/provenance").is_some_and(|text| text.ends_with(pin.digest.as_str())));
    }
    fs::write(&stored.package, "altered")?;
    assert_eq!(miss(explicit)?, "discovery_cache_invalid");
    Ok(())
}

#[test]
#[trace("FR-109-AC-3", "FR-114-AC-1")]
fn an_interrupted_preview_stops_helm_and_reports_the_interruption() -> Test {
    let host = Host::new()?;
    host.stalled_helm()?;
    let child = host
        .command(env!("CARGO_BIN_EXE_ix"))
        .args([
            "local",
            "up",
            "demo",
            "--from-source",
            "--offline",
            "--diff",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let helm = host.stalled_process()?;
    let signal = Command::new("/bin/kill")
        .args(["-INT", &child.id().to_string()])
        .status()?;
    assert!(signal.success());
    let output = child.wait_with_output()?;
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert!(!is_running(&helm)?);
    Ok(())
}

const CHILD: &str = "IX_FIXTURE_CANCELED_MUTATION";

/// Runs itself with the synthetic providers on `PATH`, because the native executor
/// resolves programs from its own environment.
#[test]
#[trace("FR-109-AC-3")]
fn a_canceled_helm_mutation_is_reaped_before_the_cluster_lock_is_released() -> Test {
    let Some(root) = std::env::var_os(CHILD) else {
        let host = Host::new()?;
        host.stalled_helm()?;
        let output = host
            .command(std::env::current_exe()?)
            .args([
                "--exact",
                "a_canceled_helm_mutation_is_reaped_before_the_cluster_lock_is_released",
            ])
            .env(CHILD, host.root.path())
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        return Ok(());
    };
    let root = PathBuf::from(root);
    let locks = root.join("locks");
    let cancellation = Cancellation::default();
    let executor = SystemExecutor::new(cancellation.clone());
    let observer = SystemExecutor::new(Cancellation::default());
    let connect = |executor| {
        Cluster::connect(
            executor,
            Target::try_new(Some("example".as_ref()))?,
            Environment {
                docker_context: None,
                docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
                kubeconfig: None,
                lock_root: &locks,
            },
        )
    };
    let cluster = connect(&executor)?;
    let bound = cluster.deployment_context()?;
    let waiting = connect(&observer)?;
    let competing = waiting.deployment_context()?;
    let busy = || {
        waiting
            .guard_deployment(&competing)
            .err()
            .map(|error| error.code())
    };

    let guard = cluster.guard_deployment(&bound)?;
    let pid_file = root.join("pid");
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !pid_file.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cancellation.cancel();
        });
        executor.execute(CommandRequest {
            program: Program::Helm,
            args: &["upgrade".into(), "demo".into()],
            input: &[],
            docker_host: None,
            kubeconfig: Some(guard.context().kubeconfig().as_os_str()),
            timeout: Duration::from_secs(30),
        })
    });
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert!(!is_running(fs::read_to_string(&pid_file)?.trim())?);
    assert_eq!(busy(), Some(ErrorCode::Busy));
    drop(guard);
    assert_eq!(busy(), None);
    Ok(())
}

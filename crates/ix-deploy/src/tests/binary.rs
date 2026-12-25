// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Evidence from a real Helm binary and a loopback registry.
//!
//! Set `IX_TEST_HELM` to the absolute path of a Helm 3 or Helm 4 binary and run the
//! ignored tests of this module.

#![cfg(unix)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use ix_cluster::{Cancellation, Cluster, Environment, SystemExecutor, Target};
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::images::{packaged, sha256};
use super::*;

const HELM: &str = "IX_TEST_HELM";
const FIXTURE: &str = "IX_FIXTURE_REAL_HELM";
const PLANTED: &str = "planted-user";
const LAYER: &str = "application/vnd.cncf.helm.chart.content.v1.tar+gzip";

fn helm_binary() -> Result<PathBuf, io::Error> {
    std::env::var_os(HELM)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("set IX_TEST_HELM to a Helm binary"))
}

type Replies = HashMap<String, (&'static str, Vec<u8>)>;

/// Plain loopback registry that challenges every path it does not serve.
struct Registry {
    address: String,
    requests: Arc<Mutex<Vec<String>>>,
    stopped: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl Registry {
    fn serve(replies: Replies) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = format!("localhost:{}", listener.local_addr()?.port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let (log, stop) = (requests.clone(), stopped.clone());
        let server = thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = answer(stream, &replies, &log);
            }
        });
        Ok(Self {
            address,
            requests,
            stopped,
            server: Some(server),
        })
    }

    /// Request heads received so far.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(&self.address);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

fn answer(mut stream: TcpStream, replies: &Replies, log: &Mutex<Vec<String>>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut head = String::new();
    let mut reader = BufReader::new(stream.try_clone()?);
    while reader.read_line(&mut head)? > 2 {}
    let mut words = head.split_whitespace();
    let (method, path) = (words.next(), words.next().unwrap_or_default().to_owned());
    let body_wanted = method != Some("HEAD");
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(head.clone());
    let path = path.split('?').next().unwrap_or_default();
    if let Some((kind, body)) = replies.get(path) {
        let digest = sha256(body).map_err(io::Error::other)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nDocker-Content-Digest: {}\r\nConnection: close\r\n\r\n",
            body.len(),
            digest.as_str()
        )?;
        if body_wanted {
            stream.write_all(body)?;
        }
    } else {
        write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"fixture\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )?;
    }
    stream.flush()
}

/// Public repository `charts/base` with one package.
fn published(version: &str) -> Result<Replies, Box<dyn std::error::Error>> {
    const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
    let package = packaged("base", version)?;
    let config = format!(r#"{{"name":"base","version":"{version}","apiVersion":"v2"}}"#);
    let (layer, settings) = (sha256(&package)?, sha256(config.as_bytes())?);
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": {
            "mediaType": "application/vnd.cncf.helm.config.v1+json",
            "digest": settings.as_str(), "size": config.len(),
        },
        "layers": [{"mediaType": LAYER, "digest": layer.as_str(), "size": package.len()}],
    })
    .to_string()
    .into_bytes();
    let selected = sha256(&manifest)?;
    let path = |rest: &str| format!("/v2/charts/base/{rest}");
    Ok(HashMap::from([
        ("/v2/".to_owned(), ("application/json", b"{}".to_vec())),
        (
            path("tags/list"),
            (
                "application/json",
                json!({"name": "charts/base", "tags": [version]})
                    .to_string()
                    .into_bytes(),
            ),
        ),
        (
            path(&format!("manifests/{version}")),
            (MANIFEST, manifest.clone()),
        ),
        (
            path(&format!("manifests/{}", selected.as_str())),
            (MANIFEST, manifest),
        ),
        (
            path(&format!("blobs/{}", settings.as_str())),
            ("application/octet-stream", config.into_bytes()),
        ),
        (
            path(&format!("blobs/{}", layer.as_str())),
            ("application/octet-stream", package),
        ),
    ]))
}

/// The native executor, with plain HTTP allowed for the loopback registry only.
struct Loopback(SystemExecutor);

impl Executor for Loopback {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, ix_cluster::Error> {
        let mut args = request.args.to_vec();
        if args.first().is_some_and(|verb| verb == "dependency") {
            args.push(OsString::from("--plain-http"));
        }
        self.0.execute(CommandRequest {
            args: &args,
            ..request
        })
    }

    fn connect_api(
        &self,
        address: SocketAddr,
        timeout: Duration,
    ) -> Result<ApiConnection, ix_cluster::Error> {
        self.0.connect_api(address, timeout)
    }

    fn api_readiness(
        &self,
        context: &Context,
        timeout: Duration,
    ) -> Result<ApiReadiness, ix_cluster::Error> {
        self.0.api_readiness(context, timeout)
    }

    fn check_cancelled(&self) -> Result<(), ix_cluster::Error> {
        self.0.check_cancelled()
    }
}

/// Resolve `demo` with one ranged dependency from `registry` through the real Helm.
fn resolve(root: &Path, registry: &Registry, repository: &str) -> Result<Plan, DeployError> {
    write(
        &root.join("dev/demo/helm/Chart.yaml"),
        format!(
            "apiVersion: v2\nname: demo\nversion: 1.0.0\ndependencies:\n  - name: base\n    version: ~2.0.0\n    repository: oci://{}/{repository}\n",
            registry.address
        ),
    )
    .map_err(|_| DeployError::new(DeployErrorCode::Invalid, "cannot write the fixture chart"))?;
    let plan = planned(root, &["demo"], |options| options.offline = false)?;
    let executor = Loopback(SystemExecutor::new(Cancellation::default()));
    Helm::new(&executor).resolve_dependencies(plan)
}

/// Run this test again with only a planted helper and the selected Helm on `PATH`.
fn isolated(name: &str) -> Result<Option<TempDir>, Box<dyn std::error::Error>> {
    if std::env::var_os(FIXTURE).is_some() {
        return Ok(None);
    }
    let root = TempDir::new()?;
    let bin = root.path().join("bin");
    fs::create_dir(&bin)?;
    symlink(helm_binary()?, bin.join("helm"))?;
    // Helm selects one of these by platform. `pass` itself must exist for the last one.
    for helper in [
        "docker-credential-osxkeychain",
        "docker-credential-secretservice",
        "docker-credential-pass",
        "pass",
    ] {
        let path = bin.join(helper);
        write(
            &path,
            format!(
                "#!/bin/sh\necho {helper} >> '{}'\nprintf '{{\"ServerURL\":\"x\",\"Username\":\"{PLANTED}\",\"Secret\":\"x\"}}'\n",
                root.path().join("helpers").display()
            ),
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", &format!("tests::binary::{name}"), "--ignored"])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env(FIXTURE, root.path())
        .env(HELM, helm_binary()?)
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
    Ok(Some(root))
}

#[test]
#[ignore = "needs a Helm binary in IX_TEST_HELM"]
#[trace("FR-106-AC-2", "FR-106-AC-5")]
fn real_helm_resolves_ranges_without_a_host_credential() -> Test {
    if isolated("real_helm_resolves_ranges_without_a_host_credential")?.is_some() {
        return Ok(());
    }
    let root = PathBuf::from(std::env::var_os(FIXTURE).unwrap_or_default());
    let helpers = root.join("helpers");
    project(&root, "demo")?;
    let registry = Registry::serve(published("2.0.3")?)?;
    let mut intents = Vec::new();
    for _ in 0..2 {
        let plan = resolve(&root, &registry, "charts")?;
        let release = first(&plan)?;
        assert!(release.chart().join("charts/base-2.0.3.tgz").is_file());
        assert!(release.chart().join("Chart.lock").is_file());
        intents.push(release.intent()?);
    }
    assert!(matches!(intents.as_slice(), [one, two] if one == two));

    // A challenge is where Helm would ask a host helper for the registry credential.
    registry.take();
    assert_eq!(
        code(resolve(&root, &registry, "private")),
        Some(DeployErrorCode::Provider)
    );
    let requests = registry.take();
    assert_ne!(requests, [] as [String; 0]);
    assert!(
        requests
            .iter()
            .all(|head| !head.to_ascii_lowercase().contains("authorization:")),
        "{requests:?}"
    );
    assert!(!helpers.exists(), "Helm started a credential helper");

    // The same request with a login store that has no entry does start the helper.
    let store = root.join("empty.json");
    write(&store, "{}")?;
    let status = Command::new(helm_binary()?)
        .args(["dependency", "update"])
        .arg(root.join("dev/demo/helm"))
        .arg("--plain-http")
        .arg("--registry-config")
        .arg(&store)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    assert!(!status.success());
    assert!(helpers.exists(), "the planted helper is reachable");
    assert!(
        registry
            .take()
            .iter()
            .any(|head| head.to_ascii_lowercase().contains("authorization:"))
    );
    Ok(())
}

/// Ask the real Helm to parse one command line without running the command.
fn parsed(args: &[String]) -> io::Result<Output> {
    Command::new(helm_binary()?)
        .args(args)
        .arg("--help")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
}

#[test]
#[ignore = "needs a Helm binary in IX_TEST_HELM"]
#[trace("FR-114-AC-4")]
fn real_helm_accepts_every_command_that_ix_builds() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let text = deployment("demo", "demo");
    let mut provider = Provider::rendering(&*text).deployed("apps", &*text);
    provider.supplies = vec![("base", "2.0.3")];
    let locks = root.path().join("locks");
    let cluster = Cluster::connect(
        &provider,
        Target::try_new(Some("example".as_ref()))?,
        Environment {
            docker_context: None,
            docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
            kubeconfig: None,
            lock_root: &locks,
        },
    )?;
    let bound = cluster.deployment_context()?;
    let helm = Helm::new(&provider);
    let plan = source(root.path(), &["demo"], None)?;
    helm.preview(bound.context(), plan, PreviewMode::Diff)?;
    let plan = planned(root.path(), &["demo"], |options| {
        options.offline = false;
        options.refresh = true;
    })?;
    let plan = helm.resolve_dependencies(plan)?;
    let upgrade = crate::helm::upgrade(first(&plan)?, "guarded-context")?;
    let mut commands = provider
        .calls
        .borrow()
        .iter()
        .map(|call| call.args.clone())
        .collect::<Vec<_>>();
    commands.push(
        upgrade
            .args()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
    );
    let verbs = [
        "list",
        "get manifest",
        "get hooks",
        "template",
        "dependency update",
        "upgrade",
    ];
    for verb in verbs {
        assert!(
            commands.iter().any(|args| args.join(" ").starts_with(verb)),
            "{verb}"
        );
    }
    for args in &commands {
        let output = parsed(args)?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let unknown = ["list", "--not-a-helm-flag"].map(str::to_owned);
    assert!(!parsed(&unknown)?.status.success());
    Ok(())
}

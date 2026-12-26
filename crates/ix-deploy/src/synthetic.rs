// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic cluster, Helm client and providers for the tests of this workspace.

#![allow(
    clippy::must_use_candidate,
    clippy::new_without_default,
    reason = "tests drive these doubles for their effects"
)]

mod helm;
mod kube;

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiConnection, ApiReadiness, CommandRequest, CommandResult, Context, Executor, Program,
};
use serde_json::json;

pub use helm::{Client, with_state};
pub use kube::Api;

/// Image identities that the synthetic Docker daemon and kind nodes report.
#[derive(Default)]
pub struct Images {
    /// Configuration digest of the last build.
    pub built: Option<char>,
    /// The daemon names images by another digest than the node runtime.
    pub manifest_store: bool,
    pub loaded: Option<char>,
}

fn digest(fill: char) -> String {
    format!("sha256:{}", fill.to_string().repeat(64))
}

/// Provider programs of one operator host.
pub struct Host {
    /// Real Helm binary, or the synthetic client.
    helm: Option<PathBuf>,
    pub images: Mutex<Images>,
    /// Digest that the next `make build` produces.
    pub build: Mutex<char>,
    pub calls: Mutex<Vec<String>>,
    /// Replies that replace those of `cluster_reply`, by the last program arguments.
    pub replies: Mutex<Vec<(&'static str, String)>>,
    start: Instant,
    elapsed: AtomicU64,
    pub cancelled: AtomicBool,
}

impl Host {
    /// Start without images, with the synthetic Helm client unless a binary is given.
    #[must_use]
    pub fn new(helm: Option<&Path>) -> Self {
        Self {
            helm: helm.map(Path::to_owned),
            images: Mutex::default(),
            build: Mutex::new('1'),
            calls: Mutex::default(),
            replies: Mutex::default(),
            start: Instant::now(),
            elapsed: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        }
    }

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
            ["template", _, chart, ..] => helm::template(Path::new(chart)),
            ["upgrade", ..] => helm::upgrade(args, config).map(|()| String::new()),
            ["uninstall", ..] => helm::uninstall(args, config).map(|()| String::new()),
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
            (Program::Make, ["-C", _, "-f", "Makefile", "build", ..]) => {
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
            _ => {
                let replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
                let line = args.join(" ");
                replies
                    .iter()
                    .find(|(call, _)| line.ends_with(call))
                    .map(|(_, reply)| reply.clone())
                    .or_else(|| cluster_reply(program, args))
            }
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

#[must_use]
pub fn kubeconfig() -> serde_json::Value {
    json!({
        "apiVersion": "v1", "kind": "Config", "current-context": "kind-example",
        "clusters": [{"name": "example", "cluster": {
            "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
        }}],
        "contexts": [{"name": "kind-example", "context": {"cluster": "example", "user": "admin"}}],
        "users": [{"name": "admin", "user": {"token": "sensitive-sentinel"}}],
    })
}

/// What Docker, kind and kubectl report about one synthetic cluster.
#[must_use]
pub fn cluster_reply(program: Program, args: &[&str]) -> Option<String> {
    match (program, args) {
        (Program::Docker, ["info", ..]) => Some("fixture-daemon".to_owned()),
        (Program::Docker, ["inspect", ..]) => Some(
            json!([{
                "Id": "a".repeat(64), "Name": "/example-control-plane",
                "Config": {"Labels": {"io.x-k8s.kind.cluster": "example"}},
                "State": {"Running": true}, "Mounts": [],
            }])
            .to_string(),
        ),
        (Program::Kind, ["get", "clusters"]) => Some("example".to_owned()),
        (Program::Kind, ["get", "nodes", ..]) => Some("example-control-plane".to_owned()),
        (Program::Kind, ["get", "kubeconfig", ..]) | (Program::Kubectl, ["config", ..]) => {
            Some(kubeconfig().to_string())
        }
        (Program::Kubectl, [.., "get", "nodes", "-o", "json"]) => Some(
            json!({"items": [{
                "metadata": {
                    "name": "example-control-plane", "creationTimestamp": "2026-01-01T00:00:00Z",
                },
                "spec": {"taints": [{"effect": "NoSchedule"}]},
                "status": {"conditions": [{"type": "Ready", "status": "True"}]},
            }]})
            .to_string(),
        ),
        (Program::Kubectl, [.., "get", "pods", "-A", "-o", "json"]) => Some(
            json!({"items": [{
                "metadata": {"namespace": "apps", "name": "stuck"},
                "status": {"phase": "Pending", "containerStatuses": [{"restartCount": 2}]},
            }]})
            .to_string(),
        ),
        _ => None,
    }
}

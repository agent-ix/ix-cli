// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic planning, render, admission and interrupted apply evidence.

mod apply;
mod images;
mod preview;
mod source;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use ix_cluster::{
    ApiConnection, ApiReadiness, CommandRequest, CommandResult, Context, Executor, Program,
};
use ix_discovery::Namespace;
use serde_json::json;

use crate::*;

type Test = Result<(), Box<dyn std::error::Error>>;

const CHART: &str =
    "apiVersion: v2\nname: demo\nversion: 1.0.0\nannotations:\n  org.agent-ix.namespace: apps\n";
/// A value every synthetic provider puts in its payloads and no report may contain.
const SENTINEL: &str = "sensitive-sentinel";

fn write(path: &Path, text: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn names(items: &[&str]) -> Result<Vec<ReleaseName>, DeployError> {
    items
        .iter()
        .map(|name| ReleaseName::try_new(name))
        .collect()
}

/// Plan source checkouts under `root/dev` with site values under `root/config`.
fn planned(
    root: &Path,
    items: &[&str],
    change: impl FnOnce(&mut SourceOptions<'_>),
) -> Result<Plan, DeployError> {
    let settings = BTreeMap::new();
    let mut options = SourceOptions {
        namespace: None,
        include_tags: &[],
        exclude_tags: &[],
        profile: "demo",
        image_tag: "sample,v=evil",
        settings: &settings,
        auth_audience: None,
        refresh: false,
        offline: true,
    };
    change(&mut options);
    plan_source(SourceRequest {
        cluster: "fixture-instance".to_owned(),
        development_root: &root.join("dev"),
        config_root: &root.join("config"),
        names: &names(items)?,
        options,
    })
}

fn source(root: &Path, items: &[&str], namespace: Option<Namespace>) -> Result<Plan, DeployError> {
    planned(root, items, |options| options.namespace = namespace)
}

fn project(root: &Path, service: &str) -> io::Result<()> {
    write(&root.join(format!("dev/{service}/helm/Chart.yaml")), CHART)?;
    write(
        &root.join(format!("dev/{service}/helm/values.yaml")),
        "value: default\n",
    )
}

fn first(plan: &Plan) -> Result<&DesiredRelease, io::Error> {
    plan.releases()
        .first()
        .ok_or_else(|| io::Error::other("expected one release"))
}

fn code<T>(result: Result<T, DeployError>) -> Option<DeployErrorCode> {
    result.err().map(|error| error.code())
}

fn object(source: &str, api: &str, kind: &str, name: &str, body: &str) -> String {
    format!(
        "---\n# Source: {source}/templates/object.yaml\napiVersion: {api}\nkind: {kind}\nmetadata:\n  name: {name}\n{body}"
    )
}

fn deployment(source: &str, name: &str) -> String {
    object(source, "apps/v1", "Deployment", name, "")
}

/// Bind one deployment render to every release, in the given Helm mode.
fn rendered(plan: Plan, mode: RenderMode) -> Result<Plan, DeployError> {
    let mut scopes = BTreeMap::new();
    for release in plan.releases() {
        let name = release.key().name().as_str();
        let namespace = release.workload_namespace.clone();
        let fixture = Provider::rendering(object(
            name,
            "apps/v1",
            "Deployment",
            name,
            &format!("  namespace: {namespace}\n"),
        ));
        scopes.insert(
            release.key().clone(),
            Helm::new(&fixture).render(release, mode)?,
        );
    }
    plan.bind_renders(scopes)
}

struct Call {
    args: Vec<String>,
    values: Vec<String>,
}

/// Supervised provider fixture for one kind cluster and one Helm release history.
struct Provider {
    install: String,
    upgrade: String,
    list: Option<String>,
    manifest: Option<String>,
    hooks: String,
    refuse_render: bool,
    supplies: Vec<&'static str>,
    calls: RefCell<Vec<Call>>,
}

impl Provider {
    fn rendering(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            install: text.clone(),
            upgrade: text,
            list: Some("[]".to_owned()),
            manifest: None,
            hooks: String::new(),
            refuse_render: false,
            supplies: Vec::new(),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn deployed(mut self, namespace: &str, manifest: impl Into<String>) -> Self {
        self.list = Some(
            json!([{
                "name": "demo", "namespace": namespace, "revision": "3",
                "status": "deployed", "chart": SENTINEL,
            }])
            .to_string(),
        );
        self.manifest = Some(manifest.into());
        self
    }

    /// First two arguments of every Helm call, in order.
    fn verbs(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(|call| {
                call.args
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    fn helm(&self, request: &CommandRequest<'_>, args: &[&str]) -> Option<String> {
        assert!(request.kubeconfig.is_some());
        let values = args
            .windows(2)
            .filter_map(|pair| match pair {
                ["--values", path] => fs::read_to_string(path).ok(),
                _ => None,
            })
            .collect();
        self.calls.borrow_mut().push(Call {
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            values,
        });
        match args {
            ["template", ..] if self.refuse_render => None,
            ["template", ..] if args.contains(&"--is-upgrade") => Some(self.upgrade.clone()),
            ["template", ..] => Some(self.install.clone()),
            ["list", ..] => self.list.clone(),
            ["get", "manifest", "demo", "--revision", "3", ..] => self.manifest.clone(),
            ["get", "hooks", "demo", "--revision", "3", ..] => Some(self.hooks.clone()),
            ["dependency", "update", chart, ..] => {
                for package in &self.supplies {
                    write(&Path::new(chart).join("charts").join(package), "").ok()?;
                }
                Some(String::new())
            }
            _ => None,
        }
    }
}

fn kubeconfig() -> serde_json::Value {
    json!({
        "apiVersion": "v1", "kind": "Config", "current-context": "kind-example",
        "clusters": [{"name": "example", "cluster": {
            "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
        }}],
        "contexts": [{"name": "kind-example", "context": {"cluster": "example", "user": "admin"}}],
        "users": [{"name": "admin", "user": {"token": SENTINEL}}],
    })
}

impl Executor for Provider {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, ix_cluster::Error> {
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap_or_default())
            .collect::<Vec<_>>();
        let reply = match (request.program, args.as_slice()) {
            (Program::Helm, args) => self.helm(&request, args),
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
            _ => None,
        };
        // A refused provider call echoes its payload, as Helm does on a failed render.
        Ok(reply.map_or_else(
            || CommandResult {
                code: Some(1),
                stdout: SENTINEL.as_bytes().to_vec(),
            },
            |text| CommandResult {
                code: Some(0),
                stdout: text.into_bytes(),
            },
        ))
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, ix_cluster::Error> {
        Err(ix_cluster::Error::new(
            ix_cluster::ErrorCode::Failed,
            "unexpected API probe",
        ))
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, ix_cluster::Error> {
        Err(ix_cluster::Error::new(
            ix_cluster::ErrorCode::Failed,
            "unexpected readiness probe",
        ))
    }

    fn check_cancelled(&self) -> Result<(), ix_cluster::Error> {
        Ok(())
    }
}

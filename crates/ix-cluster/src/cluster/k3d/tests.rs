// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::time::Duration;

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::*;
use crate::{ApiConnection, ApiReadiness, CommandRequest, CommandResult, Environment, Target};

const TEST_CA: &[u8] = b"synthetic server CA";

fn id(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn container(name: &str, digit: char, role: &str, port: Option<u16>) -> Value {
    let ports = port.map(|port| {
        json!({
            "6443/tcp": [{"HostIp": "0.0.0.0", "HostPort": port.to_string()}]
        })
    });
    json!({
        "Id": id(digit),
        "Name": format!("/k3d-lab-{name}"),
        "Config": {"Labels": {"app":"k3d", "k3d.cluster":"lab", "k3d.role": role}},
        "State": {"Running":true},
        "NetworkSettings": {"Ports":ports},
    })
}

fn config(context: &str, address: &str, ca: &[u8]) -> Value {
    json!({
        "apiVersion":"v1",
        "kind":"Config",
        "clusters":[{"name":"k3d-lab", "cluster":{
            "server":address,
            "certificate-authority-data":STANDARD.encode(ca),
        }}],
        "contexts":[{"name":"k3d-lab", "context":{"cluster":"k3d-lab", "user":"operator"}}],
        "users":[{"name":"operator", "user":{"token":"synthetic"}}],
        "current-context":context,
    })
}

struct DockerFixture(RefCell<Vec<Value>>);

impl DockerFixture {
    fn running() -> Self {
        Self(RefCell::new(vec![
            container("server-0", 'a', "server", None),
            container("agent-0", 'b', "agent", None),
            container("serverlb", 'c', "loadbalancer", Some(41627)),
        ]))
    }

    fn selected<'a>(
        &'a self,
        directory: &'a Path,
        config: &'a Path,
    ) -> Result<Cluster<'a, Self>, Error> {
        Cluster::connect(
            self,
            Target::existing_k3d(OsStr::new("lab"))?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///synthetic-docker.sock")),
                kubeconfig: Some(config.as_os_str()),
                lock_root: directory,
            },
        )
    }
}

impl Executor for DockerFixture {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap_or_default())
            .collect::<Vec<_>>();
        let unexpected = || Error::new(ErrorCode::Provider, "unexpected fixture call");
        if request.program != Program::Docker
            || request.docker_host != Some("unix:///synthetic-docker.sock")
        {
            return Err(unexpected());
        }
        let members = self.0.borrow();
        let ids = members
            .iter()
            .map(|member| member["Id"].as_str().unwrap_or_default())
            .collect::<BTreeSet<_>>();
        let stdout = match args.as_slice() {
            ["info", "--format", "{{.ID}}"] => b"docker-lab\n".to_vec(),
            [
                "ps",
                "--all",
                "--no-trunc",
                "--filter",
                "label=k3d.cluster=lab",
                "--format",
                "{{.ID}}",
            ] => ids
                .iter()
                .copied()
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes(),
            ["inspect", "--type=container", "--", listed @ ..]
                if listed.iter().copied().eq(ids.iter().copied()) =>
            {
                serde_json::to_vec(&*members).map_err(|_| unexpected())?
            }
            ["exec", member, "/bin/cat", CA_PATH] if *member == id('a') => TEST_CA.to_vec(),
            _ => return Err(unexpected()),
        };
        Ok(CommandResult {
            code: Some(0),
            stdout,
            stderr: Vec::new(),
        })
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, Error> {
        Err(Error::new(ErrorCode::Provider, "unexpected API connection"))
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, Error> {
        Err(Error::new(ErrorCode::Provider, "unexpected API request"))
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        Ok(())
    }
}

#[test]
#[trace("FR-19490-AC-1", "FR-19490-AC-2")]
fn k3d_captures_the_exact_authority_and_refuses_replacement()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("kubeconfig");
    let original = config("k3d-lab", "https://0.0.0.0:41627", TEST_CA);
    fs::write(&path, serde_json::to_vec(&original)?)?;
    let docker = DockerFixture::running();
    let lab = docker.selected(directory.path(), &path)?;
    let bound = lab.deployment_context()?;
    assert_eq!(bound.context().server(), "https://127.0.0.1:41627");
    assert_eq!(bound.context().name(), "k3d-lab");
    assert_eq!(
        bound.identity().nodes,
        BTreeSet::from([id('a'), id('b'), id('c')])
    );
    {
        let guard = lab.guard_deployment(&bound)?;
        assert_eq!(guard.context().user, json!({"token":"synthetic"}));
    }
    fs::write(
        &path,
        serde_json::to_vec(&config("foreign", "https://0.0.0.0:41627", TEST_CA))?,
    )?;
    let snapshot: KubeConfig = serde_json::from_slice(&fs::read(bound.context().kubeconfig())?)?;
    assert_eq!(snapshot.current, "k3d-lab");
    assert_eq!(
        lab.guard_deployment(&bound).err().map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    fs::write(&path, serde_json::to_vec(&original)?)?;
    docker.0.replace(vec![
        container("server-0", 'a', "server", None),
        container("agent-0", 'd', "agent", None),
        container("serverlb", 'c', "loadbalancer", Some(41627)),
    ]);
    assert_eq!(
        lab.guard_deployment(&bound).err().map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    Ok(())
}

#[test]
#[trace("FR-19490-AC-2")]
fn k3d_refuses_absent_stopped_foreign_and_ambiguous_members()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("kubeconfig");
    let docker = DockerFixture::running();
    let lab = docker.selected(directory.path(), &path)?;
    let mut stopped = container("server-0", 'a', "server", Some(41627));
    *stopped
        .pointer_mut("/State/Running")
        .ok_or("missing fixture running state")? = json!(false);
    let mut foreign = container("server-0", 'a', "server", Some(41627));
    *foreign
        .pointer_mut("/Config/Labels/k3d.cluster")
        .ok_or("missing fixture cluster label")? = json!("other");
    let duplicate = vec![
        container("server-0", 'a', "server", Some(41627)),
        container("serverlb", 'c', "loadbalancer", Some(41628)),
    ];
    for (members, expected) in [
        (Vec::new(), ErrorCode::Absent),
        (vec![stopped], ErrorCode::Target),
        (vec![foreign], ErrorCode::Target),
        (duplicate, ErrorCode::Target),
    ] {
        docker.0.replace(members);
        // No kubeconfig is needed to expose any of these membership failures.
        assert_eq!(
            lab.k3d_instance().err().map(|error| error.code()),
            Some(expected)
        );
    }
    Ok(())
}

#[test]
#[trace("FR-19490-AC-2")]
fn k3d_refuses_an_unmatched_endpoint_ca_or_principal() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("kubeconfig");
    let docker = DockerFixture::running();
    let lab = docker.selected(directory.path(), &path)?;
    for configuration in [
        config("k3d-lab", "https://127.0.0.1:41628", TEST_CA),
        config("k3d-lab", "https://192.0.2.1:41627", TEST_CA),
        config("k3d-lab", "https://127.0.0.1:41627", b"foreign CA"),
    ] {
        fs::write(&path, serde_json::to_vec(&configuration)?)?;
        assert_eq!(
            lab.deployment_context().err().map(|error| error.code()),
            Some(ErrorCode::Target)
        );
    }
    let mut script = config("k3d-lab", "https://127.0.0.1:41627", TEST_CA);
    *script
        .pointer_mut("/users/0/user")
        .ok_or("missing fixture principal")? = json!({"exec":{"command":"candidate-plugin"}});
    fs::write(&path, serde_json::to_vec(&script)?)?;
    assert_eq!(
        lab.deployment_context().err().map(|error| error.code()),
        Some(ErrorCode::ApiAuthUnsupported)
    );
    Ok(())
}

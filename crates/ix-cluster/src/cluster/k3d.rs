// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Authority for release operations on a running local k3d cluster.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_trace_rs::implements;
use zeroize::Zeroizing;

use super::{
    Cluster, Container, Context, Error, ErrorCode, Executor, Instance, KubeConfig, Member,
    PROVIDER_LIMIT, Program, argv, changed, invalid_membership, output_text,
};

const CA_PATH: &str = "/var/lib/rancher/k3s/server/tls/server-ca.crt";
const CONFIG_LIMIT: u64 = 1024 * 1024;

/// Docker evidence binding a published endpoint to the server that supplies its trust anchor.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct PublishedApi {
    first_server: String,
    endpoints: BTreeSet<SocketAddr>,
}

impl<E: Executor> Cluster<'_, E> {
    #[implements("FR-19490-AC-1", "FR-19490-AC-2")]
    pub(super) fn k3d_instance(&self) -> Result<Instance, Error> {
        if self.daemon()? != self.daemon_id {
            return Err(changed());
        }
        let label = format!("label=k3d.cluster={}", self.target.name());
        let result = self.provider(
            Program::Docker,
            &argv([
                "ps",
                "--all",
                "--no-trunc",
                "--filter",
                &label,
                "--format",
                "{{.ID}}",
            ]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let output = output_text(result)?;
        let ids = member_ids(&output)?;
        if ids.is_empty() {
            return Err(Error::new(
                ErrorCode::Absent,
                format!(
                    "No k3d cluster '{}' on the bound Docker daemon.",
                    self.target.name()
                ),
            ));
        }
        let mut args = argv(["inspect", "--type=container", "--"]);
        args.extend(ids.iter().map(|id| OsStr::new(id).to_os_string()));
        let inspected = self.provider(Program::Docker, &args, &[], PROVIDER_LIMIT)?;
        let containers =
            serde_json::from_slice(&inspected.stdout).map_err(|_| invalid_membership())?;
        verified_instance(self.target.name(), ids, containers)
    }

    #[implements("FR-19490-AC-1", "FR-19490-AC-2")]
    pub(super) fn k3d_context(&self, api: &PublishedApi) -> Result<Context, Error> {
        let config = read_config(self.kubeconfig)?;
        let ca = self.provider(
            Program::Docker,
            &argv(["exec", &api.first_server, "/bin/cat", CA_PATH]),
            &[],
            PROVIDER_LIMIT,
        )?;
        bind(config, self.target.canonical_context(), api, &ca.stdout)
    }
}

fn member_ids(output: &str) -> Result<BTreeSet<&str>, Error> {
    let mut ids = BTreeSet::new();
    for id in output.lines() {
        if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) || !ids.insert(id) {
            return Err(invalid_membership());
        }
    }
    Ok(ids)
}

fn verified_instance(
    target: &str,
    mut ids: BTreeSet<&str>,
    containers: Vec<Container>,
) -> Result<Instance, Error> {
    let mut members = BTreeMap::new();
    let mut publisher = None;
    let prefix = format!("k3d-{target}-");
    let server_zero = format!("{prefix}server-0");
    for container in containers {
        let name = container
            .name
            .strip_prefix('/')
            .ok_or_else(invalid_membership)?;
        if !ids.remove(container.id.as_str())
            || !container.state.running
            || container.config.labels.get("app").map(String::as_str) != Some("k3d")
            || container
                .config
                .labels
                .get("k3d.cluster")
                .map(String::as_str)
                != Some(target)
        {
            return Err(invalid_membership());
        }
        let suffix = name.strip_prefix(&prefix).ok_or_else(invalid_membership)?;
        let role = container.config.labels.get("k3d.role").map(String::as_str);
        match role {
            Some("server") if node_slot(suffix, "server-") => {}
            Some("agent") if node_slot(suffix, "agent-") => {}
            Some("loadbalancer") if suffix == "serverlb" => {}
            _ => return Err(invalid_membership()),
        }
        if let Some(bindings) = container
            .network_settings
            .ports
            .as_ref()
            .and_then(|ports| ports.get("6443/tcp"))
            .and_then(Option::as_ref)
        {
            if role == Some("agent") || publisher.is_some() {
                return Err(invalid_membership());
            }
            let mut endpoints = BTreeSet::new();
            for binding in bindings {
                let ip = binding
                    .host_ip
                    .parse()
                    .ok()
                    .and_then(loopback)
                    .ok_or_else(invalid_membership)?;
                let port = binding
                    .host_port
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(invalid_membership)?;
                if !endpoints.insert(SocketAddr::new(ip, port)) {
                    return Err(invalid_membership());
                }
            }
            if endpoints.is_empty() {
                return Err(invalid_membership());
            }
            publisher = Some(endpoints);
        }
        if members
            .insert(name.to_owned(), Member::from(container))
            .is_some()
        {
            return Err(invalid_membership());
        }
    }
    if !ids.is_empty() {
        return Err(invalid_membership());
    }
    let first_server = members
        .get(&server_zero)
        .ok_or_else(invalid_membership)?
        .id
        .clone();
    let api = PublishedApi {
        first_server,
        endpoints: publisher.ok_or_else(invalid_membership)?,
    };
    Ok(Instance {
        members,
        k3d_api: Some(api),
    })
}

fn node_slot(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|slot| {
        slot.parse::<u32>()
            .is_ok_and(|number| number.to_string() == slot)
    })
}

fn loopback(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        ip if ip.is_loopback() => Some(ip),
        IpAddr::V4(ip) if ip.is_unspecified() => Some(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => Some(Ipv6Addr::LOCALHOST.into()),
        _ => None,
    }
}

fn read_config(selection: Option<&OsStr>) -> Result<KubeConfig, Error> {
    let selection = selection.ok_or_else(context_error)?;
    let mut paths = std::env::split_paths(selection);
    let path: PathBuf = paths
        .next()
        .filter(|path| path.is_absolute())
        .ok_or_else(context_error)?;
    if paths.next().is_some() {
        return Err(context_error());
    }
    #[cfg(unix)]
    let file = rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(File::from)
    .map_err(|_| context_error())?;
    #[cfg(not(unix))]
    let file = File::open(&path).map_err(|_| context_error())?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(context_error());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| context_error())?;
    if u64::try_from(bytes.len()).map_err(|_| context_error())? > CONFIG_LIMIT {
        return Err(context_error());
    }
    yaml_serde::from_slice(&bytes).map_err(|_| context_error())
}

fn bind(
    config: KubeConfig,
    expected: String,
    api: &PublishedApi,
    ca: &[u8],
) -> Result<Context, Error> {
    if config.api_version != "v1"
        || config.kind != "Config"
        || config.current != expected
        || ca.is_empty()
    {
        return Err(context_error());
    }
    let source = config.identity(&expected).ok_or_else(context_error)?;
    let endpoint = source
        .socket()
        .and_then(|address| loopback(address.ip()).map(|ip| SocketAddr::new(ip, address.port())))
        .filter(|address| api.endpoints.contains(address))
        .ok_or_else(context_error)?;
    if STANDARD.encode(ca) != source.certificate_authority_data {
        return Err(context_error());
    }
    config
        .bind(expected, endpoint, format!("https://{endpoint}"))
        .map_err(|_| context_error())
}

fn context_error() -> Error {
    Error::new(
        ErrorCode::Target,
        "KUBECONFIG must select the named local k3d API with matching endpoint and CA.",
    )
}

pub(super) fn release_only() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Existing k3d targets accept only module deployment and exact release removal.",
    )
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Two synthetic modules whose profiles and bundles share servers.
//!
//! `agent-ix/services` declares the servers `api` and `web`. `agent-ix/stack`
//! declares more servers and selects servers from both modules.

use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;

#[cfg(unix)]
use ix_module::manifest::MANIFEST_FILE;

use super::package::{Published, publish_files};

pub(crate) const SERVICES: &str = "agent-ix/services";
pub(crate) const STACK: &str = "agent-ix/stack";

/// Chart values that `development` gives to `api`.
pub(crate) const API_DEFAULTS: &str = "layer: profile\nprofile: defaults-sentinel\n";

const VAULT_SECRETS: &str = "secrets:\n  - name: vault-login\n    keys:\n      - secretKey: token\n        env: [STACK_TOKEN]\n";

/// A packaged service chart with one tag.
pub(crate) fn chart(name: &str, tag: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    chart_with(name, tag, None)
}

fn chart_with(name: &str, tag: &str, secrets: Option<&str>) -> Result<Vec<u8>, Box<dyn Error>> {
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(compressed);
    let metadata = format!(
        "apiVersion: v2\nname: {name}\nversion: 1.0.0\nannotations:\n  \
                 org.agent-ix.deployable: service\n  org.agent-ix.namespace: apps\n  \
                 org.agent-ix.tags: {tag}\n"
    );
    for (file, text) in [
        ("Chart.yaml", Some(&*metadata)),
        ("values.yaml", Some("layer: chart\n")),
        ("ix-local.secrets.yaml", secrets),
    ] {
        let Some(text) = text else { continue };
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len().try_into()?);
        header.set_mode(0o600);
        archive.append_data(&mut header, format!("{name}/{file}"), text.as_bytes())?;
    }
    Ok(archive.into_inner()?.finish()?)
}

/// Manifest header and one declarative server for each name.
pub(crate) fn manifest(id: &str, version: &str, servers: &[&str]) -> String {
    let mut text = format!(
        "manifest_version = 1\nid = \"{id}\"\nversion = \"{version}\"\n[compatibility]\nhost = \"*\"\n"
    );
    for server in servers {
        let _ = write!(
            text,
            "[[servers]]\nname = \"{server}\"\nstart = {{ entrypoint = \"bin/demo\", mode = \"passthrough\" }}\n"
        );
    }
    text
}

/// A definition that packages each named chart.
pub(crate) fn definition(charts: &[&str]) -> String {
    let mut text = "schema = 1\n".to_owned();
    for name in charts {
        let _ = write!(
            text,
            "[[servers]]\nname = \"{name}\"\nchart = \"charts/{name}.tgz\"\n"
        );
    }
    text
}

/// Publish the shared servers with charts. `web` has the tag `ui` and `api` the tag `core`.
pub(crate) fn publish_services(
    directory: &Path,
    version: &str,
) -> Result<Published, Box<dyn Error>> {
    let (api, web) = (chart("api", "core")?, chart("web", "ui")?);
    let definition = definition(&["api", "web"]);
    publish_files(
        directory,
        &manifest(SERVICES, version, &["api", "web"]),
        &[
            ("bin/demo", b"#!/bin/sh\n", 0o500),
            ("charts/api.tgz", &api, 0o400),
            ("charts/web.tgz", &web, 0o400),
            ("ix-deploy.toml", definition.as_bytes(), 0o400),
        ],
        &[],
    )
}

/// Publish the profiles and bundles.
///
/// | Contribution | Members |
/// |---|---|
/// | profile `development` | `api` and `store` with defaults, and a command |
/// | profile `alternate` | `api` with other defaults |
/// | profile `broken` | `web` with defaults that are not a mapping |
/// | profile `tools` | the command only |
/// | profile `bomb` | `web` with a small file that expands to a million nodes |
/// | profile `bare` | `plain`, which has no chart, and `store` |
/// | bundle `full` | `development`, `api` and `web` |
/// | bundle `clash` | `development` and `alternate` |
/// | bundle `twins` | the servers `web` of both modules |
/// | bundle `guarded` | `development` and `vault`, whose chart declares a credential |
pub(crate) fn publish_stack(
    directory: &Path,
    version: &str,
    api_defaults: &str,
) -> Result<Published, Box<dyn Error>> {
    stack_fixture(version, api_defaults, false, |manifest, files| {
        publish_files(directory, manifest, files, &[SERVICES])
    })
}

/// Write a standalone stack for the pinned reader. Its profile members are local to the link.
#[cfg(unix)]
#[allow(
    dead_code,
    reason = "only linked fixture targets need a source directory"
)]
pub(crate) fn linked_stack(
    directory: &Path,
    version: &str,
    api_defaults: &str,
) -> Result<(), Box<dyn Error>> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    stack_fixture(version, api_defaults, true, |manifest, files| {
        let manifest = (MANIFEST_FILE, manifest.as_bytes(), 0o400);
        for (name, bytes, mode) in std::iter::once(manifest).chain(files.iter().copied()) {
            let path = directory.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, bytes)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    })
}

/// The module that declares the shared servers.
const fn services(standalone: bool) -> &'static str {
    if standalone { STACK } else { SERVICES }
}

/// The manifest with the servers, profiles and bundles of the stack.
fn stack_manifest(version: &str, standalone: bool) -> String {
    let member = |module: &str, kind: &str, name: &str| {
        format!("{{ module = \"{module}\", kind = \"{kind}\", name = \"{name}\" }}")
    };
    let services = services(standalone);
    let (api, web) = (
        member(services, "server", "api"),
        member(services, "server", "web"),
    );
    let (store, plain) = (
        member(STACK, "server", "store"),
        member(STACK, "server", "plain"),
    );
    let (vault, twin) = (
        member(STACK, "server", "vault"),
        member(STACK, "server", "web"),
    );
    let command = member(STACK, "command", "stackctl");
    let (development, alternate) = (
        member(STACK, "profile", "development"),
        member(STACK, "profile", "alternate"),
    );
    let servers: &[&str] = if standalone {
        &["store", "plain", "vault", "web", "api"]
    } else {
        &["store", "plain", "vault", "web"]
    };
    let mut text = manifest(STACK, version, servers);
    text.push_str(
        "[[commands]]\nroot = \"stackctl\"\n[[commands.routes]]\npath = []\nhelp = \"Run\"\n\
         executable = { entrypoint = \"bin/demo\", mode = \"passthrough\" }\n",
    );
    for (kind, name, members) in [
        (
            "profiles",
            "development",
            [&*api, &store, &command].join(", "),
        ),
        ("profiles", "alternate", api.clone()),
        ("profiles", "broken", web.clone()),
        ("profiles", "tools", command.clone()),
        ("profiles", "bomb", web.clone()),
        ("profiles", "bare", [&*plain, &store].join(", ")),
        ("bundles", "twins", [&*web, &twin].join(", ")),
        ("bundles", "guarded", [&*development, &vault].join(", ")),
        ("bundles", "full", [&*development, &api, &web].join(", ")),
        ("bundles", "clash", [&*development, &alternate].join(", ")),
    ] {
        if standalone && name == "twins" {
            continue;
        }
        let _ = write!(
            text,
            "[[{kind}]]\nname = \"{name}\"\nmembers = [{members}]\n"
        );
    }
    text
}

/// The deployment definition with the charts and defaults of the stack.
fn stack_definition(standalone: bool) -> String {
    let charts: &[&str] = if standalone {
        &["store", "vault", "api", "web"]
    } else {
        &["store", "vault"]
    };
    let services = services(standalone);
    let mut definition = definition(charts);
    for (profile, module, server, file) in [
        ("development", services, "api", "api"),
        ("development", STACK, "store", "store"),
        ("alternate", services, "api", "store"),
        ("broken", services, "web", "broken"),
        ("bomb", services, "web", "bomb"),
    ] {
        if !definition.contains(&format!("name = \"{profile}\"")) {
            let _ = write!(definition, "[[profiles]]\nname = \"{profile}\"\n");
        }
        let _ = write!(
            definition,
            "[[profiles.values]]\nmodule = \"{module}\"\nserver = \"{server}\"\nfile = \"defaults/{file}.yaml\"\n"
        );
    }
    definition
}

fn stack_fixture<T>(
    version: &str,
    api_defaults: &str,
    standalone: bool,
    write: impl FnOnce(&str, &[(&str, &[u8], u32)]) -> Result<T, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let text = stack_manifest(version, standalone);
    let store_chart = chart("store", "core")?;
    let vault = chart_with("vault", "guarded", Some(VAULT_SECRETS))?;
    let bomb = format!(
        "base: &base [{}]\nlist: [{}]\n",
        ["x"; 1_000].join(","),
        ["*base"; 1_000].join(",")
    );
    let definition = stack_definition(standalone);
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("bin/demo", b"#!/bin/sh\n", 0o500),
        ("charts/store.tgz", &store_chart, 0o400),
        ("charts/vault.tgz", &vault, 0o400),
        ("defaults/bomb.yaml", bomb.as_bytes(), 0o400),
        ("defaults/api.yaml", api_defaults.as_bytes(), 0o400),
        ("defaults/store.yaml", b"store: defaults\n", 0o400),
        ("defaults/broken.yaml", b"- item\n", 0o400),
        ("ix-deploy.toml", definition.as_bytes(), 0o400),
    ];
    let linked_charts = if standalone {
        Some([chart("api", "core")?, chart("web", "ui")?])
    } else {
        None
    };
    if let Some([api, web]) = &linked_charts {
        files.extend([
            ("charts/api.tgz", api.as_slice(), 0o400),
            ("charts/web.tgz", web.as_slice(), 0o400),
        ]);
    }
    write(&text, &files)
}

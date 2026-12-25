// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Two synthetic modules whose profiles and bundles share servers.
//!
//! `agent-ix/services` declares the servers `api` and `web`. `agent-ix/stack`
//! declares the server `store` and selects servers from both modules.

use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::package::{Published, publish_files};

pub(crate) const SERVICES: &str = "agent-ix/services";
pub(crate) const STACK: &str = "agent-ix/stack";

/// Chart values that `development` gives to `api`.
pub(crate) const API_DEFAULTS: &str = "layer: profile\nprofile: defaults-sentinel\n";

/// A packaged service chart with one tag and one required credential.
pub(crate) fn chart(name: &str, tag: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(compressed);
    for (file, text) in [
        (
            "Chart.yaml",
            format!(
                "apiVersion: v2\nname: {name}\nversion: 1.0.0\nannotations:\n  \
                 org.agent-ix.deployable: service\n  org.agent-ix.namespace: apps\n  \
                 org.agent-ix.tags: {tag}\n"
            ),
        ),
        ("values.yaml", "layer: chart\n".to_owned()),
        (
            "ix-local.secrets.yaml",
            format!(
                "secrets:\n  - name: {name}-login\n    keys:\n      - secretKey: token\n        \
                 env: [STACK_TOKEN]\n"
            ),
        ),
    ] {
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
pub(crate) fn definition(charts: &[(&str, &[u8])]) -> String {
    let mut text = "schema = 1\n".to_owned();
    for (name, bytes) in charts {
        let _ = write!(
            text,
            "[[servers]]\nname = \"{name}\"\nchart = \"charts/{name}.tgz\"\ndigest = \"sha256:{}\"\n",
            hex::encode(Sha256::digest(bytes))
        );
    }
    text
}

/// Publish the shared servers. `web` carries the tag `ui` and `api` the tag `core`.
pub(crate) fn publish_services(
    directory: &Path,
    version: &str,
) -> Result<Published, Box<dyn Error>> {
    let (api, web) = (chart("api", "core")?, chart("web", "ui")?);
    let definition = definition(&[("api", &api), ("web", &web)]);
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
/// | profile `bare` | `plain`, which has no chart |
/// | bundle `full` | `development`, `api` and `web` |
/// | bundle `clash` | `development` and `alternate` |
pub(crate) fn publish_stack(
    directory: &Path,
    version: &str,
    api_defaults: &str,
) -> Result<Published, Box<dyn Error>> {
    let member = |module: &str, kind: &str, name: &str| {
        format!("{{ module = \"{module}\", kind = \"{kind}\", name = \"{name}\" }}")
    };
    let (api, web) = (
        member(SERVICES, "server", "api"),
        member(SERVICES, "server", "web"),
    );
    let (store, plain) = (
        member(STACK, "server", "store"),
        member(STACK, "server", "plain"),
    );
    let command = member(STACK, "command", "stackctl");
    let (development, alternate) = (
        member(STACK, "profile", "development"),
        member(STACK, "profile", "alternate"),
    );
    let mut text = manifest(STACK, version, &["store", "plain"]);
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
        ("profiles", "bare", plain),
        ("bundles", "full", [&*development, &api, &web].join(", ")),
        ("bundles", "clash", [&*development, &alternate].join(", ")),
    ] {
        let _ = write!(
            text,
            "[[{kind}]]\nname = \"{name}\"\nmembers = [{members}]\n"
        );
    }

    let chart = chart("store", "core")?;
    let mut definition = definition(&[("store", &chart)]);
    for (profile, module, server, file) in [
        ("development", SERVICES, "api", "api"),
        ("development", STACK, "store", "store"),
        ("alternate", SERVICES, "api", "store"),
        ("broken", SERVICES, "web", "broken"),
    ] {
        if !definition.contains(&format!("name = \"{profile}\"")) {
            let _ = write!(definition, "[[profiles]]\nname = \"{profile}\"\n");
        }
        let _ = write!(
            definition,
            "[[profiles.values]]\nmodule = \"{module}\"\nserver = \"{server}\"\nfile = \"defaults/{file}.yaml\"\n"
        );
    }
    publish_files(
        directory,
        &text,
        &[
            ("bin/demo", b"#!/bin/sh\n", 0o500),
            ("charts/store.tgz", &chart, 0o400),
            ("defaults/api.yaml", api_defaults.as_bytes(), 0o400),
            ("defaults/store.yaml", b"store: defaults\n", 0o400),
            ("defaults/broken.yaml", b"- item\n", 0o400),
            ("ix-deploy.toml", definition.as_bytes(), 0o400),
        ],
        &[SERVICES],
    )
}

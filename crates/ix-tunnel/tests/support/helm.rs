// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Real client-side rendering for the connector in the synthetic cluster.

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_cluster::{CommandResult, Error, ErrorCode};
use serde::Deserialize as _;
use serde_json::{Value, json};

use super::{APP_SENTINEL, REGISTRY_SENTINEL, ROTATED_TOKEN_SENTINEL, TOKEN_SENTINEL};

pub(crate) fn contains_fixture_credential(text: &str) -> bool {
    [
        APP_SENTINEL,
        REGISTRY_SENTINEL,
        ROTATED_TOKEN_SENTINEL,
        TOKEN_SENTINEL,
    ]
    .into_iter()
    .any(|token| text.contains(token) || text.contains(&STANDARD.encode(token)))
}

/// Report a custody failure even when the production provider replaces the error message.
pub(crate) fn reject_fixture_credential(text: &str, surface: &str) -> Result<(), Error> {
    if contains_fixture_credential(text) {
        let message = format!("A fixture credential reached {surface}; contents withheld.");
        eprintln!("{message}");
        return Err(Error::new(ErrorCode::Failed, message));
    }
    Ok(())
}

pub(crate) struct LocalHelm {
    pub(crate) binary: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) package: PathBuf,
    pub(crate) label: String,
}

/// Helm gets a disposable home and no access to the caller's environment or kubeconfig.
pub(crate) fn command(binary: &Path, home: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("HOME", home)
        .env("KUBECONFIG", home.join("kubeconfig"))
        .current_dir(home);
    command
}

impl LocalHelm {
    pub(crate) fn template(&self, args: &[&str]) -> Result<CommandResult, Error> {
        let [
            "template",
            "cloudflared",
            chart,
            "--namespace",
            "platform",
            "--values",
            values,
        ] = args
        else {
            return Err(Error::new(
                ErrorCode::Provider,
                "Unexpected connector template.",
            ));
        };
        self.render(chart, values, false)
    }

    pub(crate) fn render(
        &self,
        chart: &str,
        values: &str,
        upgrade: bool,
    ) -> Result<CommandResult, Error> {
        if Path::new(chart) != self.package || !self.package.is_file() {
            return Err(Error::new(
                ErrorCode::Provider,
                "Helm did not select the verified local package.",
            ));
        }
        let mut command = command(&self.binary, &self.home);
        command.args([
            "template",
            "cloudflared",
            chart,
            "--namespace",
            "platform",
            "--values",
            values,
            "--dry-run=client",
        ]);
        if upgrade {
            command.arg("--is-upgrade");
        }
        let output = command.output().map_err(|error| {
            Error::new(
                ErrorCode::Provider,
                format!("Cannot run local Helm: {error}"),
            )
        })?;
        reject_fixture_credential(&String::from_utf8_lossy(&output.stdout), "Helm stdout")?;
        reject_fixture_credential(&String::from_utf8_lossy(&output.stderr), "Helm stderr")?;
        if !output.status.success() {
            eprintln!("Local Helm connector render failed ({}).", output.status);
        }
        Ok(CommandResult {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: Vec::new(),
        })
    }
}

/// Take the objects from the install render and add the Deployment's API metadata.
pub(crate) fn connector_objects(manifest: &[u8]) -> Result<(Value, Value), Error> {
    let malformed = || Error::new(ErrorCode::Provider, "Malformed connector install manifest.");
    let text = std::str::from_utf8(manifest).map_err(|_| malformed())?;
    let (mut deployment, mut config) = (None, None);
    for document in yaml_serde::Deserializer::from_str(text) {
        let value = Value::deserialize(document).map_err(|_| malformed())?;
        match value.get("kind").and_then(Value::as_str) {
            Some("Deployment") => deployment = Some(value),
            Some("ConfigMap") => config = Some(value),
            _ => {}
        }
    }
    let mut deployment = deployment.ok_or_else(malformed)?;
    let metadata = deployment
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or_else(malformed)?;
    metadata.extend([
        ("namespace".into(), json!("platform")),
        ("generation".into(), json!(1)),
        ("resourceVersion".into(), json!("1")),
    ]);
    Ok((deployment, config.ok_or_else(malformed)?))
}

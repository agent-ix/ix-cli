// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installed profiles and bundles through the built host (FR-170 and FR-171).

use ix_marketplace::CatalogSources;
use ix_marketplace::lifecycle::ReceiptId;
use serde::Deserialize as _;

use super::approval::answer;
use super::package::{publish_files, source};
use super::stack::{
    API_DEFAULTS, SERVICES, STACK, chart, definition, manifest, publish_services, publish_stack,
};
use super::*;

const SITE_SENTINEL: &str = "site-sentinel";
const CREDENTIAL_SENTINEL: &str = "credential-sentinel";

/// A host with a local catalog and a Helm that also records its values files.
struct Site(Host);

impl Site {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let host = Host::new()?;
        fs::create_dir(host.path("catalog"))?;
        CatalogSources::new(host.path("config/marketplace")).add(source(&host.path("catalog"))?)?;
        for server in ["api", "web", "store"] {
            host.reply(
                &format!("helm-template-{server}"),
                &RENDER.replace("demo", server),
            )?;
        }
        host.program(
            "helm",
            &format!(
                "echo \"helm $*\" >> '{log}'\nprevious=\nfor argument; do\n\
                 if [ \"$previous\" = --values ]; then {{ echo \"# $2\"; cat \"$argument\"; }} >> '{values}'; fi\n\
                 previous=$argument\ndone\nexec cat '{replies}'/helm-$1-$2\n",
                log = host.path("calls").display(),
                values = host.path("values").display(),
                replies = host.path("replies").display(),
            ),
        )?;
        Ok(Self(host))
    }

    /// Publish both modules at `version`.
    fn publish(&self, version: &str, api_defaults: &str) -> Test {
        let catalog = self.0.path("catalog");
        publish_services(&catalog, version)?;
        publish_stack(&catalog, version, api_defaults)?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.0.command(env!("CARGO_BIN_EXE_ix"));
        command.env("STACK_TOKEN", CREDENTIAL_SENTINEL).args(args);
        command
    }

    fn run(&self, args: &[&str]) -> io::Result<Output> {
        self.command(args)
            .arg("--diagnostics-format=json")
            .stdin(Stdio::null())
            .output()
    }

    fn approve(&self, args: &[&str]) {
        let output = answer(self.command(args), "y");
        assert!(output.status.success(), "{output:?}");
    }

    fn up(&self, args: &[&str]) -> io::Result<Output> {
        self.run(&[&["local", "up"], args].concat())
    }

    fn preview(&self, args: &[&str]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let output = self.up(&[args, &["--json"]].concat())?;
        let text = String::from_utf8(output.stdout)?;
        let errors = String::from_utf8(output.stderr)?;
        assert!(output.status.success(), "{errors}");
        for hidden in [
            SENTINEL,
            SITE_SENTINEL,
            CREDENTIAL_SENTINEL,
            "defaults-sentinel",
        ] {
            assert!(!text.contains(hidden) && !errors.contains(hidden));
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// The code and message of a refusal that made no Helm call.
    fn refused(&self, args: &[&str]) -> Result<(String, String), Box<dyn std::error::Error>> {
        let before = self.0.calls()?.matches("helm ").count();
        let output = self.up(args)?;
        assert!(!output.status.success() && output.stdout.is_empty());
        assert_eq!(self.0.calls()?.matches("helm ").count(), before);
        let record: Value = serde_json::from_slice(&output.stderr)?;
        let text = |key| {
            record
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Ok((text("kind"), text("message")))
    }

    fn receipts(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let output = self.run(&["modules", "--json"])?;
        assert!(output.status.success(), "{output:?}");
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout)?;
        rows.iter()
            .filter_map(|row| row.get("receipt"))
            .map(|id| Ok(ReceiptId::deserialize(id)?.to_string()))
            .collect()
    }
}

fn names(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .filter_map(|row| row.pointer("/key/name").and_then(Value::as_str))
        .collect()
}

#[test]
#[trace("FR-171-AC-1", "FR-056-AC-2", "FR-052-AC-5")]
fn installation_and_listing_touch_no_cluster_and_no_operator_file() -> Test {
    let site = Site::new()?;
    let operator = [
        ("config/values.d/api.yaml", "layer: site # kept\n"),
        ("config/config.d/local.yaml", "# operator settings\n"),
        ("config/secrets/synthetic.age", SENTINEL),
    ];
    for (path, text) in operator {
        site.0.write(path, text)?;
    }
    let check = || -> Test {
        for (path, text) in operator {
            assert_eq!(fs::read_to_string(site.0.path(path))?, text);
        }
        assert_eq!(site.0.calls()?, "");
        Ok(())
    };
    site.publish("1.0.0", API_DEFAULTS)?;
    site.approve(&["install", STACK]);
    assert_eq!(site.receipts()?.len(), 2);
    check()?;
    site.publish("1.1.0", "layer: upgraded\n")?;
    site.approve(&["install", STACK]);
    let installed = site.receipts()?;
    assert_eq!(installed.len(), 4);
    check()?;
    let removal: Vec<_> = ["uninstall"]
        .into_iter()
        .chain(installed.iter().map(String::as_str))
        .collect();
    site.approve(&removal);
    assert_eq!(site.receipts()?, Vec::<String>::new());
    check()
}

#[test]
#[trace(
    "FR-171-AC-3",
    "FR-171-AC-4",
    "FR-171-AC-6",
    "FR-108-AC-1",
    "FR-056-AC-2"
)]
fn a_profile_preview_layers_defaults_below_the_operators_values() -> Test {
    let site = Site::new()?;
    site.publish("1.0.0", API_DEFAULTS)?;
    site.approve(&["install", STACK]);
    site.0.write(
        "config/values.d/api.yaml",
        format!("layer: site\nsite: {SITE_SENTINEL}\n"),
    )?;
    let profile = format!("{STACK}:development");
    let selection = ["--profile", &profile];
    let rows = site.preview(&[&selection[..], &["--plan"]].concat())?;
    assert_eq!(names(&rows), ["api", "store"]);
    // The plan renders each chart too. Keep only the calls of the comparison.
    for log in ["values", "calls"] {
        fs::remove_file(site.0.path(log))?;
    }

    let options = ["--diff", "--tag", "v9", "--namespace", "preview"];
    let rows = site.preview(&[&selection[..], &options].concat())?;
    assert_eq!(names(&rows), ["api", "store"]);
    for row in &rows {
        assert_eq!(row.get("change"), Some(&json!("install")));
        assert_eq!(row.pointer("/key/namespace"), Some(&json!("preview")));
        assert!(
            row.get("prerequisites")
                .and_then(Value::as_array)
                .is_some_and(|items| items.contains(&json!("scoped_deployment_credentials")))
        );
    }
    assert_eq!(
        fs::read_to_string(site.0.path("values"))?,
        format!(
            "# api\n{API_DEFAULTS}# api\nlayer: site\nsite: {SITE_SENTINEL}\n\
             # store\nstore: defaults\n"
        )
    );
    let calls = site.0.calls()?;
    for call in calls.lines().filter(|call| call.starts_with("helm ")) {
        assert!(
            ["helm list ", "helm template "]
                .iter()
                .any(|read| call.starts_with(read)),
            "{call}"
        );
    }
    assert!(
        !calls
            .lines()
            .any(|call| call.starts_with("kubectl ") && call.contains("secret"))
    );
    for call in calls
        .lines()
        .filter(|call| call.starts_with("helm template "))
    {
        assert_eq!(settings(call).get("ix-service.image.tag"), Some(&"v9"));
        assert!(call.rfind("--values") < call.find("--set-string"), "{call}");
    }

    let bundle = format!("{STACK}:full");
    let filtered =
        |filter: [&str; 2]| site.preview(&[&["--bundle", &bundle, "--plan"][..], &filter].concat());
    assert_eq!(
        names(&filtered(["--include-tag", "core"])?),
        ["api", "store"]
    );
    assert_eq!(names(&filtered(["--exclude-tag", "core"])?), ["web"]);
    let (code, _) = site.refused(&["--bundle", &bundle, "--plan", "--include-tag", "absent"])?;
    assert_eq!(code, "deploy_invalid");
    Ok(())
}

#[test]
#[trace("FR-171-AC-2", "FR-171-AC-3", "FR-171-AC-4")]
fn an_unusable_selection_is_refused_before_helm() -> Test {
    let site = Site::new()?;
    site.publish("1.0.0", API_DEFAULTS)?;
    let profile = format!("{STACK}:development");
    let missing = || site.refused(&["--profile", &profile, "--plan"]);
    assert_eq!(missing()?.0, "receipt_missing");
    site.approve(&["install", STACK, "--project"]);
    assert_eq!(missing()?.0, "receipt_missing");
    let rows = site.preview(&["--profile", &profile, "--project", "--plan"])?;
    assert_eq!(names(&rows), ["api", "store"]);
    site.approve(&["install", STACK, "--inactive"]);
    assert_eq!(missing()?.0, "module_inactive");

    // `plain` has no chart, so its malformed values are reported only if they are read first.
    site.0.write("config/values.d/plain.yaml", "- item\n")?;
    let bare = format!("{STACK}:bare");
    let (code, message) = site.refused(&["--profile", &bare, "--project", "--plan"])?;
    assert_eq!(code, "deploy_invalid");
    assert!(message.contains("values.d/plain.yaml"), "{message}");
    fs::remove_file(site.0.path("config/values.d/plain.yaml"))?;
    let (code, _) = site.refused(&["--profile", &bare, "--project", "--plan"])?;
    assert_eq!(code, "deploy_unavailable");

    for args in [
        &["--profile", &*profile, "--bundle", &profile][..],
        &["--profile", &profile, "demo"],
        &["--profile", &profile, "--from-source"],
        &["--bundle", &profile, "--src"],
        &["--bundle", &profile, "--latest"],
        &["--project", "demo"],
        &["--profile", STACK],
    ] {
        let (code, _) = site.refused(&[args, &["--plan"]].concat())?;
        assert_eq!(code, "invalid_invocation", "{args:?}");
    }
    Ok(())
}

#[test]
#[trace("FR-170-AC-4")]
fn an_invalid_definition_is_neither_installed_nor_packaged() -> Test {
    let site = Site::new()?;
    let packaged = chart("api", "core")?;
    let definition = definition(&[("api", &packaged)]);
    let published = publish_files(
        &site.0.path("catalog"),
        &manifest(SERVICES, "1.0.0", &["api"]),
        &[
            ("bin/demo", b"#!/bin/sh\n", 0o500),
            ("charts/api.tgz", b"other bytes", 0o400),
            ("ix-deploy.toml", definition.as_bytes(), 0o400),
        ],
        &[],
    )?;
    let install = answer(site.command(&["install", SERVICES]), "y");
    assert!(!install.status.success());
    let screen = String::from_utf8(install.stderr)?;
    assert!(
        screen.contains("A deployment chart does not match its digest."),
        "{screen}"
    );
    assert_eq!(site.receipts()?, Vec::<String>::new());

    let file = published.file.display().to_string();
    let output_directory = site.0.path("packages");
    fs::create_dir(&output_directory)?;
    let destination = output_directory.display().to_string();
    for args in [
        &["module", "validate", &*file][..],
        &["module", "package", &file, "--output-dir", &destination],
    ] {
        let output = site.run(args)?;
        assert!(!output.status.success() && output.stdout.is_empty());
        let record: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(record.get("kind"), Some(&json!("admission_rejected")));
        assert_eq!(
            record.get("reason"),
            Some(&json!("invalid_deployment_definition"))
        );
    }
    assert!(fs::read_dir(output_directory)?.next().is_none());
    assert_eq!(site.0.calls()?, "");
    Ok(())
}

#[test]
#[trace("FR-170-AC-1")]
fn a_module_with_a_valid_definition_validates_and_packages() -> Test {
    let site = Site::new()?;
    let published = publish_services(&site.0.path("catalog"), "1.0.0")?;
    let file = published.file.display().to_string();
    let output_directory = site.0.path("packages");
    fs::create_dir(&output_directory)?;
    let destination = output_directory.display().to_string();
    for args in [
        &["module", "validate", &*file][..],
        &["module", "package", &file, "--output-dir", &destination],
    ] {
        let output = site.run(args)?;
        assert!(output.status.success(), "{output:?}");
    }
    assert!(fs::read_dir(output_directory)?.next().is_some());
    assert_eq!(site.0.calls()?, "");
    Ok(())
}

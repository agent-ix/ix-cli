// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installed profiles, bundles and servers through the built host (FR-180 and FR-181).

use ix_marketplace::CatalogSources;
use ix_marketplace::lifecycle::ReceiptId;
use serde::Deserialize as _;

use super::approval::answer;
use super::package::{publish_files, source};
use super::stack::{
    API_DEFAULTS, SERVICES, STACK, definition, linked_stack, manifest, publish_services,
    publish_stack,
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

    fn stack_source(
        &self,
        version: &str,
        api_defaults: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let directory = self.0.path(&format!("stack-{version}"));
        linked_stack(&directory, version, api_defaults)?;
        Ok(directory)
    }

    fn link(&self, source: &std::path::Path, flags: &[&str]) -> Test {
        let source = source.to_str().ok_or("expected a UTF-8 source path")?;
        self.approve(&[&["link", source][..], flags].concat());
        Ok(())
    }

    fn install_stack(&self, version: &str, api_defaults: &str, catalog: bool) -> Test {
        if catalog {
            self.publish(version, api_defaults)?;
            self.approve(&["install", STACK]);
        } else {
            self.link(&self.stack_source(version, api_defaults)?, &[])?;
        }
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
#[trace("FR-181-AC-1", "FR-056-AC-2")]
fn installation_and_listing_touch_no_cluster_and_no_operator_file() -> Test {
    install_and_list(false)
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer for the external stack and services closure after the pinned rust-v0.1.0 reader window"
)]
#[trace("FR-181-AC-1", "FR-056-AC-2", "FR-052-AC-5")]
fn catalog_installation_and_listing_touch_no_cluster_and_no_operator_file() -> Test {
    install_and_list(true)
}

fn install_and_list(catalog: bool) -> Test {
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
    let receipts_per_version = if catalog { 2 } else { 1 };
    site.install_stack("1.0.0", API_DEFAULTS, catalog)?;
    assert_eq!(site.receipts()?.len(), receipts_per_version);
    check()?;
    site.install_stack("1.1.0", "layer: upgraded\n", catalog)?;
    let installed = site.receipts()?;
    assert_eq!(installed.len(), 2 * receipts_per_version);
    check()?;
    let removal: Vec<_> = ["uninstall"]
        .into_iter()
        .chain(installed.iter().map(String::as_str))
        .collect();
    site.approve(&removal);
    assert_eq!(site.receipts()?, Vec::<String>::new());
    check()
}

/// Every Helm call reads or renders locally, and no kubectl call names a Secret.
fn assert_only_reads(calls: &str) {
    assert!(calls.contains("helm template "), "{calls}");
    for call in calls.lines().map(str::to_ascii_lowercase) {
        if call.starts_with("helm ") {
            assert!(
                ["helm list ", "helm template "]
                    .iter()
                    .any(|read| call.starts_with(read)),
                "{call}"
            );
        }
        if call.starts_with("kubectl ") {
            assert!(call.starts_with("kubectl config view "), "{call}");
        }
    }
}

#[test]
#[trace(
    "FR-181-AC-3",
    "FR-181-AC-4",
    "FR-181-AC-6",
    "FR-108-AC-1",
    "FR-056-AC-2",
    "FR-054-AC-2"
)]
fn a_profile_preview_layers_defaults_below_the_operators_values() -> Test {
    check_profile_preview(false)
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer for pinned cross-module profile receipts after the rust-v0.1.0 reader window"
)]
#[trace("FR-180-AC-1", "FR-181-AC-2", "FR-181-AC-3", "FR-181-AC-4")]
fn a_catalog_profile_preview_layers_defaults_for_other_modules() -> Test {
    check_profile_preview(true)
}

fn check_profile_preview(catalog: bool) -> Test {
    let site = Site::new()?;
    site.install_stack("1.0.0", API_DEFAULTS, catalog)?;
    site.0.write(
        "config/values.d/api.yaml",
        format!("layer: site\nsite: {SITE_SENTINEL}\n"),
    )?;
    let profile = format!("{STACK}:development");
    let selection = ["--profile", &profile];
    let rows = site.preview(&[&selection[..], &["--plan"]].concat())?;
    assert_eq!(names(&rows), ["api", "store"]);
    assert_only_reads(&site.0.calls()?);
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
                .is_some_and(|items| !items.contains(&json!("scoped_deployment_credentials")))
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
    assert_only_reads(&calls);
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
#[trace("FR-181-AC-2", "FR-181-AC-3", "FR-181-AC-4", "FR-054-AC-2")]
fn an_unusable_selection_is_refused_before_helm() -> Test {
    let site = Site::new()?;
    let source = site.stack_source("1.0.0", API_DEFAULTS)?;
    let profile = format!("{STACK}:development");
    let missing = || site.refused(&["--profile", &profile, "--plan"]);
    assert_eq!(missing()?.0, "receipt_missing");
    site.link(&source, &["--project"])?;
    assert_eq!(missing()?.0, "receipt_missing");
    let rows = site.preview(&["--profile", &profile, "--project", "--plan"])?;
    assert_eq!(names(&rows), ["api", "store"]);
    site.link(&source, &["--inactive"])?;
    assert_eq!(missing()?.0, "module_inactive");

    // The first member has no chart. The malformed values of the last member are reported
    // only if every values file is read before any chart.
    site.0.write("config/values.d/store.yaml", "- item\n")?;
    let bare = format!("{STACK}:bare");
    let (code, message) = site.refused(&["--profile", &bare, "--project", "--plan"])?;
    assert_eq!(code, "deploy_invalid");
    assert!(message.contains("values.d/store.yaml"), "{message}");
    fs::remove_file(site.0.path("config/values.d/store.yaml"))?;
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
#[trace("FR-181-AC-10", "FR-054-AC-5")]
fn one_server_is_planned_alone_and_an_unusable_one_makes_no_helm_call() -> Test {
    let site = Site::new()?;
    let source = site.stack_source("1.0.0", API_DEFAULTS)?;
    let server = format!("{STACK}:api");
    let refused = |name: &str| site.refused(&["--server", name, "--plan"]);
    assert_eq!(refused(&server)?.0, "receipt_missing");
    site.link(&source, &["--inactive"])?;
    assert_eq!(refused(&server)?.0, "module_inactive");
    site.link(&source, &[])?;
    let rows = site.preview(&["--server", &server, "--diff"])?;
    assert_eq!(names(&rows), ["api"]);
    assert_only_reads(&site.0.calls()?);
    // The profile that also names the server adds no defaults.
    assert!(!site.0.path("values").exists());

    let (code, message) = refused(&format!("{STACK}:absent"))?;
    assert!(
        !code.is_empty() && code != "invalid_invocation",
        "{message}"
    );
    // A profile is not a server.
    let (code, message) = refused(&format!("{STACK}:development"))?;
    assert!(
        !code.is_empty() && code != "invalid_invocation",
        "{message}"
    );
    for args in [
        &["--server", &*server, "--profile", &server][..],
        &["--server", &server, "--bundle", &server],
        &["--server", &server, "demo"],
        &["--server", &server, "--from-source"],
        &["--server", &server, "--src"],
        &["--server", &server, "--latest"],
        &["--server", STACK],
    ] {
        let (code, _) = site.refused(&[args, &["--plan"]].concat())?;
        assert_eq!(code, "invalid_invocation", "{args:?}");
    }
    Ok(())
}

#[test]
#[trace("FR-180-AC-4", "FR-060-AC-7")]
fn an_invalid_definition_is_neither_installed_nor_packaged() -> Test {
    reject_invalid_definition(false)
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer so ix install can reach invalid deployment definition admission"
)]
#[trace("FR-180-AC-4")]
fn catalog_install_reaches_invalid_deployment_definition_admission() -> Test {
    reject_invalid_definition(true)
}

fn reject_invalid_definition(catalog: bool) -> Test {
    let site = Site::new()?;
    let definition = definition(&["api"]);
    let manifest = manifest(SERVICES, "1.0.0", &["api"]);
    let published = publish_files(
        &site.0.path("catalog"),
        &manifest,
        &[
            ("bin/demo", b"#!/bin/sh\n", 0o500),
            ("ix-deploy.toml", definition.as_bytes(), 0o400),
        ],
        &[],
    )?;
    let install = if catalog {
        answer(site.command(&["install", SERVICES]), "y")
    } else {
        #[cfg(not(feature = "catalog-writer"))]
        {
            let guarded = site.run(&["install", SERVICES])?;
            assert!(!guarded.status.success() && guarded.stdout.is_empty());
            let record: Value = serde_json::from_slice(&guarded.stderr)?;
            assert_eq!(record.get("kind"), Some(&json!("rollback_incompatible")));
            assert_eq!(site.receipts()?, Vec::<String>::new());
            assert_eq!(site.0.calls()?, "");
        }

        site.0.write("invalid/ix-module.toml", &manifest)?;
        site.0.write("invalid/ix-deploy.toml", &definition)?;
        site.0.write("invalid/bin/demo", "#!/bin/sh\n")?;
        fs::set_permissions(
            site.0.path("invalid/bin/demo"),
            fs::Permissions::from_mode(0o500),
        )?;
        answer(site.command(&["link", "invalid"]), "y")
    };
    assert!(!install.status.success());
    let screen = String::from_utf8(install.stderr)?;
    assert!(
        screen.contains("A deployment input is not a bounded regular file in the artifact."),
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
#[trace("FR-180-AC-1")]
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

#[test]
#[trace("FR-181-AC-7", "FR-181-AC-2")]
fn a_module_chart_gets_no_deployment_credential() -> Test {
    let site = Site::new()?;
    site.install_stack("1.0.0", API_DEFAULTS, false)?;
    let guarded = format!("{STACK}:guarded");
    for mode in ["--plan", "--diff"] {
        let (code, message) = site.refused(&["--bundle", &guarded, mode])?;
        assert_eq!(code, "deploy_unavailable");
        assert!(message.contains("vault"), "{message}");
        assert!(!message.contains(CREDENTIAL_SENTINEL));
    }
    let others = ["--bundle", &guarded, "--plan", "--exclude-tag", "guarded"];
    assert_eq!(names(&site.preview(&others)?), ["api", "store"]);

    site.0.reply(
        "helm-template-store",
        "---\n# Source: store/templates/object.yaml\napiVersion: apps/v1\nkind: Deployment\n\
         metadata:\n  name: store\nspec:\n  template:\n    spec:\n      volumes:\n\
         \x20       - secret: {secretName: ghcr-creds}\n",
    )?;
    let development = format!("{STACK}:development");
    let output = site.up(&["--profile", &development, "--plan"])?;
    assert!(!output.status.success() && output.stdout.is_empty());
    let record: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(record.get("kind"), Some(&json!("deploy_unavailable")));
    assert_only_reads(&site.0.calls()?);
    Ok(())
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install distinct modules with one server name under a pinned external closure"
)]
#[trace("FR-181-AC-2")]
fn two_catalog_servers_with_one_name_are_refused_before_helm() -> Test {
    let site = Site::new()?;
    site.install_stack("1.0.0", API_DEFAULTS, true)?;
    let twins = format!("{STACK}:twins");
    for mode in ["--plan", "--diff"] {
        let (code, message) = site.refused(&["--bundle", &twins, mode])?;
        assert_eq!(code, "deploy_conflict");
        assert!(message.contains("one name"), "{message}");
        assert!(!message.contains(CREDENTIAL_SENTINEL));
    }
    Ok(())
}

#[test]
#[trace("FR-181-AC-11")]
fn linked_profile_recovers_across_host_restarts() -> Test {
    let site = Site::new()?;
    let source = site.stack_source("1.0.0", "layer: original\n")?;
    let profile = format!("{STACK}:development");
    let args = ["--profile", &profile, "--plan"];
    site.link(&source, &["--inactive"])?;
    let installed = site.receipts()?;
    let [original] = installed.as_slice() else {
        return Err("expected one inactive receipt".into());
    };
    // Every invocation starts another host against the same state.
    for _ in 0..2 {
        assert_eq!(site.refused(&args)?.0, "module_inactive");
    }
    let check = |expected: &str| -> Test {
        assert_eq!(names(&site.preview(&args)?), ["api", "store"]);
        let values = site.0.path("values");
        assert!(fs::read_to_string(&values)?.contains(expected));
        fs::remove_file(values)?;
        Ok(())
    };
    site.approve(&["rollback", original]);
    check("layer: original")?;
    site.link(&site.stack_source("1.1.0", "layer: upgraded\n")?, &[])?;
    check("layer: upgraded")?;
    let all = site.receipts()?;
    assert_eq!(all.len(), 2);
    assert!(!site.run(&["rollback", original])?.status.success());
    check("layer: upgraded")?;
    site.approve(&["rollback", original]);
    check("layer: original")?;
    let removal: Vec<_> = ["uninstall"]
        .into_iter()
        .chain(all.iter().map(String::as_str))
        .collect();
    site.approve(&removal);
    assert_eq!(site.receipts()?, [] as [String; 0]);
    assert_eq!(site.refused(&args)?.0, "receipt_missing");
    assert_only_reads(&site.0.calls()?);
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Deployment definitions of module artifacts (FR-170).

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use ix_marketplace::ArtifactDigest;
use ix_marketplace::lifecycle::{
    DEPLOYMENT_FILE, DeploymentDefinition, LifecycleCause, LifecycleCode,
    MAX_DEPLOYMENT_INPUT_BYTES,
};
use ix_module::manifest::{ModuleId, ModuleManifest};
use ix_trace_rs::trace;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const CHART: &[u8] = b"synthetic chart archive";
const MANIFEST: &str = r#"
manifest_version = 1
id = "fixture/kit"
version = "1.0.0"
[compatibility]
host = "*"
[[servers]]
name = "api"
start = { entrypoint = "bin/api", mode = "passthrough" }
[[profiles]]
name = "development"
members = [
    { module = "fixture/kit", kind = "server", name = "api" },
    { module = "fixture/other", kind = "server", name = "store" },
    { module = "fixture/other", kind = "command", name = "ctl" },
]
"#;

fn sha(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn valid() -> String {
    format!(
        r#"
schema = 1
[[servers]]
name = "api"
chart = "charts/api.tgz"
digest = "{}"
[[profiles]]
name = "development"
[[profiles.values]]
module = "fixture/kit"
server = "api"
file = "defaults/api.yaml"
[[profiles.values]]
module = "fixture/other"
server = "store"
file = "defaults/store.yaml"
"#,
        sha(CHART)
    )
}

/// An artifact directory that satisfies the valid definition.
fn artifact() -> TempDir {
    let root = TempDir::new().unwrap();
    for directory in ["charts", "defaults"] {
        fs::create_dir(root.path().join(directory)).unwrap();
    }
    fs::write(root.path().join("charts/api.tgz"), CHART).unwrap();
    for file in ["defaults/api.yaml", "defaults/store.yaml"] {
        fs::write(root.path().join(file), "layer: profile\n").unwrap();
    }
    root
}

fn read(root: &Path) -> Result<DeploymentDefinition, (LifecycleCode, Option<LifecycleCause>)> {
    let manifest = ModuleManifest::parse(MANIFEST).unwrap();
    DeploymentDefinition::read(root, &manifest).map_err(|error| (error.code(), error.cause()))
}

fn refused(root: &Path, case: &str) {
    assert_eq!(
        read(root),
        Err((
            LifecycleCode::AdmissionRejected,
            Some(LifecycleCause::DeploymentDefinition)
        )),
        "{case}"
    );
}

#[test]
#[trace("FR-170-AC-1")]
fn a_definition_names_the_charts_and_defaults_of_the_declared_members() {
    let root = artifact();
    let absent = read(root.path()).unwrap();
    assert!(absent.chart("api").is_none());

    fs::write(root.path().join(DEPLOYMENT_FILE), valid()).unwrap();
    let definition = read(root.path()).unwrap();
    let chart = definition.chart("api").unwrap();
    assert_eq!(chart.chart, "charts/api.tgz");
    assert_eq!(chart.digest, ArtifactDigest::try_new(&sha(CHART)).unwrap());
    let defaults = |profile: &str, module: &str, server: &str| {
        let module = ModuleId::try_new("fixture", module).unwrap();
        definition
            .defaults(profile, &module, server)
            .map(str::to_owned)
    };
    assert_eq!(
        defaults("development", "kit", "api").as_deref(),
        Some("defaults/api.yaml")
    );
    assert_eq!(
        defaults("development", "other", "store").as_deref(),
        Some("defaults/store.yaml")
    );
    assert_eq!(defaults("development", "other", "api"), None);
    assert_eq!(defaults("other", "kit", "api"), None);
}

#[test]
#[trace("FR-170-AC-2")]
fn a_definition_must_match_its_schema_and_the_manifest() {
    let root = artifact();
    let valid = valid();
    let server = valid
        .split_once("[[servers]]")
        .and_then(|(_, rest)| rest.split_once("[[profiles]]"))
        .map(|(server, _)| server)
        .unwrap();
    let edited = |from: &str, to: &str| {
        assert!(valid.contains(from), "{from}");
        valid.replacen(from, to, 1)
    };
    for text in [
        "not toml".to_owned(),
        edited("schema = 1", ""),
        edited("schema = 1", "schema = 2"),
        edited("schema = 1", "schema = 1\nextra = true"),
        edited("chart = ", "url = \"https://chart.invalid\"\nchart = "),
        edited("name = \"api\"", "name = \"absent\""),
        format!("{valid}\n[[servers]]{server}"),
        edited("name = \"development\"", "name = \"absent\""),
        format!("{valid}\n[[profiles]]\nname = \"development\"\n"),
        edited("server = \"store\"", "server = \"absent\""),
        edited("server = \"store\"", "server = \"ctl\""),
        edited("module = \"fixture/other\"", "module = \"fixture/kit\""),
        format!(
            "{valid}\n[[profiles.values]]\nmodule = \"fixture/kit\"\nserver = \"api\"\nfile = \"defaults/store.yaml\"\n"
        ),
        edited("digest = \"sha256:", "digest = \"sha1:"),
    ] {
        fs::write(root.path().join(DEPLOYMENT_FILE), &text).unwrap();
        refused(root.path(), &text);
    }
}

#[test]
#[trace("FR-170-AC-3")]
fn a_definition_reads_only_bounded_regular_files_of_its_artifact() {
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("api.tgz"), CHART).unwrap();
    let root = artifact();
    let definition = root.path().join(DEPLOYMENT_FILE);
    symlink(
        outside.path().join("api.tgz"),
        root.path().join("charts/link.tgz"),
    )
    .unwrap();
    symlink(outside.path(), root.path().join("linked")).unwrap();
    let oversized = fs::File::create(root.path().join("defaults/large.yaml")).unwrap();
    oversized
        .set_len(u64::try_from(MAX_DEPLOYMENT_INPUT_BYTES).unwrap() + 1)
        .unwrap();
    let absolute = outside.path().join("api.tgz").display().to_string();
    for (from, to) in [
        ("charts/api.tgz", &*absolute),
        ("charts/api.tgz", "../api.tgz"),
        ("charts/api.tgz", "charts/../charts/api.tgz"),
        ("charts/api.tgz", "charts/link.tgz"),
        ("charts/api.tgz", "linked/api.tgz"),
        ("charts/api.tgz", "charts"),
        ("charts/api.tgz", "charts/absent.tgz"),
        ("defaults/api.yaml", "defaults/large.yaml"),
        ("defaults/api.yaml", "defaults"),
    ] {
        fs::write(&definition, valid().replacen(from, to, 1)).unwrap();
        refused(root.path(), to);
    }

    fs::write(&definition, valid()).unwrap();
    read(root.path()).unwrap();
    fs::write(root.path().join("charts/api.tgz"), "other bytes").unwrap();
    refused(root.path(), "another digest");

    let root = artifact();
    let definition = root.path().join(DEPLOYMENT_FILE);
    fs::write(outside.path().join(DEPLOYMENT_FILE), valid()).unwrap();
    symlink(outside.path().join(DEPLOYMENT_FILE), &definition).unwrap();
    refused(root.path(), "a linked definition");
    fs::remove_file(&definition).unwrap();
    fs::write(
        &definition,
        format!("{}#{}", valid(), " ".repeat(256 * 1024)),
    )
    .unwrap();
    refused(root.path(), "an oversized definition");
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use ix_elements::{
    ElementErrorCode, ElementType, RepositorySteps, Template, TemplateAccess, element_repository,
    module_repository, scaffold, validate_template,
};
use ix_module::manifest::{AdmissionContext, ModuleId, admit_artifact};
use ix_trace_rs::trace;
use semver::Version;

use super::repositories::entries;
use super::{Fixture, NO_CALLS};

const HOST: &str = "0.1.0";

#[test]
#[trace("FR-148-AC-1", "FR-056-AC-1")]
fn the_module_repository_builds_and_passes_admission() {
    let fixture = Fixture::new();
    let project = fixture.project("Sample Tool", RepositorySteps::Commit);
    let repository =
        module_repository(&project.name, &project.organization, HOST, &BTreeSet::new()).unwrap();
    let path = scaffold(&project, &Template::BuiltIn(repository), &fixture.tools()).unwrap();
    assert_eq!(path, fixture.output().join("sample-tool"));
    assert_eq!(fixture.repositories.calls("cookiecutter"), NO_CALLS);
    assert_eq!(
        fixture.repositories.git(&path, &["log", "--format=%s"]),
        "feat: scaffold from ix-module (ix-module)"
    );

    let readme = fs::read_to_string(path.join("README.md")).unwrap();
    let install = readme
        .lines()
        .find_map(|line| line.strip_prefix("cargo "))
        .unwrap();
    let built = Command::new(env!("CARGO"))
        .args(install.split_whitespace())
        .arg("--offline")
        .current_dir(&path)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(fixture.repositories.git(&path, &["status", "--short"]), "");

    let artifact = path.join("module");
    let id = ModuleId::try_new("fixture-org", "sample-tool").unwrap();
    let admitted = admit_artifact(&AdmissionContext {
        host_version: &Version::parse(HOST).unwrap(),
        platform: "linux/x86_64",
        protocols: &[],
        artifact_root: &artifact,
        verified_id: &id,
        reserved_roots: &BTreeSet::new(),
        reserved_routes: &BTreeMap::new(),
        root_owners: &BTreeMap::new(),
        storage_owners: &BTreeMap::new(),
        reserved_storage: &BTreeSet::new(),
    })
    .unwrap();
    let command = &admitted.manifest().commands[0];
    assert_eq!(command.root, "sample-tool");
    let entrypoint = &command.routes[0].executable.entrypoint;
    let output = Command::new(artifact.join(entrypoint)).output().unwrap();
    assert_eq!(output.stdout, b"Hello from sample-tool.\n");
}

#[test]
#[trace("FR-148-AC-2")]
fn invalid_and_reserved_module_names_are_refused() {
    let reserved = BTreeSet::from(["marketplace".to_owned()]);
    for (name, organization) in [
        ("config", "fixture"),
        ("marketplace", "fixture"),
        ("9lives", "fixture"),
        ("tool", "Fixture"),
        (&"a".repeat(70), "fixture"),
    ] {
        let error = module_repository(
            &name.parse().unwrap(),
            &organization.parse().unwrap(),
            HOST,
            &reserved,
        )
        .unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::NameInvalid, "{name}");
    }
}

#[test]
#[trace("FR-148-AC-3", "FR-148-AC-4", "FR-013-AC-2", "FR-013-AC-3")]
fn a_new_element_is_a_usable_template() {
    let fixture = Fixture::new();
    let element: ElementType = "api-cookiecutter".parse().unwrap();
    assert_eq!(element.as_str(), "api");
    let project = fixture.project("api", RepositorySteps::Remote);
    let repository = element_repository(&element, &project.organization);
    let path = scaffold(&project, &Template::BuiltIn(repository), &fixture.tools()).unwrap();
    assert_eq!(path, fixture.output().join("api-cookiecutter"));
    assert_eq!(
        entries(&path),
        [
            ".git",
            "README.md",
            "cookiecutter.json",
            "hooks",
            "spec",
            "{{ cookiecutter.project_slug }}"
        ]
    );
    let spec = fs::read_to_string(path.join("spec/spec.md")).unwrap();
    let frontmatter: serde_json::Value =
        yaml_serde::from_str(spec.split("---\n").nth(1).unwrap()).unwrap();
    assert_eq!(frontmatter["component_type"], "template");
    assert_eq!(frontmatter["template_for"], serde_json::json!(["api"]));
    validate_template(&path).unwrap();
    assert_eq!(
        fixture.repositories.calls("gh"),
        [
            vec![
                "repo",
                "create",
                "fixture-org/api-cookiecutter",
                "--private",
                "--source=.",
                "--remote=origin",
                "--push"
            ],
            vec![
                "repo",
                "edit",
                "fixture-org/api-cookiecutter",
                "--add-topic",
                "ix-element"
            ],
        ]
    );

    let origin = fixture.repositories.origin("fixture-org/api-cookiecutter");
    fs::create_dir_all(origin.parent().unwrap()).unwrap();
    fs::rename(&path, &origin).unwrap();
    let template = fixture
        .template("fixture-org/api-cookiecutter", TemplateAccess::Online)
        .unwrap();
    let project = fixture.project("Orders API", RepositorySteps::None);
    let generated = scaffold(&project, &template, &fixture.tools()).unwrap();
    assert_eq!(
        fs::read_to_string(generated.join("README.md")).unwrap(),
        "# Orders API\n"
    );
}

/// The program of the real release that the templates are written for.
#[expect(clippy::expect_used, reason = "failed fixture setup stops the test")]
fn cookiecutter() -> PathBuf {
    let output = Command::new("uvx")
        .args(["--from", "cookiecutter==2.7.1", "sh", "-c"])
        .arg("command -v cookiecutter")
        .output()
        .expect("this test gets Cookiecutter from `uvx`, which is part of uv");
    assert!(output.status.success(), "{output:?}");
    PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
}

#[test]
#[trace("FR-148-AC-3")]
fn the_released_cookiecutter_renders_a_new_element() {
    let fixture = Fixture::new();
    let double = fixture.repositories.path("bin/cookiecutter");
    fs::remove_file(&double).unwrap();
    std::os::unix::fs::symlink(cookiecutter(), &double).unwrap();
    let element: ElementType = "api".parse().unwrap();
    let project = fixture.project("api", RepositorySteps::Commit);
    let repository = element_repository(&element, &project.organization);
    let path = scaffold(&project, &Template::BuiltIn(repository), &fixture.tools()).unwrap();
    let origin = fixture.repositories.origin("fixture-org/api-cookiecutter");
    fs::create_dir_all(origin.parent().unwrap()).unwrap();
    fs::rename(&path, &origin).unwrap();
    for name in ["Orders API", "Orders Two"] {
        let template = fixture
            .template("fixture-org/api-cookiecutter", TemplateAccess::Online)
            .unwrap();
        let project = fixture.project(name, RepositorySteps::None);
        let generated = scaffold(&project, &template, &fixture.tools()).unwrap();
        assert_eq!(
            fs::read_to_string(generated.join("README.md")).unwrap(),
            format!("# {name}\n")
        );
    }
    assert_eq!(
        entries(&fixture.repositories.path("home/.cookiecutter_replay")),
        ["ix-element.json"]
    );
}

#[test]
#[trace("FR-148-AC-3")]
fn element_types_are_repository_slugs() {
    for name in ["", "-cookiecutter", "Api", "a--b", "a-", "1a", "a_b", "a/b"] {
        let error = name.parse::<ElementType>().unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::NameInvalid, "{name:?}");
    }
}

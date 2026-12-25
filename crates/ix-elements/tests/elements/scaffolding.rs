// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;

use ix_elements::{
    ElementErrorCode, Organization, ProjectName, RepositorySteps, TemplateAccess, Tools, scaffold,
};
use ix_trace_rs::trace;

use super::repositories::{TEMPLATE, entries};
use super::{Fixture, NO_CALLS};

const SERVICE: &str = "agent-ix/service-cookiecutter";

fn fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.repositories.commit(SERVICE, &TEMPLATE);
    fixture
}

fn run(
    fixture: &Fixture,
    steps: RepositorySteps,
    tools: &Tools,
) -> Result<std::path::PathBuf, ix_elements::ElementError> {
    let template = fixture.template(SERVICE, TemplateAccess::Online)?;
    scaffold(&fixture.project("My App", steps), &template, tools)
}

#[test]
#[trace("FR-147-AC-1", "FR-147-AC-5", "FR-011-AC-3", "FR-011-AC-7")]
fn a_project_is_published_alone_with_its_modes() {
    let fixture = fixture();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = fixture.repositories.origin(SERVICE).join(TEMPLATE[1].0);
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
        fixture.repositories.commit_all(SERVICE);
    }
    let path = run(&fixture, RepositorySteps::None, &fixture.tools()).unwrap();
    assert_eq!(path, fixture.output().join("my-app"));
    assert_eq!(entries(&fixture.output()), ["my-app"]);
    assert_eq!(entries(&path), ["README.md"]);
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "# My App by fixture-org\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = path.join("README.md").metadata().unwrap().permissions();
        assert_eq!(mode.mode() & 0o111, 0o111);
    }
    assert_eq!(fixture.repositories.calls("gh"), NO_CALLS);
}

#[test]
#[trace("FR-147-AC-2")]
fn unusable_names_are_refused() {
    for name in [
        "",
        " ",
        "--",
        "a/b",
        "a\\b",
        "..",
        "a..b",
        "a\nb",
        "é",
        "a {{ 1 }}",
        "a {% raw %}",
        "a {# b #}",
        "a}",
    ] {
        let error = name.parse::<ProjectName>().unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::NameInvalid, "{name:?}");
    }
    for name in ["", "-a", "a/b", "a.b", "a b", "a_b"] {
        let error = name.parse::<Organization>().unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::NameInvalid, "{name:?}");
    }
    for (name, slug) in [
        ("My App", "my-app"),
        ("my__app", "my-app"),
        ("-a--b-", "a-b"),
        ("v1.2", "v12"),
        ("A . B", "a-b"),
    ] {
        assert_eq!(name.parse::<ProjectName>().unwrap().slug(), slug);
    }
}

#[test]
#[trace("FR-147-AC-2")]
fn a_name_cannot_hold_a_delimiter_that_the_template_sets() {
    let fixture = Fixture::new();
    let declaration = r#"{
        "project_name": "Demo",
        "_jinja2_env_vars": {"variable_start_string": "[[", "variable_end_string": "]]"}
    }"#;
    fixture
        .repositories
        .commit(SERVICE, &[(TEMPLATE[0].0, declaration), TEMPLATE[1]]);
    let template = fixture.template(SERVICE, TemplateAccess::Online).unwrap();
    let project = fixture.project("App [[ 1 ]]", RepositorySteps::None);
    let error = scaffold(&project, &template, &fixture.tools()).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::NameInvalid);
    assert!(!fixture.output().exists());
    assert_eq!(fixture.repositories.calls("cookiecutter"), NO_CALLS);
}

#[test]
#[trace("FR-147-AC-3", "FR-056-AC-1")]
fn occupied_destinations_are_never_replaced() {
    let fixture = fixture();
    let destination = fixture.output().join("my-app");
    let refused = |tools: &Tools, git: &str| {
        let error = run(&fixture, RepositorySteps::Remote, tools).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::DestinationOccupied);
        assert_eq!(error.context()["path"], destination.display().to_string());
        assert_eq!(error.context()["git"], git);
        assert_eq!(entries(&fixture.output()), ["my-app"]);
    };
    fs::create_dir_all(&destination).unwrap();
    refused(&fixture.tools(), "absent");
    assert_eq!(entries(&destination), [""; 0]);
    fs::create_dir(destination.join(".git")).unwrap();
    refused(&fixture.tools(), "present");
    fs::remove_dir_all(&destination).unwrap();
    fs::write(&destination, "mine").unwrap();
    refused(&fixture.tools(), "absent");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "mine");
    fs::remove_file(&destination).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", &destination).unwrap();
        refused(&fixture.tools(), "absent");
        assert!(destination.is_symlink());
        fs::remove_file(&destination).unwrap();
    }
    assert_eq!(fixture.repositories.calls("cookiecutter"), NO_CALLS);

    let racing = fixture.tools().with_environment("IX_TEST_RENDER", "occupy");
    refused(&racing, "absent");
    assert_eq!(
        fs::read_to_string(destination.join("theirs")).unwrap(),
        "kept"
    );
    assert_eq!(fixture.repositories.calls("gh"), NO_CALLS);
}

#[test]
#[trace("FR-147-AC-4")]
fn failed_or_ambiguous_output_leaves_no_project() {
    let fixture = fixture();
    let failing = fixture
        .tools()
        .with_environment("IX_TEST_FAIL", "cookiecutter");
    let error = run(&fixture, RepositorySteps::Remote, &failing).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::RenderFailed);
    for output in ["second", "none", "file", "link", "hidden"] {
        let tools = fixture.tools().with_environment("IX_TEST_RENDER", output);
        let error = run(&fixture, RepositorySteps::Remote, &tools).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::OutputInvalid, "{output}");
        assert!(entries(&fixture.output()).is_empty(), "{output}");
    }
    assert_eq!(fixture.repositories.calls("gh"), NO_CALLS);
}

#[test]
#[trace(
    "FR-147-AC-5",
    "FR-011-AC-4",
    "FR-011-AC-5",
    "FR-011-AC-6",
    "FR-056-AC-1"
)]
fn repository_steps_follow_the_switches() {
    let fixture = fixture();
    let subject = |path: &std::path::Path| {
        fixture
            .repositories
            .git(path, &["log", "--format=%s", "main"])
    };
    let message = "feat: scaffold from service-cookiecutter (service)";

    let path = run(&fixture, RepositorySteps::Commit, &fixture.tools()).unwrap();
    assert_eq!(subject(&path), message);
    assert_eq!(fixture.repositories.git(&path, &["status", "--short"]), "");
    assert_eq!(fixture.repositories.calls("gh"), NO_CALLS);
    fs::remove_dir_all(&path).unwrap();

    let path = run(&fixture, RepositorySteps::Remote, &fixture.tools()).unwrap();
    assert_eq!(subject(&path), message);
    let create = [
        "repo",
        "create",
        "fixture-org/my-app",
        "--private",
        "--source=.",
        "--remote=origin",
        "--push",
    ];
    assert_eq!(fixture.repositories.calls("gh"), [create]);
    fs::remove_dir_all(&path).unwrap();

    let tools = fixture
        .tools()
        .with_environment("IX_TEST_RENDER", "repository");
    let path = run(&fixture, RepositorySteps::Commit, &tools).unwrap();
    assert_eq!(entries(&path.join(".git")), [""; 0]);
}

#[test]
#[trace("FR-147-AC-6")]
fn later_failures_keep_and_name_the_published_project() {
    let fixture = fixture();
    let destination = fixture.output().join("my-app");
    let unnamed = fixture
        .tools()
        .with_environment("GIT_AUTHOR_NAME", "")
        .with_environment("GIT_COMMITTER_NAME", "");
    let failing = fixture.tools().with_environment("IX_TEST_FAIL", "gh");
    for (tools, step) in [(unnamed, "commit"), (failing, "remote")] {
        let error = run(&fixture, RepositorySteps::Remote, &tools).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::RepositoryFailed);
        assert_eq!(error.context()["step"], step);
        assert_eq!(error.context()["path"], destination.display().to_string());
        assert!(destination.join("README.md").is_file());
        fs::remove_dir_all(&destination).unwrap();
    }

    // Only the doubles are on this path, so `git` and then `gh` are missing.
    let bin = fixture.repositories.path("bin");
    fs::remove_file(bin.join("gh")).unwrap();
    let template = fixture.template(SERVICE, TemplateAccess::Offline).unwrap();
    let project = fixture.project("My App", RepositorySteps::Remote);
    let tools = fixture.tools().with_environment("PATH", &bin);
    let committed = tools
        .clone()
        .with_environment("IX_TEST_RENDER", "repository");
    for (tools, step, tool) in [(&tools, "commit", "git"), (&committed, "remote", "gh")] {
        let error = scaffold(&project, &template, tools).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::RepositoryFailed);
        assert_eq!(error.context()["step"], step);
        assert_eq!(error.context()["tool"], tool);
        let message = error.to_string();
        assert!(
            message.contains(&format!("`{tool}` is required")),
            "{message}"
        );
        assert!(
            message.contains(&destination.display().to_string()),
            "{message}"
        );
        assert!(destination.join("README.md").is_file());
        fs::remove_dir_all(&destination).unwrap();
    }

    fs::remove_file(bin.join("cookiecutter")).unwrap();
    let error = scaffold(&project, &template, &tools).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::ToolUnavailable);
    assert_eq!(error.context()["tool"], "cookiecutter");
    assert_eq!(entries(&fixture.output()), [""; 0]);
}

#[test]
#[trace("FR-147-AC-7")]
fn an_outer_repository_reaches_no_tool() {
    let fixture = fixture();
    let outer = fixture.repositories.origin("agent-ix/outer");
    let head = fixture
        .repositories
        .commit("agent-ix/outer", &[("file", "x")]);
    let tools = fixture
        .tools()
        .with_environment("GIT_DIR", outer.join(".git"))
        .with_environment("GIT_WORK_TREE", &outer)
        .with_environment("GIT_INDEX_FILE", outer.join(".git/index"));
    let path = run(&fixture, RepositorySteps::Remote, &tools).unwrap();
    for program in ["cookiecutter", "gh"] {
        let variables = fixture.repositories.variables(program).concat();
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            assert!(!variables.contains(&name.to_owned()), "{program} {name}");
        }
    }
    let git = |directory, arguments: &[&str]| fixture.repositories.git(directory, arguments);
    assert_eq!(git(&path, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&outer, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&outer, &["status", "--short"]), "");
}

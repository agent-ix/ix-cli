// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;

use ix_elements::{
    ElementError, ElementErrorCode, RepositorySteps, Template, TemplateAccess, TemplateStore,
    Tools, scaffold,
};
use ix_trace_rs::trace;

use super::repositories::{TEMPLATE, entries};
use super::{Fixture, NO_CALLS, element};

const SERVICE: &str = "agent-ix/service-cookiecutter";

fn readme(template: &Template) -> String {
    let Template::Repository { checkout, .. } = template else {
        panic!("a repository template is required");
    };
    let path = checkout.root().join(TEMPLATE[1].0);
    fs::read_to_string(path).unwrap()
}

#[test]
#[trace("FR-146-AC-1", "FR-056-AC-1")]
fn the_pinned_commit_scaffolds_offline_after_the_origin_is_gone() {
    let fixture = Fixture::new();
    let first = fixture.repositories.commit(SERVICE, &TEMPLATE);
    let tools = fixture.tools();
    let store = TemplateStore::new(&fixture.cache(), &tools);
    let service = element(SERVICE);
    assert_eq!(
        use_online(&fixture, "first", &tools).unwrap(),
        "# first by fixture-org\n"
    );

    let changed = [TEMPLATE[0], (TEMPLATE[1].0, "changed\n")];
    fixture.repositories.commit(SERVICE, &changed);
    let offline = fixture.template(SERVICE, TemplateAccess::Offline).unwrap();
    assert_eq!(readme(&offline), TEMPLATE[1].1);
    assert_eq!(use_online(&fixture, "second", &tools).unwrap(), "changed\n");

    fixture.repositories.disconnect();
    let template = fixture.template(SERVICE, TemplateAccess::Offline).unwrap();
    assert_eq!(readme(&template), "changed\n");
    let project = fixture.project("Demo", RepositorySteps::None);
    let path = scaffold(&project, &template, &tools).unwrap();
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "changed\n"
    );
    let old = service.pinned(first);
    let checkout = store.checkout(&old, TemplateAccess::Offline).unwrap();
    assert!(checkout.root().join("spec/spec.md").is_file());

    let online = store.select(&service, TemplateAccess::Online).unwrap_err();
    assert_eq!(online.code(), ElementErrorCode::TemplateUnavailable);
    for missing in [
        store
            .select(&element("agent-ix/unseen"), TemplateAccess::Offline)
            .unwrap_err(),
        store
            .checkout(&service.pinned("0".repeat(40)), TemplateAccess::Offline)
            .unwrap_err(),
    ] {
        assert_eq!(missing.code(), ElementErrorCode::OfflineMissing);
    }
}

/// Scaffolds from the current commit and returns the generated file.
fn use_online(fixture: &Fixture, name: &str, tools: &Tools) -> Result<String, ElementError> {
    let template = fixture.template(SERVICE, TemplateAccess::Online)?;
    let project = fixture.project(name, RepositorySteps::Remote);
    let path = scaffold(&project, &template, tools)?;
    Ok(fs::read_to_string(path.join("README.md")).unwrap())
}

#[test]
#[trace("FR-146-AC-6")]
fn only_a_successful_use_moves_the_offline_commit() {
    let fixture = Fixture::new();
    let tools = fixture.tools();
    let offline = || readme(&fixture.template(SERVICE, TemplateAccess::Offline).unwrap());
    let commit = |declaration, content| {
        let files = [(TEMPLATE[0].0, declaration), (TEMPLATE[1].0, content)];
        fixture.repositories.commit(SERVICE, &files);
    };
    commit(TEMPLATE[0].1, "good");
    use_online(&fixture, "first", &tools).unwrap();

    commit("{}", "invalid");
    let error = use_online(&fixture, "second", &tools).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::TemplateInvalid);
    assert_eq!(offline(), "good");

    commit(r#"{"project_name": "no slug"}"#, "unrenderable");
    let error = use_online(&fixture, "second", &tools).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::RenderFailed);
    assert_eq!(offline(), "good");

    // The project exists after a failed remote step, so the template was usable.
    commit(TEMPLATE[0].1, "better");
    let failing = fixture.tools().with_environment("IX_TEST_FAIL", "gh");
    let error = use_online(&fixture, "second", &failing).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::RepositoryFailed);
    assert_eq!(offline(), "better");
}

#[test]
#[trace("FR-146-AC-7")]
fn a_tag_object_is_never_a_template_commit() {
    let fixture = Fixture::new();
    fixture.repositories.commit(SERVICE, &TEMPLATE);
    let origin = fixture.repositories.origin(SERVICE);
    let git = |arguments: &[&str]| fixture.repositories.git(&origin, arguments);
    git(&["tag", "--annotate", "--message=fixture", "v1"]);
    let tag = git(&["rev-parse", "v1"]);
    assert_ne!(tag, git(&["rev-parse", "HEAD"]));

    let tools = fixture.tools();
    let store = TemplateStore::new(&fixture.cache(), &tools);
    let pinned = element(SERVICE).pinned(tag);
    for access in [
        TemplateAccess::Online,
        TemplateAccess::Online,
        TemplateAccess::Offline,
    ] {
        let error = store.checkout(&pinned, access).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::TemplateUnavailable);
        assert!(error.to_string().contains("not a commit"), "{error}");
    }
}

#[test]
#[trace("FR-146-AC-2")]
fn repositories_with_one_name_keep_separate_templates() {
    let fixture = Fixture::new();
    for owner in ["one", "two"] {
        let files = [TEMPLATE[0], (TEMPLATE[1].0, owner)];
        fixture
            .repositories
            .commit(&format!("{owner}/service"), &files);
        let template = fixture
            .template(&format!("{owner}/service"), TemplateAccess::Online)
            .unwrap();
        let project = fixture.project(owner, RepositorySteps::None);
        scaffold(&project, &template, &fixture.tools()).unwrap();
    }
    fixture.repositories.disconnect();
    for owner in ["one", "two"] {
        let template = fixture
            .template(&format!("{owner}/service"), TemplateAccess::Offline)
            .unwrap();
        assert_eq!(readme(&template), owner);
    }
}

#[test]
#[trace("FR-146-AC-3")]
fn invalid_templates_never_reach_the_renderer() {
    let fixture = Fixture::new();
    let project = TEMPLATE[1];
    let declaration = |content| vec![("cookiecutter.json", content), project];
    let refused = |repository: &str| {
        let template = fixture
            .template(repository, TemplateAccess::Online)
            .unwrap();
        let request = fixture.project("Demo", RepositorySteps::None);
        let error = scaffold(&request, &template, &fixture.tools()).unwrap_err();
        assert_eq!(
            error.code(),
            ElementErrorCode::TemplateInvalid,
            "{repository}"
        );
    };
    for (name, files) in [
        ("undeclared", vec![project]),
        ("malformed", declaration("{")),
        ("list", declaration("[]")),
        ("unnamed", declaration(r#"{"name": "x"}"#)),
        ("empty", vec![TEMPLATE[0]]),
        (
            "ambiguous",
            vec![TEMPLATE[0], project, ("{{cookiecutter.other}}/x", "x")],
        ),
        (
            "file",
            vec![TEMPLATE[0], ("{{cookiecutter.project_slug}}", "x")],
        ),
    ] {
        let repository = format!("agent-ix/{name}");
        fixture.repositories.commit(&repository, &files);
        refused(&repository);
    }
    #[cfg(unix)]
    for (name, target) in [
        ("absolute", "/etc/hostname"),
        ("escaping", "../../outside"),
        ("dangling", "missing"),
    ] {
        let repository = format!("agent-ix/{name}");
        fixture.repositories.commit(&repository, &TEMPLATE);
        let link = fixture.repositories.origin(&repository).join("spec/link");
        std::os::unix::fs::symlink(target, link).unwrap();
        fixture.repositories.commit_all(&repository);
        refused(&repository);
    }
    assert_eq!(fixture.repositories.calls("cookiecutter"), NO_CALLS);
    assert_eq!(entries(&fixture.output()), [""; 0]);
}

#[test]
#[trace("FR-146-AC-5")]
fn attributes_and_operator_configuration_do_not_change_template_bytes() {
    let fixture = Fixture::new();
    let exact = "one\ntwo $Id$\n";
    let files = [
        TEMPLATE[0],
        (TEMPLATE[1].0, exact),
        (".gitattributes", "*.md text eol=crlf ident filter=broken\n"),
    ];
    fixture.repositories.commit(SERVICE, &files);
    let hooks = fixture.repositories.path("hooks");
    fs::create_dir(&hooks).unwrap();
    let config = fixture.repositories.path("gitconfig");
    let inherited = fs::read_to_string(&config).unwrap();
    let text = format!(
        "{inherited}[filter \"broken\"]\n\tsmudge = false\n\trequired = true\n[core]\n\tautocrlf = true\n\thooksPath = {}\n",
        hooks.display()
    );
    fs::write(&config, text).unwrap();
    // A file that cannot run makes Git fail if it starts the hook.
    let hook = hooks.join("reference-transaction");
    fs::write(&hook, "#!/nonexistent\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let template = fixture.template(SERVICE, TemplateAccess::Online).unwrap();
    assert_eq!(readme(&template), exact);
}

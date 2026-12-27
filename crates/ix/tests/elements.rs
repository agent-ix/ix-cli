// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native elements routes against seeded caches, local origins and inert tools.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    unreachable_pub
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ix_cli_kit::Outcome;
#[cfg(unix)]
use ix_marketplace::CatalogSources;
use ix_trace_rs::trace;
use serde_json::{Value, json};

#[cfg(unix)]
#[path = "support/approval.rs"]
mod approval;
#[cfg(unix)]
#[path = "support/package.rs"]
mod package;
#[path = "../../ix-elements/tests/support/repositories.rs"]
mod repositories;

use repositories::{Repositories, TEMPLATE, entries};

const SERVICE: &str = "agent-ix/service-cookiecutter";
const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// One IX state root and working directory. Every network request would fail.
struct Host {
    repositories: Repositories,
}

impl Host {
    fn new() -> Self {
        let host = Self {
            repositories: Repositories::new("host-element-tools"),
        };
        fs::create_dir(host.work()).unwrap();
        host
    }

    fn root(&self) -> PathBuf {
        self.repositories.path("ix")
    }

    fn work(&self) -> PathBuf {
        self.repositories.path("work")
    }

    fn command(&self, root: &Path, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .env("IX_OFFICIAL_CATALOG", "off")
            .arg("--config-root")
            .arg(root)
            .args(arguments)
            .current_dir(self.work())
            .envs(
                self.repositories
                    .environment()
                    .iter()
                    .map(|(name, value)| (name, value)),
            );
        // An unreachable proxy keeps a wrongly started request off the network.
        for variable in ["HTTPS_PROXY", "ALL_PROXY", "https_proxy", "all_proxy"] {
            command.env(variable, "http://127.0.0.1:1");
        }
        command
    }

    fn ix(&self, arguments: &[&str]) -> Output {
        self.command(&self.root(), arguments).output().unwrap()
    }

    fn success(&self, arguments: &[&str]) -> String {
        let output = self.ix(arguments);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    }

    /// Requires a refusal with one JSON diagnostic and no result.
    fn refused(&self, arguments: &[&str], outcome: Outcome, code: &str) -> Value {
        let output = self.ix(&[&["--diagnostics-format=json"], arguments].concat());
        assert_eq!(text(&output.stdout), "");
        assert_eq!(output.status.code(), Some(i32::from(outcome.code())));
        let diagnostic: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(diagnostic["kind"], code, "{diagnostic}");
        diagnostic
    }

    /// Stores a fresh npm discovery record for an organization.
    fn seed(&self, owner: &str, names: &[&str]) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let elements: Vec<_> = names
            .iter()
            .map(|name| {
                json!({
                    "type": name.trim_end_matches("-cookiecutter"), "name": name,
                    "description": format!("{name} template"),
                    "repoUrl": format!("https://github.com/{owner}/{name}"),
                    "tap": format!("github.com/{owner}"),
                })
            })
            .collect();
        let record = json!({
            "cachedAt": u64::try_from(now.as_millis()).unwrap(), "elements": elements,
        });
        let path = self.record(owner);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, record.to_string()).unwrap();
    }

    fn record(&self, owner: &str) -> PathBuf {
        self.root()
            .join(format!("cache/elements/github_com_{owner}.json"))
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Requires the fragments in order.
fn ordered(report: &str, fragments: &[&str]) {
    let mut rest = report;
    for fragment in fragments {
        let (_, after) = rest
            .split_once(fragment)
            .unwrap_or_else(|| panic!("{fragment} is missing or out of order in {report}"));
        rest = after;
    }
}

#[test]
#[trace(
    "FR-144-AC-1",
    "FR-144-AC-2",
    "FR-144-AC-6",
    "FR-012-AC-4",
    "FR-012-AC-6",
    "FR-048-AC-6"
)]
fn tap_routes_share_the_npm_file_and_cache() {
    let host = Host::new();
    let listed = host.ix(&["elements", "tap", "list"]);
    assert!(listed.status.success());
    assert_eq!(text(&listed.stderr), "");
    assert_eq!(
        text(&listed.stdout),
        "  ⊙  [ ix elements tap list ]\n┌─┘\n• github.com/agent-ix  — (root)\n\n✧ 1 tap configured.\n"
    );
    assert!(!host.root().exists());

    host.seed("agent-ix", &[]);
    host.seed("vendor", &[]);
    let added = host.success(&["elements", "tap", "add", "github.com/vendor"]);
    assert!(added.contains("Added tap github.com/vendor."), "{added}");
    assert!(added.contains("can run code"), "{added}");
    assert!(host.record("agent-ix").exists());
    assert!(!host.record("vendor").exists());
    assert_eq!(
        fs::read_to_string(host.root().join("elements-taps.yaml")).unwrap(),
        "taps:\n- github.com/agent-ix\n- github.com/vendor\n"
    );
    let repeated = host.success(&["elements", "tap", "add", "github.com/vendor"]);
    assert!(repeated.contains("already configured"), "{repeated}");
    assert!(!repeated.contains("can run code"), "{repeated}");

    let other = host
        .command(
            &host.repositories.path("other"),
            &["elements", "tap", "list"],
        )
        .output()
        .unwrap();
    assert!(!text(&other.stdout).contains("vendor"));

    let refused = host.ix(&["elements", "tap", "remove", "github.com/agent-ix"]);
    assert_eq!(
        refused.status.code(),
        Some(i32::from(Outcome::Refused.code()))
    );
    assert_eq!(text(&refused.stdout), "");
    assert_eq!(
        text(&refused.stderr),
        "error: Cannot remove the root tap 'github.com/agent-ix'.\n"
    );
    host.refused(
        &["elements", "tap", "add", "gitlab.com/vendor"],
        Outcome::Invalid,
        "element_tap_invalid",
    );

    host.seed("vendor", &[]);
    host.success(&["elements", "tap", "remove", "github.com/vendor"]);
    assert!(!host.record("vendor").exists());
    let listed = host.success(&["elements", "tap", "list"]);
    assert!(!listed.contains("vendor"), "{listed}");
}

#[test]
#[trace(
    "FR-145-AC-4",
    "FR-145-AC-5",
    "FR-010-AC-1",
    "FR-010-AC-2",
    "FR-010-AC-4"
)]
fn the_listing_groups_every_source_and_reports_a_failed_one() {
    let host = Host::new();
    host.seed("agent-ix", &[]);
    let empty = host.success(&["elements", "list"]);
    assert!(empty.contains("ix elements tap add"), "{empty}");

    let index = host.repositories.path("ix-index.json");
    let release = json!({
        "artifacts": [{"platform": "linux/x86_64", "digest": DIGEST, "location": "kit.tar"}],
        "dependencies": [],
        "contributions": [
            {"key": {"kind": "command", "name": "kit"}, "members": []},
            {"key": {"kind": "element", "name": "worker"}, "members": []},
        ],
    });
    let document = json!({
        "schema_version": 1, "publisher": "fixture",
        "entries": [{
            "name": "kit", "version": "1.2.3",
            "contributions": ["command", "element"], "release": release,
        }],
    });
    fs::write(&index, document.to_string()).unwrap();
    host.success(&[
        "marketplace",
        "add",
        "local-catalog",
        "--kind",
        "local",
        "--location",
        index.to_str().unwrap(),
        "--publisher",
        "fixture",
    ]);
    host.seed("agent-ix", &["service-cookiecutter"]);
    host.success(&["elements", "tap", "add", "github.com/solo/tool"]);
    let taps = fs::read(host.root().join("elements-taps.yaml")).unwrap();

    let groups = [
        "github.com/agent-ix\n",
        "service  — service-cookiecutter template",
        "github.com/solo/tool\n",
        "tool\n",
        "Built-in\n",
        "ix-module  — ",
        "local-catalog (marketplace)\n",
        "fixture/kit:worker  — 1.2.3 (",
    ];
    let report = host.success(&["elements", "list"]);
    ordered(&report, &groups);
    ordered(&report, &["4 elements available."]);
    assert!(!report.contains("kit:kit"), "{report}");
    ordered(&host.success(&["elements", "list", "--offline"]), &groups);
    assert_eq!(entries(&host.work()), [""; 0]);
    assert_eq!(
        fs::read(host.root().join("elements-taps.yaml")).unwrap(),
        taps
    );
    assert!(!host.root().join("module-lifecycle").exists());

    host.success(&["elements", "tap", "add", "github.com/unread"]);
    let partial = host.ix(&["--diagnostics-format=json", "elements", "list", "--offline"]);
    assert_eq!(
        partial.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    ordered(&text(&partial.stdout), &groups);
    let diagnostic: Value = serde_json::from_slice(&partial.stderr).unwrap();
    assert_eq!(diagnostic["kind"], "element_offline_missing");
    assert_eq!(diagnostic["subject"], "github.com/unread");

    host.refused(
        &["elements", "list", "--offline", "--refresh"],
        Outcome::Invalid,
        "invalid_invocation",
    );
}

#[test]
#[trace(
    "FR-146-AC-1",
    "FR-147-AC-3",
    "FR-147-AC-5",
    "FR-147-AC-6",
    "FR-056-AC-1"
)]
fn init_scaffolds_a_tap_element_online_and_from_cache() {
    let host = Host::new();
    host.seed("agent-ix", &["service-cookiecutter"]);
    host.repositories.commit(SERVICE, &TEMPLATE);
    let online = host.ix(&["elements", "init", "service", "First App", "--org", "acme"]);
    assert!(online.status.success(), "{}", text(&online.stderr));
    let report = text(&online.stdout);
    assert!(report.contains("first-app"), "{report}");
    assert!(!report.contains("progress"), "{report}");
    let first = host.work().join("first-app");
    assert_eq!(
        fs::read_to_string(first.join("README.md")).unwrap(),
        "# First App by acme\n"
    );
    assert_eq!(host.repositories.calls("gh")[0][2], "acme/first-app");

    let occupied = host.refused(
        &["elements", "init", "service", "First App"],
        Outcome::Refused,
        "element_destination_occupied",
    );
    assert!(
        occupied["message"]
            .as_str()
            .unwrap()
            .contains("with a Git repository"),
        "{occupied}"
    );

    host.repositories.disconnect();
    host.refused(
        &["elements", "init", "service", "second"],
        Outcome::Refused,
        "element_template_unavailable",
    );
    let offline = ["elements", "init", "service", "second", "--offline"];
    host.success(&[&offline[..], &["--output-dir", "nested/out", "--no-git"]].concat());
    let second = host.work().join("nested/out/second");
    assert_eq!(entries(&second), ["README.md"]);
    assert_eq!(host.repositories.calls("gh").len(), 1);

    let failed = host
        .command(
            &host.root(),
            &[&["--diagnostics-format=json"], &offline[..]].concat(),
        )
        .env("IX_TEST_FAIL", "gh")
        .output()
        .unwrap();
    assert_eq!(
        failed.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    assert_eq!(text(&failed.stdout), "");
    let diagnostic: Value =
        serde_json::from_str(text(&failed.stderr).lines().last().unwrap()).unwrap();
    assert_eq!(diagnostic["kind"], "element_repository_failed");
    assert_eq!(diagnostic["reason"], "remote");
    assert!(host.work().join("second/README.md").is_file());

    host.refused(
        &["elements", "init", "absent", "third"],
        Outcome::Refused,
        "element_unknown",
    );
    host.refused(
        &["elements", "init", "service", "../third"],
        Outcome::Invalid,
        "element_name_invalid",
    );
    assert_eq!(entries(&host.work()), ["first-app", "nested", "second"]);
}

#[test]
#[trace("FR-147-AC-7", "FR-147-AC-8")]
fn tools_receive_no_outer_repository_and_the_renderer_no_token() {
    const TOKENS: [&str; 5] = [
        "IX_GITHUB_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "IX_GHCR_TOKEN",
        "CR_PAT",
    ];
    let host = Host::new();
    host.seed("agent-ix", &["service-cookiecutter"]);
    host.repositories.commit(SERVICE, &TEMPLATE);
    let outer = host.repositories.origin("acme/outer");
    let head = host.repositories.commit("acme/outer", &[("file", "x")]);
    let mut command = host.command(
        &host.root(),
        &["elements", "init", "service", "App", "--org", "acme"],
    );
    command
        .env("GIT_DIR", outer.join(".git"))
        .env("GIT_WORK_TREE", &outer)
        .env("GIT_INDEX_FILE", outer.join(".git/index"))
        .envs(TOKENS.map(|name| (name, "synthetic")));
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));

    let received = |program: &str, name: &str| {
        let starts = host.repositories.variables(program);
        assert_eq!(starts.len(), 1, "{program}");
        starts[0].iter().any(|variable| variable == name)
    };
    for program in ["cookiecutter", "gh"] {
        assert!(received(program, "PATH") && received(program, "HOME"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            assert!(!received(program, name), "{program} received {name}");
        }
    }
    for name in TOKENS {
        assert!(!received("cookiecutter", name), "{name}");
        assert!(received("gh", name), "{name}");
    }
    let git = |directory: &Path, arguments: &[&str]| host.repositories.git(directory, arguments);
    let app = host.work().join("app");
    assert_eq!(git(&app, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&outer, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&outer, &["status", "--short"]), "");
}

#[test]
#[trace("FR-148-AC-1", "FR-148-AC-2")]
fn the_module_repository_needs_no_cache_or_renderer() {
    let host = Host::new();
    fs::remove_file(host.repositories.path("bin/cookiecutter")).unwrap();
    host.success(&[
        "elements",
        "init",
        "ix-module",
        "Sample Tool",
        "--org",
        "acme",
        "--no-github",
    ]);
    let manifest =
        fs::read_to_string(host.work().join("sample-tool/module/ix-module.toml")).unwrap();
    assert!(
        manifest.contains(r#"id = "acme/sample-tool""#),
        "{manifest}"
    );
    assert!(manifest.contains(concat!("host = \"^", env!("CARGO_PKG_VERSION"), "\"")));
    assert!(!host.root().exists());
    for reserved in ["elements", "marketplace", "completion"] {
        host.refused(
            &["elements", "init", "ix-module", reserved],
            Outcome::Invalid,
            "element_name_invalid",
        );
    }
    assert_eq!(entries(&host.work()), ["sample-tool"]);
}

#[test]
#[trace("FR-148-AC-3", "FR-148-AC-4", "FR-013-AC-4")]
fn new_advises_a_tap_only_when_the_organization_is_not_configured() {
    let host = Host::new();
    let instruction = "ix elements tap add github.com/acme";
    let report = host.success(&["elements", "new", "api", "--org", "acme"]);
    assert!(report.contains(instruction), "{report}");
    assert_eq!(host.repositories.calls("gh").len(), 2);
    assert!(host.work().join("api-cookiecutter/hooks").is_dir());

    let created = host.success(&["elements", "new", "own", "--no-github"]);
    assert!(!created.contains("tap add"), "{created}");
    host.success(&["elements", "tap", "add", "github.com/acme"]);
    let configured = host.success(&["elements", "new", "web", "--org", "acme", "--no-git"]);
    assert!(!configured.contains("tap add"), "{configured}");
    assert!(!host.work().join("web-cookiecutter/.git").exists());
    assert_eq!(host.repositories.calls("gh").len(), 2);
}

#[test]
#[trace("FR-146-AC-4")]
fn marketplace_elements_are_denied_without_an_installed_module() {
    let host = Host::new();
    let arguments = ["elements", "init", "fixture/kit:worker", "app"];
    host.refused(&arguments, Outcome::Refused, "receipt_missing");
    fs::create_dir(host.root()).unwrap();
    host.refused(&arguments, Outcome::Refused, "receipt_missing");
    host.refused(
        &[&arguments[..], &["--project"]].concat(),
        Outcome::Refused,
        "receipt_missing",
    );
    host.refused(
        &["elements", "init", "ix-module", "app", "--project"],
        Outcome::Invalid,
        "invalid_invocation",
    );
    assert_eq!(entries(&host.work()), [""; 0]);
}

/// Commit the worker template and return the manifest of a module that pins it.
#[cfg(unix)]
fn kit(host: &Host, publisher: &str) -> String {
    let files = TEMPLATE.map(|(path, content)| (format!("templates/worker/{path}"), content));
    let files: Vec<_> = files
        .iter()
        .map(|(path, content)| (path.as_str(), *content))
        .collect();
    let revision = host.repositories.commit("vendor/templates", &files);
    // The declared revision stays selected when the default branch moves.
    host.repositories
        .commit("vendor/templates", &[("README.md", "moved")]);
    format!(
        r#"
        manifest_version = 1
        id = "{publisher}/kit"
        version = "1.0.0"
        [compatibility]
        host = "*"
        [[elements]]
        name = "worker"
        repository = "https://github.com/vendor/templates"
        revision = "{revision}"
        directory = "templates/worker"
        "#
    )
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install the module from a marketplace"
)]
#[trace("FR-146-AC-4")]
fn a_module_from_a_marketplace_supplies_its_element() {
    let host = Host::new();
    let catalog = host.repositories.path("catalog");
    fs::create_dir(&catalog).unwrap();
    package::publish_files(&catalog, &kit(&host, "agent-ix"), &[], &[]).unwrap();
    CatalogSources::new(host.root().join("marketplace"))
        .add(package::source(&catalog).unwrap())
        .unwrap();
    host.success(&["marketplace", "refresh"]);
    let init = ["elements", "init", "agent-ix/kit:worker", "My App"];
    let init = [&init[..], &["--no-git", "--org", "acme"]].concat();
    host.refused(&init, Outcome::Refused, "receipt_missing");

    let installed = approval::answer(
        host.command(&host.root(), &["install", "agent-ix/kit"]),
        "y",
    );
    assert!(installed.status.success(), "{installed:?}");
    host.success(&init);
    assert_eq!(
        fs::read_to_string(host.work().join("my-app/README.md")).unwrap(),
        "# My App by acme\n"
    );
}

#[cfg(unix)]
#[test]
#[trace("FR-146-AC-4", "FR-146-AC-1", "FR-133-AC-4")]
fn an_installed_module_supplies_its_element_until_trust_is_revoked() {
    let host = Host::new();
    let approve = |arguments: &[&str]| {
        let output = approval::answer(host.command(&host.root(), arguments), "y");
        assert!(output.status.success(), "{output:?}");
    };
    let module = host.repositories.path("kit");
    fs::create_dir(&module).unwrap();
    fs::write(module.join("ix-module.toml"), kit(&host, "fixture")).unwrap();
    let link = ["link", module.to_str().unwrap()];
    let init = |name, options: &[&'static str]| {
        let command = ["elements", "init", "fixture/kit:worker", name, "--no-git"];
        [&command[..], options].concat()
    };

    approve(&[&link[..], &["--inactive"]].concat());
    host.refused(&init("Early", &[]), Outcome::Refused, "module_inactive");
    approve(&link);
    host.refused(
        &init("Elsewhere", &["--project"]),
        Outcome::Refused,
        "receipt_missing",
    );
    assert_eq!(host.repositories.calls("cookiecutter").len(), 0);

    host.success(&init("My App", &["--org", "acme"]));
    host.repositories.disconnect();
    host.success(&init("Offline", &["--offline"]));
    assert_eq!(
        fs::read_to_string(host.work().join("my-app/README.md")).unwrap(),
        "# My App by acme\n"
    );
    let created = ["my-app", "offline"];
    assert_eq!(entries(&host.work()), created);

    approve(&["modules", "revoke", "--publisher", "fixture"]);
    host.refused(
        &init("Late", &["--offline"]),
        Outcome::Refused,
        "trust_denied",
    );
    assert_eq!(entries(&host.work()), created);
    assert_eq!(host.repositories.calls("cookiecutter").len(), 2);
}

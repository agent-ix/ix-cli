// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The workflows that build and publish a candidate, read as data. Nothing here starts them.

use std::collections::BTreeSet;
use std::error::Error;

use ix_trace_rs::trace;
use serde_json::{Value, json};

const WORKFLOW: &str = include_str!("../../../.github/workflows/release-native.yml");
const PUBLICATION: &str = include_str!("../../../.github/workflows/release.yml");

/// Every shell command of a job, with the line continuations and folds removed.
fn commands(job: &Value) -> Result<String, Box<dyn Error>> {
    let steps = job
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("no steps")?;
    let scripts: Vec<_> = steps
        .iter()
        .filter_map(|step| step.get("run").and_then(Value::as_str))
        .map(|script| {
            let words: Vec<_> = script
                .split_whitespace()
                .filter(|word| *word != "\\")
                .collect();
            words.join(" ")
        })
        .collect();
    Ok(scripts.join("\n"))
}

#[trace("FR-214-AC-12")]
#[test]
fn the_release_workflow_builds_every_platform_and_publishes_nothing() -> Result<(), Box<dyn Error>>
{
    let workflow: Value = yaml_serde::from_str(WORKFLOW)?;
    assert_eq!(
        workflow.get("on"),
        Some(&json!({"workflow_dispatch": null}))
    );
    assert_eq!(
        workflow.get("permissions"),
        Some(&json!({"contents": "read"}))
    );
    let jobs = workflow
        .get("jobs")
        .and_then(Value::as_object)
        .ok_or("no jobs")?;
    let names: BTreeSet<_> = jobs.keys().map(String::as_str).collect();
    assert_eq!(names, ["archive", "assemble", "catalog"].into());
    for (name, job) in jobs {
        for wider in ["permissions", "secrets", "uses", "environment"] {
            assert_eq!(job.get(wider), None, "{name} has {wider}");
        }
    }

    let archive = jobs.get("archive").ok_or("no archive job")?;
    let platforms = archive
        .pointer("/strategy/matrix/include")
        .and_then(Value::as_array)
        .ok_or("no platforms")?;
    let built: Vec<_> = platforms
        .iter()
        .filter_map(|platform| platform.get("target").and_then(Value::as_str))
        .collect();
    assert_eq!(built.len(), platforms.len());
    assert_eq!(built.len(), built.iter().collect::<BTreeSet<_>>().len());
    assert_eq!(
        built.iter().copied().collect::<BTreeSet<_>>(),
        ix_dist::targets().into_iter().collect()
    );
    // A runner of another platform would build another target under this name.
    assert!(commands(archive)?.contains(r#"= "${{ matrix.target }}""#));

    let tool = "cargo run --locked -p ix-dist --example ix-dist --";
    let native = commands(archive)?;
    for step in [
        "cargo build --locked --release -p ix",
        &format!("{tool} archive --dir dist/candidate"),
        &format!("{tool} install --dir dist/candidate --root dist/root"),
    ] {
        assert!(native.contains(step), "{step}\n{native}");
    }
    let assemble = jobs.get("assemble").ok_or("no assemble job")?;
    assert_eq!(assemble.get("needs"), Some(&json!("archive")));
    // Assembly resolves the previous release from its tag, which a shallow checkout lacks.
    assert_eq!(
        assemble.pointer("/steps/0/with/fetch-depth"),
        Some(&json!(0))
    );
    let packages = commands(assemble)?;
    let step = format!("{tool} assemble --dir dist/candidate --previous rust-v0.1.1");
    assert!(packages.contains(&step), "{packages}");

    let starter = commands(jobs.get("catalog").ok_or("no catalog job")?)?;
    for effect in ["publish", "gh ", "git ", "curl", "npm "] {
        assert!(!starter.contains(effect), "{effect}\n{starter}");
        assert!(!native.contains(effect), "{effect}\n{native}");
        assert!(!packages.contains(effect), "{effect}\n{packages}");
    }
    for credential in ["secrets.", "github.token", "GITHUB_TOKEN", "id-token"] {
        assert!(!WORKFLOW.contains(credential), "{credential}");
    }
    Ok(())
}

#[trace("FR-214-AC-16")]
#[test]
fn a_failed_copy_of_the_starter_set_stops_only_the_standard_downloads() -> Result<(), Box<dyn Error>>
{
    let workflow: Value = yaml_serde::from_str(WORKFLOW)?;
    let job = |name: &str| {
        workflow
            .pointer(&format!("/jobs/{name}"))
            .ok_or("no such job")
    };
    let (catalog, archive, assemble) = (job("catalog")?, job("archive")?, job("assemble")?);
    let native = commands(archive)?;
    let platforms = archive
        .pointer("/strategy/matrix/include")
        .and_then(Value::as_array)
        .ok_or("no platforms")?;

    // One copy of the starter set goes into the standard download of each platform.
    assert_eq!(archive.get("needs"), Some(&json!("catalog")));
    let starter = commands(catalog)?;
    let step = "cargo run --locked -p ix-dist --example ix-dist -- catalog --dir dist/catalog";
    assert!(starter.contains(step), "{starter}");
    // The upload would leave out hidden files of the specification modules.
    let upload = catalog
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|step| step.pointer("/with/name") == Some(&json!("catalog")));
    let hidden = upload.and_then(|step| step.pointer("/with/include-hidden-files"));
    assert_eq!(hidden, Some(&json!(true)));
    // A failed copy fails neither the run nor another job, and its last step has no output.
    let copy = |member: &str| catalog.get(member);
    assert_eq!(copy("continue-on-error"), Some(&json!(true)));
    let made = json!({"made": "${{ steps.made.outputs.made }}"});
    assert_eq!(copy("outputs"), Some(&made));
    let last = copy("steps")
        .and_then(Value::as_array)
        .and_then(|steps| steps.last());
    let last = last.ok_or("no steps")?;
    assert_eq!(last.get("id"), Some(&json!("made")));
    assert_eq!(last.get("if"), None);
    assert_eq!(archive.get("if"), Some(&json!("${{ !cancelled() }}")));
    assert_eq!(
        assemble.get("if"),
        Some(&json!(
            "${{ !cancelled() && needs.archive.result == 'success' }}"
        ))
    );
    let optimized = "cargo run --release --locked -p ix-dist --example ix-dist --";
    for step in [
        "archive --dir dist/standard --catalog dist/catalog",
        "install --dir dist/standard --root dist/standard-root",
    ] {
        assert!(native.contains(&format!("{optimized} {step}")), "{native}");
    }
    let without: Vec<_> = platforms
        .iter()
        .filter(|platform| platform.get("starter") != Some(&json!(true)))
        .filter_map(|platform| platform.get("target").and_then(Value::as_str))
        .collect();
    assert_eq!(without, ["x86_64-apple-darwin"]);
    let steps = archive.get("steps").and_then(Value::as_array);
    let conditional = steps
        .into_iter()
        .flatten()
        .filter(|step| {
            step.get("if")
                == Some(&json!(
                    "matrix.starter && needs.catalog.outputs.made == 'true'"
                ))
        })
        .count();
    assert_eq!(conditional, 3);
    Ok(())
}

#[trace("FR-214-AC-15")]
#[test]
fn the_npm_release_publishes_only_a_selected_candidate_of_main() -> Result<(), Box<dyn Error>> {
    let workflow: Value = yaml_serde::from_str(PUBLICATION)?;
    let triggers = workflow
        .get("on")
        .and_then(Value::as_object)
        .ok_or("no triggers")?;
    assert_eq!(triggers.keys().collect::<Vec<_>>(), ["workflow_dispatch"]);
    let input = |name: &str, member: &str| {
        let pointer = format!("/on/workflow_dispatch/inputs/{name}/{member}");
        workflow.pointer(&pointer)
    };
    assert_eq!(input("run", "required"), Some(&json!(true)));
    assert_eq!(input("approval", "required"), Some(&json!(true)));
    assert_eq!(input("publish", "default"), Some(&json!(false)));

    let jobs = workflow
        .get("jobs")
        .and_then(Value::as_object)
        .ok_or("no jobs")?;
    assert_eq!(jobs.keys().collect::<Vec<_>>(), ["npm"]);
    let job = jobs.get("npm").ok_or("no npm job")?;
    assert_eq!(
        job.get("if"),
        Some(&json!("github.ref == 'refs/heads/main'"))
    );
    assert_eq!(
        job.get("permissions"),
        Some(&json!({"contents": "read", "actions": "read", "id-token": "write"}))
    );
    for credential in ["secrets.", "NODE_AUTH_TOKEN", "registry-url:"] {
        assert!(!PUBLICATION.contains(credential), "{credential}");
    }

    let native: Value = yaml_serde::from_str(WORKFLOW)?;
    let name = native
        .get("name")
        .and_then(Value::as_str)
        .ok_or("no name")?;
    let steps = job
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("no steps")?;
    let using = |action: &str| {
        steps.iter().find(|step| {
            let uses = step.get("uses").and_then(Value::as_str);
            uses.is_some_and(|uses| uses.starts_with(action))
        })
    };
    let checkout = using("actions/checkout@").ok_or("no checkout")?;
    assert_eq!(
        checkout.pointer("/with/ref"),
        Some(&json!("${{ steps.candidate.outputs.revision }}"))
    );
    let download = using("actions/download-artifact@").ok_or("no download")?;
    assert_eq!(
        download.pointer("/with/run-id"),
        Some(&json!("${{ inputs.run }}"))
    );

    let scripts = commands(job)?;
    let tool = "cargo run --locked -p ix-dist --example ix-dist --";
    let order = [
        format!("grep -Fx '{name} / main / success'"),
        format!("{tool} assemble --dir dist/candidate --previous rust-v0.1.1 --approval"),
        format!("{tool} publish --dir dist/candidate --check"),
    ];
    let places: Vec<_> = order.iter().map(|step| scripts.find(step)).collect();
    assert!(places.iter().all(Option::is_some), "{scripts}");
    assert!(places.is_sorted(), "{scripts}");
    // An input reaches a script only through its environment.
    assert!(!scripts.contains("${{"), "{scripts}");

    // The last step alone uploads, and only when that is selected.
    let upload = steps.last().ok_or("no steps")?;
    assert_eq!(upload.get("if"), Some(&json!("inputs.publish")));
    assert_eq!(
        upload.get("run"),
        Some(&json!(format!("{tool} publish --dir dist/candidate")))
    );
    assert_eq!(scripts.matches(" publish --dir").count(), 2);
    for effect in [
        "npm publish",
        "dist-tag",
        "gh release",
        "git tag",
        "git push",
    ] {
        assert!(!scripts.contains(effect), "{effect}\n{scripts}");
    }
    Ok(())
}

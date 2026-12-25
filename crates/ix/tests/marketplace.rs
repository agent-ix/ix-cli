// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native marketplace discovery against synthetic publisher indexes.

#![allow(clippy::expect_used, clippy::indexing_slicing)]

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use ix_cli_kit::Outcome;
use ix_marketplace::INDEX_FILENAME;
use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::tempdir;

const HOST: &str = env!("CARGO_BIN_EXE_ix");
const INDEX: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/alpha.json");

fn ix(root: &Path, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Output {
    ix_with(root, "off", args)
}

/// Run the host with one setting for the official catalog.
fn ix_with(
    root: &Path,
    official: &str,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Output {
    Command::new(HOST)
        .env("IX_OFFICIAL_CATALOG", official)
        .args(["--diagnostics-format=json", "--config-root"])
        .arg(root)
        .args(args)
        .output()
        .expect("run native ix")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
}

fn result(output: &Output) -> Value {
    success(output);
    serde_json::from_slice(&output.stdout).expect("JSON result")
}

fn failure(output: &Output, outcome: Outcome, code: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(i32::from(outcome.code())),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"");
    let diagnostic: Value = serde_json::from_slice(&output.stderr).expect("JSON diagnostic");
    assert_eq!(diagnostic["kind"], code);
    diagnostic
}

fn add_local(root: &Path, index: &Path) {
    let args = [
        "marketplace",
        "add",
        "fixture",
        "--kind",
        "local",
        "--location",
    ];
    success(&ix(
        root,
        args.map(OsStr::new).into_iter().chain([
            index.as_os_str(),
            OsStr::new("--publisher"),
            OsStr::new("alpha"),
        ]),
    ));
}

fn add_private(root: &Path) {
    success(&ix(
        root,
        [
            "marketplace",
            "add",
            "private",
            "--kind",
            "private",
            "--location",
            "https://vendor.example.test/catalog.json",
            "--publisher",
            "alpha",
            "--credential-ref",
            "marketplace/authorization",
        ],
    ));
}

#[trace("FR-072-AC-4", "FR-072-AC-5")]
#[test]
fn marketplace_source_commands_preserve_user_root_and_credential_reference() {
    let selected = tempdir().expect("selected root");
    let separate = tempdir().expect("separate root");
    let root = selected.path();
    success(&ix(root, ["marketplace", "add", "Alpha/Shared.Catalog"]));
    add_private(root);
    let listed = result(&ix(root, ["marketplace", "list", "--json"]));
    assert_eq!(listed[0]["id"], "alpha-shared-catalog");
    assert_eq!(listed[0]["publisher"], "alpha");
    assert_eq!(
        listed[0]["location"]["endpoint"],
        "https://raw.githubusercontent.com/alpha/shared.catalog/HEAD/ix-index.json"
    );
    assert_eq!(
        listed[1]["location"]["credential"],
        "marketplace/authorization"
    );
    assert_eq!(
        result(&ix(separate.path(), ["marketplace", "list", "--json"])),
        serde_json::json!([])
    );
    let registry = root.join("marketplace/sources.json");
    let before = fs::read(&registry).expect("source registry");
    failure(
        &ix(root, ["marketplace", "add", "alpha/shared.catalog"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
    failure(
        &ix(root, ["marketplace", "add", "alpha/../another"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
    failure(
        &ix(
            root,
            [
                "marketplace",
                "add",
                "official",
                "--kind",
                "official",
                "--publisher",
                "alpha",
                "--location",
                "https://official.example.test/",
            ],
        ),
        Outcome::Invalid,
        "invalid_invocation",
    );
    assert_eq!(fs::read(registry).expect("unchanged registry"), before);
    let diagnostic = failure(
        &ix(root, ["marketplace", "refresh", "--source", "private"]),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert_eq!(diagnostic["subject"], "private");
    success(&ix(root, ["marketplace", "remove", "alpha-shared-catalog"]));
    let listed = result(&ix(root, ["marketplace", "list", "--json"]));
    assert_eq!(listed.as_array().expect("source list").len(), 1);
    assert_eq!(listed[0]["id"], "private");
}

#[trace("FR-073-AC-5", "FR-074-AC-3")]
#[test]
fn marketplace_search_routes_use_generated_indexes_and_respect_offline_mode() {
    let directory = tempdir().expect("publisher directory");
    let config = tempdir().expect("user root");
    let root = config.path();
    let input = directory.path().join("input.json");
    let neighbor = directory.path().join("agent-catalog.json");
    let index = directory.path().join(INDEX_FILENAME);
    fs::write(&input, INDEX).expect("author index");
    fs::write(&neighbor, b"agent catalog fixture").expect("neighbor catalog");
    success(&ix(
        root,
        [
            OsStr::new("marketplace"),
            OsStr::new("index"),
            input.as_os_str(),
            OsStr::new("--output-dir"),
            directory.path().as_os_str(),
        ],
    ));
    assert_eq!(
        fs::read(neighbor).expect("neighbor catalog"),
        b"agent catalog fixture"
    );
    add_local(root, &index);
    let missing = failure(
        &ix(root, ["search", "--offline"]),
        Outcome::Refused,
        "offline_catalog_cache_miss",
    );
    assert_eq!(missing["subject"], "fixture");
    let refreshed = result(&ix(
        root,
        ["marketplace", "refresh", "--source", "fixture", "--json"],
    ));
    assert_eq!(refreshed[0]["origin"], "fetched");
    add_private(root);
    let partial = ix(root, ["search", "meter", "--json"]);
    assert_eq!(
        partial.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    let rows: Value = serde_json::from_slice(&partial.stdout).expect("partial JSON result");
    let diagnostic: Value =
        serde_json::from_slice(&partial.stderr).expect("private source failure");
    assert_eq!(rows[0]["source"], "fixture");
    assert_eq!(diagnostic["kind"], "catalog_credential_unavailable");
    success(&ix(root, ["marketplace", "remove", "private"]));
    fs::remove_file(index).expect("remove only the fixture index");
    let direct = result(&ix(root, ["search", "meter", "--offline", "--json"]));
    let nested = result(&ix(
        root,
        ["marketplace", "search", "meter", "--offline", "--json"],
    ));
    for rows in [&direct, &nested] {
        assert_eq!(rows.as_array().expect("discovery rows").len(), 2);
        assert_eq!(rows[0]["name"], "meter");
        assert_eq!(rows[0]["publisher"], "alpha");
        assert_eq!(rows[0]["version"], "2.0.0");
        assert_eq!(rows[0]["origin"], "cached");
    }
    failure(
        &ix(root, ["search", "--offline", "--refresh"]),
        Outcome::Invalid,
        "offline_catalog_refresh",
    );
    failure(
        &ix(root, ["marketplace", "refresh", "--offline"]),
        Outcome::Invalid,
        "offline_catalog_refresh",
    );
    success(&ix(root, ["marketplace", "remove", "fixture"]));
    assert_eq!(
        result(&ix(root, ["search", "--offline", "--json"])),
        serde_json::json!([])
    );
}

#[trace("FR-186-AC-1", "FR-186-AC-3", "FR-186-AC-4")]
#[test]
fn an_unpublished_official_catalog_is_skipped_with_one_note() {
    let directory = tempdir().expect("publisher directory");
    let config = tempdir().expect("user root");
    let root = config.path();
    let index = directory.path().join(INDEX_FILENAME);
    fs::write(&index, INDEX).expect("fixture index");
    let ids = |setting| {
        let listed = result(&ix_with(root, setting, ["marketplace", "list", "--json"]));
        let sources = listed.as_array().expect("source list").clone();
        sources
            .iter()
            .map(|source| source["id"].as_str().expect("source ID").to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids("on"), ["official"]);
    assert_eq!(ids("off"), [] as [&str; 0]);
    add_local(root, &index);
    assert_eq!(ids("on"), ["official", "fixture"]);
    success(&ix(root, ["marketplace", "refresh"]));

    let search = ["search", "meter", "--offline", "--json"];
    let found = ix_with(root, "on", search);
    assert!(found.status.success(), "{found:?}");
    let rows: Value = serde_json::from_slice(&found.stdout).expect("JSON rows");
    assert_eq!(rows, result(&ix(root, search)));
    let note: Value = serde_json::from_slice(&found.stderr).expect("one note");
    assert_eq!(note["kind"], "catalog_source_skipped");
    assert_eq!(note["subject"], "official");

    failure(
        &ix_with(root, "on", ["search", "--source", "official", "--offline"]),
        Outcome::Refused,
        "offline_catalog_cache_miss",
    );
    failure(
        &ix_with(root, "no", ["marketplace", "list"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
}

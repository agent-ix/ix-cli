// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;

use ix_elements::{ElementErrorCode, ROOT_TAP, TapStore};
use ix_trace_rs::trace;

use super::tap;

const FILE: &str = "elements-taps.yaml";
const VENDOR: &str = "github.com/vendor";

#[test]
#[trace("FR-144-AC-1", "FR-012-AC-2")]
fn npm_files_and_missing_files_yield_the_root_and_ordered_taps() {
    let root = tempfile::tempdir().unwrap();
    let store = TapStore::new(&root.path().join("absent"));
    assert_eq!(store.list().unwrap(), [ROOT_TAP]);
    assert!(!root.path().join("absent").exists());

    let store = TapStore::new(root.path());
    for (content, expected) in [
        ("", vec![ROOT_TAP]),
        ("taps:\n", vec![ROOT_TAP]),
        ("other: 1\n", vec![ROOT_TAP]),
        (
            "taps:\n  - github.com/vendor\n  - github.com/vendor\n",
            vec![ROOT_TAP, VENDOR],
        ),
        (
            "taps:\n  - github.com/vendor\n  - github.com/agent-ix\n  - github.com/a/b.c\n",
            vec![VENDOR, ROOT_TAP, "github.com/a/b.c"],
        ),
    ] {
        fs::write(root.path().join(FILE), content).unwrap();
        assert_eq!(store.list().unwrap(), expected, "{content}");
        let sources = store.sources().unwrap();
        let sources: Vec<_> = sources.iter().map(ToString::to_string).collect();
        assert_eq!(sources, expected);
        assert_eq!(fs::read_to_string(root.path().join(FILE)).unwrap(), content);
    }
}

#[test]
#[trace("FR-144-AC-2", "FR-012-AC-1", "FR-012-AC-3")]
fn additions_keep_the_npm_document_and_repeats_change_nothing() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("ix");
    let store = TapStore::new(&directory);
    assert!(store.add(&tap(VENDOR)).unwrap());
    let path = directory.join(FILE);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "taps:\n- github.com/agent-ix\n- github.com/vendor\n"
    );

    let document = "# operator note\nkeep: {nested: true}\ntaps: [github.com/agent-ix]\n";
    fs::write(&path, document).unwrap();
    assert!(!store.add(&tap(ROOT_TAP)).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), document);
    assert!(store.add(&tap("github.com/vendor/one")).unwrap());
    let written: serde_json::Value =
        yaml_serde::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written["keep"]["nested"], true);
    assert_eq!(written["taps"][1], "github.com/vendor/one");
}

#[test]
#[trace("FR-144-AC-3", "FR-012-AC-5", "FR-012-AC-7")]
fn malformed_taps_and_root_removal_are_refused() {
    for text in [
        "",
        "vendor",
        "github.com/",
        "github.com/a/b/c",
        "github.com/a/",
        "github.com/..",
        "github.com/a/..",
        "github.com/./b",
        "github.com/a b",
        "github.com/a?b",
        "https://github.com/a",
        "gitlab.com/a",
        "github.com.example/a",
    ] {
        let error = text.parse::<ix_elements::ElementTap>().unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::TapInvalid, "{text}");
    }

    let root = tempfile::tempdir().unwrap();
    let store = TapStore::new(root.path());
    store.add(&tap(VENDOR)).unwrap();
    let before = fs::read(root.path().join(FILE)).unwrap();
    let error = store.remove(ROOT_TAP).unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::TapProtected);
    assert_eq!(
        error.to_string(),
        "Cannot remove the root tap 'github.com/agent-ix'."
    );
    assert_eq!(fs::read(root.path().join(FILE)).unwrap(), before);
}

#[test]
#[trace("FR-144-AC-4", "FR-012-AC-4")]
fn invalid_entries_can_be_removed_and_invalid_documents_are_kept() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(FILE);
    let store = TapStore::new(root.path());
    fs::write(&path, "taps: [github.com/agent-ix, not a tap, not a tap]\n").unwrap();
    assert_eq!(store.list().unwrap(), [ROOT_TAP, "not a tap"]);
    let error = store.sources().unwrap_err();
    assert_eq!(error.code(), ElementErrorCode::TapInvalid);
    assert_eq!(error.context()["tap"], "not a tap");
    assert!(store.remove("not a tap").unwrap());
    assert!(!store.remove("not a tap").unwrap());
    assert_eq!(store.list().unwrap(), [ROOT_TAP]);

    let oversized = format!("taps: []\n# {}\n", "x".repeat(1024 * 1024));
    for content in [
        "taps: github.com/a\n",
        "taps: [1]\n",
        "- github.com/a\n",
        "taps: [\n",
        &oversized,
    ] {
        fs::write(&path, content).unwrap();
        for result in [
            store.list().map(|_| ()),
            store.add(&tap(VENDOR)).map(|_| ()),
            store.remove(VENDOR).map(|_| ()),
        ] {
            assert_eq!(result.unwrap_err().code(), ElementErrorCode::TapsInvalid);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
}

#[test]
#[trace("FR-144-AC-5")]
fn concurrent_additions_all_survive() {
    let root = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for number in 0..8 {
            let store = TapStore::new(root.path());
            scope.spawn(move || {
                store
                    .add(&tap(&format!("github.com/vendor-{number}")))
                    .unwrap()
            });
        }
    });
    let mut taps = TapStore::new(root.path()).list().unwrap();
    taps.sort();
    let expected: Vec<_> = std::iter::once(ROOT_TAP.to_owned())
        .chain((0..8).map(|number| format!("github.com/vendor-{number}")))
        .collect();
    assert_eq!(taps, expected);
}

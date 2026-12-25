// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ix_elements::{
    ElementCache, ElementDiscovery, ElementError, ElementErrorCode, RepositoryListing,
};
use ix_marketplace::SearchMode::{CacheFirst, Offline, Refresh};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::{elements, tap};

const ROOT: &str = "github.com/agent-ix";
const ROOT_CACHE: &str = "elements/github_com_agent-ix.json";
const HOUR: u64 = 3600;

/// Repositories by owner. Other owners fail, as an unreachable GitHub does.
#[derive(Default)]
struct Owners {
    repositories: BTreeMap<&'static str, Vec<&'static str>>,
    requests: RefCell<Vec<String>>,
}

impl Owners {
    fn new<const N: usize>(repositories: [(&'static str, Vec<&'static str>); N]) -> Self {
        Self {
            repositories: repositories.into(),
            requests: RefCell::default(),
        }
    }
}

impl ElementDiscovery for Owners {
    fn repositories(&self, owner: &str) -> Result<Vec<RepositoryListing>, ElementError> {
        self.requests.borrow_mut().push(owner.to_owned());
        self.repositories
            .get(owner)
            .map(|names| {
                names
                    .iter()
                    .map(|name| RepositoryListing {
                        name: (*name).to_owned(),
                        description: format!("{name} description"),
                    })
                    .collect()
            })
            .ok_or_else(|| {
                "unsupported"
                    .parse::<ix_elements::ElementTap>()
                    .unwrap_err()
            })
    }
}

fn npm_record(tap: &str, repository: &str, element_type: &str, cached_at: u64) -> Value {
    json!({"cachedAt": cached_at * 1000, "elements": [{
        "type": element_type,
        "name": repository.rsplit('/').next().unwrap(),
        "description": "From npm",
        "repoUrl": format!("https://github.com/{repository}"),
        "tap": tap,
    }]})
}

fn seed(cache: &Path, record: &Value) {
    fs::create_dir_all(cache.join("elements")).unwrap();
    fs::write(cache.join(ROOT_CACHE), record.to_string()).unwrap();
}

#[test]
#[trace("FR-145-AC-2", "FR-010-AC-3")]
fn npm_records_are_shared_until_they_expire() {
    let root = tempfile::tempdir().unwrap();
    let cache = ElementCache::new(root.path());
    let github = Owners::new([("agent-ix", vec!["service-cookiecutter", "tool"])]);
    let now = 10 * HOUR;
    let types = |mode, now| -> Vec<String> {
        elements(&cache, &github, mode, now)
            .list(&tap(ROOT))
            .unwrap()
            .iter()
            .map(|entry| entry.element_type().to_owned())
            .collect()
    };

    seed(
        root.path(),
        &npm_record(ROOT, "agent-ix/old-cookiecutter", "old", now),
    );
    assert_eq!(types(CacheFirst, now + HOUR), ["old"]);
    assert_eq!(*github.requests.borrow(), [""; 0]);
    assert_eq!(types(Offline, now + 100 * HOUR), ["old"]);
    assert_eq!(*github.requests.borrow(), [""; 0]);

    assert_eq!(types(CacheFirst, now + HOUR + 1), ["service", "tool"]);
    assert_eq!(github.requests.borrow().len(), 1);
    let written: Value =
        serde_json::from_slice(&fs::read(root.path().join(ROOT_CACHE)).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"cachedAt": (now + HOUR + 1) * 1000, "elements": [
            {
                "type": "service", "name": "service-cookiecutter",
                "description": "service-cookiecutter description",
                "repoUrl": "https://github.com/agent-ix/service-cookiecutter", "tap": ROOT,
            },
            {
                "type": "tool", "name": "tool", "description": "tool description",
                "repoUrl": "https://github.com/agent-ix/tool", "tap": ROOT,
            },
        ]})
    );
    assert_eq!(types(Refresh, now + HOUR + 1), ["service", "tool"]);
    assert_eq!(github.requests.borrow().len(), 2);

    let unreachable = Owners::default();
    let later = now + 100 * HOUR;
    assert!(
        elements(&cache, &unreachable, CacheFirst, later)
            .list(&tap(ROOT))
            .is_err()
    );
    assert_eq!(types(Offline, later), ["service", "tool"]);

    cache.invalidate("github.com/other").unwrap();
    assert!(root.path().join(ROOT_CACHE).exists());
    cache.invalidate(ROOT).unwrap();
    assert!(!root.path().join(ROOT_CACHE).exists());
}

#[test]
#[trace("FR-145-AC-3")]
fn records_for_other_sources_are_not_used() {
    let root = tempfile::tempdir().unwrap();
    let cache = ElementCache::new(root.path());
    let github = Owners::default();
    let foreign_url = {
        let mut record = npm_record(ROOT, "agent-ix/tool", "tool", 1);
        record["elements"][0]["repoUrl"] = json!("https://github.com/other/tool");
        record
    };
    for record in [
        npm_record("github.com/agent/ix", "agent-ix/tool", "tool", 1),
        npm_record(ROOT, "agent-ix/tool", "service", 1),
        npm_record(ROOT, "agent-ix/..", "..", 1),
        foreign_url,
        json!({"cachedAt": 1000}),
        json!([]),
    ] {
        seed(root.path(), &record);
        let error = elements(&cache, &github, Offline, 1)
            .list(&tap(ROOT))
            .unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::OfflineMissing, "{record}");
    }
    assert_eq!(*github.requests.borrow(), [""; 0]);
}

#[test]
#[trace("FR-145-AC-1", "FR-146-AC-2", "FR-011-AC-1")]
fn taps_supply_types_in_order_and_an_unread_tap_stops_the_selection() {
    let root = tempfile::tempdir().unwrap();
    let cache = ElementCache::new(root.path());
    let github = Owners::new([
        ("agent-ix", vec!["service-cookiecutter"]),
        ("vendor", vec!["service-cookiecutter", "extra-cookiecutter"]),
    ]);
    let discovery = elements(&cache, &github, CacheFirst, 1);
    let single = tap("github.com/solo/only-cookiecutter");
    assert_eq!(discovery.list(&single).unwrap()[0].element_type(), "only");
    assert_eq!(*github.requests.borrow(), [""; 0]);

    let taps = [tap(ROOT), tap("github.com/vendor"), single];
    let service = discovery.find(&taps, "service").unwrap();
    assert_eq!(
        service.repository(),
        "https://github.com/agent-ix/service-cookiecutter"
    );
    let extra = discovery.find(&taps, "extra").unwrap();
    assert_eq!(
        extra.repository(),
        "https://github.com/vendor/extra-cookiecutter"
    );
    let unknown = discovery.find(&taps, "missing").unwrap_err();
    assert_eq!(unknown.code(), ElementErrorCode::ElementUnknown);

    let unread = [tap("github.com/unreachable"), tap("github.com/vendor")];
    assert!(discovery.find(&unread, "extra").is_err());
}

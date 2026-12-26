// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Offline availability across rejected refreshes (FR-145).

use std::error::Error;
use std::fs;
use std::time::Duration;

use ix_elements::{
    ElementCache, ElementDiscovery, ElementError, ElementErrorCode, ElementTap, RepositoryListing,
    TapElements,
};
use ix_marketplace::SearchMode;
use ix_trace_rs::trace;

struct Catalog(String);

impl ElementDiscovery for Catalog {
    fn repositories(&self, _: &str) -> Result<Vec<RepositoryListing>, ElementError> {
        Ok(vec![RepositoryListing {
            name: "service-cookiecutter".to_owned(),
            description: self.0.clone(),
        }])
    }
}

#[test]
#[trace("FR-145-AC-2", "FR-145-AC-3")]
fn an_oversized_refresh_keeps_the_last_readable_record() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let cache = ElementCache::new(root.path());
    let tap: ElementTap = "github.com/agent-ix".parse()?;
    let file = root.path().join("elements/github_com_agent-ix.json");
    let fetch = |description: String| {
        TapElements::new(
            &cache,
            &Catalog(description),
            SearchMode::Refresh,
            Duration::ZERO,
        )
        .list(&tap)
    };
    fetch(String::new())?;
    let space = 1_048_576 - fs::read(&file)?.len();
    // One escaped newline takes two bytes on the wire and one in memory.
    let accepted = fetch("a".repeat(space))?;
    let snapshot = fs::read(&file)?;
    assert_eq!(snapshot.len(), 1_048_576);
    let too_big = format!("{}\n", "a".repeat(space - 1));
    let Err(failure) = fetch(too_big) else {
        return Err("published an unreadable cache record".into());
    };
    assert_eq!(failure.code(), ElementErrorCode::StorageFailed);
    assert_eq!(fs::read(&file)?, snapshot);
    let offline = TapElements::new(
        &cache,
        &Catalog("wrong".into()),
        SearchMode::Offline,
        Duration::from_secs(86400),
    )
    .list(&tap)?;
    assert_eq!(offline, accepted);
    Ok(())
}

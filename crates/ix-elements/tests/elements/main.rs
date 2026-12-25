// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Element sources and scaffolding against local origins and inert tools.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    unreachable_pub
)]

mod builtin;
mod contributions;
mod discovery;
#[path = "../support/repositories.rs"]
mod repositories;
mod scaffolding;
mod taps;
mod templates;

use std::path::PathBuf;
use std::time::Duration;

use ix_elements::{
    ElementCache, ElementDiscovery, ElementEntry, ElementError, ElementTap, Project,
    RepositoryListing, RepositorySteps, TapElements, Template, TemplateAccess, TemplateStore,
    Tools,
};
use ix_marketplace::SearchMode;

use repositories::Repositories;

const TOOLS: &str = "element-tools";

/// Local origins with an IX cache root and one output directory.
struct Fixture {
    repositories: Repositories,
}

impl Fixture {
    fn new() -> Self {
        Self {
            repositories: Repositories::new(TOOLS),
        }
    }

    fn tools(&self) -> Tools {
        self.repositories
            .environment()
            .iter()
            .fold(Tools::new(), |tools, (name, value)| {
                tools.with_environment(*name, value)
            })
    }

    fn output(&self) -> PathBuf {
        self.repositories.path("output")
    }

    fn cache(&self) -> PathBuf {
        self.repositories.path("cache")
    }

    fn project(&self, name: &str, steps: RepositorySteps) -> Project {
        Project {
            name: name.parse().unwrap(),
            organization: "fixture-org".parse().unwrap(),
            output: self.output(),
            steps,
        }
    }

    /// Checks out a tap element as `ix elements init` does.
    fn template(&self, repository: &str, access: TemplateAccess) -> Result<Template, ElementError> {
        let tools = self.tools();
        let store = TemplateStore::new(&self.cache(), &tools);
        let element = element(repository);
        let pinned = store.pin(&element, access)?;
        Ok(Template::Repository {
            element_type: element.element_type().to_owned(),
            checkout: store.checkout(&pinned, access)?,
        })
    }
}

/// The element supplied by a single-repository tap.
fn element(repository: &str) -> ElementEntry {
    let (_, name) = repository.split_once('/').unwrap();
    ElementEntry::try_new(
        &tap(&format!("github.com/{repository}")),
        RepositoryListing {
            name: name.to_owned(),
            description: String::new(),
        },
    )
    .unwrap()
}

fn tap(text: &str) -> ElementTap {
    text.parse().unwrap()
}

/// Discovers through one synthetic GitHub at a fixed time.
fn elements<'a>(
    cache: &'a ElementCache,
    github: &'a dyn ElementDiscovery,
    mode: SearchMode,
    now: u64,
) -> TapElements<'a> {
    TapElements::new(cache, github, mode, Duration::from_secs(now))
}

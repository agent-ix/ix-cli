// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Acquisition of the pinned connector chart.

use ix_discovery::ChartPackages;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::ProfileAuthority;
use crate::{Authority as _, ChartOrigin, ErrorCode};

#[path = "../tests/support/charts.rs"]
mod charts;

use charts::{Published, approve, profile};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
#[trace("FR-182-AC-2")]
fn the_pinned_connector_is_local_only_while_its_bytes_match() -> TestResult {
    let root = TempDir::new()?;
    let store = || ChartPackages::new(root.path().join("charts"));
    let authority = ProfileAuthority::new(root.path(), store());
    let connector = Published::new("cloudflared", "0.12.0", "service", None)?;
    let routes = ["docs.example.dev dev apps docs"];
    approve(root.path(), &profile(&connector.pin, &routes)?, 0o600)?;

    let chart = authority.connector_chart()?;
    assert_eq!(chart.chart, "cloudflared-0.12.0");
    assert_eq!(chart.origin, ChartOrigin::Registry);
    let offline = authority.connector_package(None, &connector.pin);
    assert!(offline.is_err());

    let path = authority.connector_package(Some(&connector), &connector.pin)?;
    assert!(path.is_absolute() && path.is_file());
    assert_eq!(
        authority.connector_chart()?.origin,
        ChartOrigin::Local(path.clone())
    );

    std::fs::write(&path, "altered")?;
    assert_eq!(authority.connector_chart()?.origin, ChartOrigin::Registry);
    authority.connector_package(Some(&connector), &connector.pin)?;
    assert_eq!(
        authority.connector_chart()?.origin,
        ChartOrigin::Local(path)
    );

    // A registry that serves other content for the pin is refused.
    let other = Published::new("cloudflared", "0.13.0", "service", None)?;
    let refused = authority.connector_package(Some(&connector), &other.pin);
    assert_eq!(
        refused.err().map(|error| error.code()),
        Some(ErrorCode::Unadmitted)
    );
    Ok(())
}

#[test]
#[trace("FR-182-AC-2")]
fn a_connector_that_declares_another_identity_is_refused() -> TestResult {
    for declared in [("other", "0.12.0"), ("cloudflared", "0.11.0")] {
        let root = TempDir::new()?;
        let store = ChartPackages::new(root.path().join("charts"));
        let authority = ProfileAuthority::new(root.path(), store);
        let connector = Published::declaring("cloudflared", "0.12.0", declared, "service", None)?;
        let routes = ["docs.example.dev dev apps docs"];
        approve(root.path(), &profile(&connector.pin, &routes)?, 0o600)?;
        let fetched = authority.connector_package(Some(&connector), &connector.pin);
        assert_eq!(
            fetched.err().map(|error| error.code()),
            Some(ErrorCode::Unadmitted),
            "{declared:?}"
        );
        // The stored bytes match the pin, and the declared identity still differs.
        assert_eq!(
            authority.connector_chart().err().map(|error| error.code()),
            Some(ErrorCode::Unadmitted),
            "{declared:?}"
        );
    }
    Ok(())
}

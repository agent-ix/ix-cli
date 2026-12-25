// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Admissions of the operator's routing profile on the synthetic cluster.

#![cfg(unix)]

#[path = "support/charts.rs"]
mod charts;
mod support;
#[path = "support/world.rs"]
mod world;

use std::path::PathBuf;

use charts::{Published, approve, profile};
use ix_discovery::{ChartPackages, Namespace};
use ix_trace_rs::trace;
use ix_tunnel::{
    Authority as _, ConnectorOutcome, ErrorCode, ExposeOutcome, Hostname, InstalledRelease,
    ProfileAuthority, Route,
};
use serde_json::{Value, json};
use support::{APP_CHART, Release, TestResult};
use world::{ReleaseKeys, World, credentials, selector};

const DOCS: &str = "docs.example.dev dev apps docs";
const PORTAL: &str = "portal-web.example.dev dev apps portal web";

/// A cluster with the production authority and an acquired connector chart.
struct Site {
    world: World,
    connector: Published,
}

impl Site {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let site = Self {
            world: World::new()?,
            connector: Published::new("cloudflared", "0.12.0", "service", None)?,
        };
        site.connector.save(&site.store())?;
        Ok(site)
    }

    fn store(&self) -> ChartPackages {
        ChartPackages::new(self.world.root.path().join("charts"))
    }

    fn authority(&self) -> ProfileAuthority {
        ProfileAuthority::new(&self.world.user_root(), self.store())
    }

    fn approve(&self, routes: &[&str]) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let text = profile(&self.connector.pin, routes)?;
        Ok(approve(&self.world.user_root(), &text, 0o600)?)
    }

    /// Run one operation with the production authority as a fresh invocation.
    fn run<T>(
        &self,
        operation: impl FnOnce(
            &ix_tunnel::Tunnel<'_, support::Fixture, ProfileAuthority>,
            &ReleaseKeys,
        ) -> Result<T, ix_tunnel::Error>,
    ) -> Result<Result<T, ix_tunnel::Error>, Box<dyn std::error::Error>> {
        self.world
            .run_as(&self.world.cluster, &self.authority(), operation)
    }

    fn host(&self, release: &str) -> Vec<String> {
        self.world.cluster.hosts("apps", release, release)
    }
}

fn code<T>(result: &Result<T, ix_tunnel::Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(ix_tunnel::Error::code)
}

fn installed(chart: &str) -> Result<InstalledRelease, Box<dyn std::error::Error>> {
    Ok(InstalledRelease {
        name: ix_deploy::ReleaseName::try_new("docs")?,
        namespace: Namespace::try_new("apps")?,
        chart: chart.to_owned(),
        revision: 1,
        status: "deployed".to_owned(),
        failed: None,
    })
}

#[test]
#[trace("FR-183-AC-1", "FR-123-AC-4")]
fn an_unusable_profile_admits_nothing_and_names_its_path() -> TestResult {
    let site = Site::new()?;
    site.world
        .cluster
        .install("apps", "docs", Release::service());
    Published::new("ix-app", "1.2.3", "service", None)?.save(&site.store())?;
    let refused = |text: &str| -> TestResult {
        for result in [
            code(&site.run(|tunnel, _| tunnel.up(&credentials()))?),
            code(&site.run(|tunnel, _| tunnel.expose(&selector("docs"), None))?),
        ] {
            assert_eq!(result, Some(ErrorCode::Unadmitted), "{text}");
        }
        let message = site
            .authority()
            .connector_chart()
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(message.contains("tunnel/routing-profile.yaml"), "{message}");
        assert_eq!(
            site.world.cluster.write_lines(),
            [] as [String; 0],
            "{text}"
        );
        assert_eq!(site.world.state()?, Value::Null, "{text}");
        Ok(())
    };
    refused("no profile")?;

    let valid: Value = serde_json::from_str(&profile(&site.connector.pin, &[DOCS])?)?;
    let route = json!({
        "host": "docs.example.dev", "cluster": "dev", "namespace": "apps", "release": "docs",
    });
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/connector/repository", json!("charts/other")),
        ("/connector/token", json!("x")),
        ("/edge/hosts", json!("wildcard")),
        ("/edge/host_header", json!("rewritten")),
        ("/edge", Value::Null),
        ("/routes", json!([])),
        ("/routes", json!([route, route])),
        ("/routes/0/host", json!("*.example.dev")),
        ("/routes/0/path", json!("/admin")),
        ("/comment", json!("x")),
    ] {
        let mut changed = valid.clone();
        let (parent, field) = pointer.rsplit_once('/').ok_or("no pointer")?;
        changed
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .ok_or("no section")?
            .insert(field.to_owned(), value);
        approve(&site.world.user_root(), &changed.to_string(), 0o600)?;
        refused(&format!("{pointer}: {changed}"))?;
    }
    approve(&site.world.user_root(), "version: [", 0o600)?;
    refused("malformed")?;
    let path = approve(&site.world.user_root(), &valid.to_string(), 0o640)?;
    refused("group-readable")?;
    let target = site.world.root.path().join("elsewhere.yaml");
    std::fs::rename(&path, &target)?;
    std::os::unix::fs::symlink(&target, &path)?;
    refused("a link")?;

    std::fs::remove_file(&path)?;
    site.approve(&[DOCS])?;
    assert!(site.authority().connector_chart().is_ok());
    Ok(())
}

#[test]
#[trace("FR-183-AC-3")]
fn only_the_exact_approved_route_is_admitted() -> TestResult {
    let site = Site::new()?;
    site.approve(&[DOCS, PORTAL])?;
    let authority = site.authority();
    site.run(|_, keys| {
        let route =
            |namespace, release, entry: Option<&str>, host| -> Result<_, ix_tunnel::Error> {
                Ok(Route {
                    key: keys.key(namespace, release),
                    entry: entry.map(str::to_owned),
                    host: Hostname::try_new(host)?,
                })
            };
        let docs = route("apps", "docs", None, "docs.example.dev")?;
        let admission = authority.admit_route(&docs)?;
        assert_eq!(admission.route, docs);
        authority.admit_route(&route(
            "apps",
            "portal",
            Some("web"),
            "portal-web.example.dev",
        )?)?;
        for other in [
            route("apps", "docs", None, "other.example.dev")?,
            route("apps", "docs", None, "portal-web.example.dev")?,
            route("staging", "docs", None, "docs.example.dev")?,
            route("apps", "blog", None, "docs.example.dev")?,
            route("apps", "docs", Some("web"), "docs.example.dev")?,
            route("apps", "portal", Some("api"), "portal-web.example.dev")?,
            route("apps", "portal", None, "portal-web.example.dev")?,
        ] {
            assert_eq!(
                code(&authority.admit_route(&other)),
                Some(ErrorCode::Unadmitted),
                "{other:?}"
            );
        }
        Ok(())
    })??;

    // The same names on another cluster are another route.
    let other = support::Fixture::new("other");
    let refused = site.world.run_as(&other, &authority, |_, keys| {
        authority.admit_route(&Route {
            key: keys.key("apps", "docs"),
            entry: None,
            host: Hostname::try_new("docs.example.dev")?,
        })
    })?;
    assert_eq!(code(&refused), Some(ErrorCode::Unadmitted));

    let revision = || {
        site.run(|_, keys| {
            Ok(authority
                .admit_route(&Route {
                    key: keys.key("apps", "docs"),
                    entry: None,
                    host: Hostname::try_new("docs.example.dev")?,
                })?
                .profile_revision)
        })
    };
    let first = revision()??;
    assert_eq!(revision()??, first);
    site.approve(&[DOCS])?;
    assert_ne!(revision()??, first);

    // The controller asks before it writes the route.
    site.world
        .cluster
        .install("apps", "blog", Release::service());
    Published::new("ix-app", "1.2.3", "service", None)?.save(&site.store())?;
    let exposed = site.run(|tunnel, _| tunnel.expose(&selector("blog"), None))?;
    assert_eq!(code(&exposed), Some(ErrorCode::Unadmitted));
    assert_eq!(site.world.route_writes(), [] as [Value; 0]);
    assert_eq!(site.host("blog"), ["blog.dev.ix"]);
    Ok(())
}

#[test]
#[trace("FR-183-AC-4")]
fn an_installed_chart_needs_one_verified_package() -> TestResult {
    let site = Site::new()?;
    let store = site.store();
    let admitted = |chart: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(site.authority().installed_chart(&installed(chart)?))
    };
    assert_eq!(code(&admitted(APP_CHART)?), Some(ErrorCode::Unadmitted));

    let service = Published::new("ix-app", "1.2.3", "service", None)?.save(&store)?;
    let chart = admitted(APP_CHART)??;
    assert_eq!(chart.path, service.package);
    assert_eq!((chart.chart.as_str(), chart.entry), (APP_CHART, None));
    assert_eq!(
        code(&admitted("ix-app-1.2.4")?),
        Some(ErrorCode::Unadmitted)
    );

    Published::new("suite", "2.0.0", "app", Some("web"))?.save(&store)?;
    assert_eq!(admitted("suite-2.0.0")??.entry.as_deref(), Some("web"));
    Published::new("bare", "2.0.0", "app", None)?.save(&store)?;
    assert_eq!(code(&admitted("bare-2.0.0")?), Some(ErrorCode::Unadmitted));
    Published::declaring("alias", "1.0.0", ("other", "1.0.0"), "service", None)?.save(&store)?;
    assert_eq!(code(&admitted("alias-1.0.0")?), Some(ErrorCode::Unadmitted));

    // The version was published again with other content.
    Published::new("suite", "2.0.0", "app", Some("api"))?.save(&store)?;
    assert_eq!(code(&admitted("suite-2.0.0")?), Some(ErrorCode::Unadmitted));

    std::fs::write(&service.package, "altered")?;
    assert_eq!(code(&admitted(APP_CHART)?), Some(ErrorCode::Unadmitted));
    Ok(())
}

#[test]
#[trace("FR-183-AC-4")]
fn a_source_build_with_the_published_version_keeps_its_route() -> TestResult {
    let site = Site::new()?;
    let cluster = &site.world.cluster;
    cluster.install("apps", "docs", Release::service());
    Published::new("ix-app", "1.2.3", "service", None)?.save(&site.store())?;
    site.approve(&[DOCS])?;
    let refused = |result: Option<ErrorCode>| {
        assert_eq!(result, Some(ErrorCode::Unadmitted));
        assert_eq!(cluster.write_lines(), [] as [String; 0]);
    };

    cluster.built_from_source.set(true);
    refused(code(
        &site.run(|tunnel, _| tunnel.expose(&selector("docs"), None))?,
    ));
    assert_eq!(site.host("docs"), ["docs.dev.ix"]);

    cluster.built_from_source.set(false);
    site.run(|tunnel, _| tunnel.expose(&selector("docs"), None))??;
    let exposed = site.host("docs");
    cluster.reset_calls();
    cluster.built_from_source.set(true);
    refused(code(
        &site.run(|tunnel, _| tunnel.unexpose(&selector("docs")))?,
    ));
    assert_eq!(site.host("docs"), exposed);
    Ok(())
}

#[test]
#[trace("FR-183-AC-5", "FR-123-AC-7")]
fn an_approved_site_starts_exposes_and_withdraws() -> TestResult {
    let site = Site::new()?;
    let cluster = &site.world.cluster;
    cluster.install("apps", "docs", Release::service());
    Published::new("ix-app", "1.2.3", "service", None)?.save(&site.store())?;
    let profile = site.approve(&[DOCS, "shop.example.dev other apps shop"])?;

    let exposed = site.run(|tunnel, _| tunnel.expose(&selector("docs"), None))??;
    assert_eq!(exposed.outcome, ExposeOutcome::Applied);
    let report = site.run(|tunnel, _| tunnel.up(&credentials()))??;
    assert_eq!(report.connector, ConnectorOutcome::Reconciled);
    assert!(!report.is_incomplete());
    let hosts = |expected: Value| {
        let values = cluster
            .release("platform", "cloudflared")
            .map(|release| release.values)
            .unwrap_or_default();
        assert_eq!(values.pointer("/routing/hosts"), Some(&expected));
    };
    hosts(json!(["docs.example.dev"]));

    site.approve(&["blog.example.dev dev apps blog", DOCS])?;
    let report = site.run(|tunnel, _| tunnel.up(&credentials()))??;
    assert_eq!(report.connector, ConnectorOutcome::Reconciled);
    hosts(json!(["blog.example.dev", "docs.example.dev"]));

    // A profile without a route for this cluster starts nothing.
    site.approve(&["shop.example.dev other apps shop"])?;
    cluster.reset_calls();
    let refused = site.run(|tunnel, _| tunnel.up(&credentials()))?;
    assert_eq!(code(&refused), Some(ErrorCode::Unadmitted));
    assert_eq!(cluster.write_lines(), [] as [String; 0]);

    std::fs::remove_file(profile)?;
    site.run(|tunnel, _| tunnel.unexpose(&selector("docs")))??;
    assert_eq!(site.host("docs"), ["docs.dev.ix"]);
    Ok(())
}

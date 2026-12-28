// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exposure planning, admission, uncertain outcomes and legacy binding.

#![cfg(unix)]
#![allow(clippy::panic, reason = "a failed fixture step fails the test")]

mod support;
#[path = "support/world.rs"]
mod world;

use std::os::unix::fs::PermissionsExt as _;

use ix_config::{ConfigStore, LOCAL, LocalIngress};
use ix_trace_rs::trace;
use ix_tunnel::{Classification, ErrorCode, ExposeOutcome, Hostname, RowOutcome, TunnelDomain};
use serde_json::{Value, json};
use support::{
    ChartRender, Fixture, HelmFault, ReadFault, Release, TestResult, foreign_ingress, seal,
};
use world::{World, in_namespace, legacy, outcome, selector};

const APPS: &str = "apps";

fn code<T>(result: &Result<T, ix_tunnel::Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(ix_tunnel::Error::code)
}

fn host(name: &str) -> RowOutcome {
    RowOutcome::Healthy(Hostname::try_new(name).unwrap_or_else(|error| panic!("{error}")))
}

#[test]
#[trace("FR-127-AC-1", "FR-127-AC-2")]
fn a_service_gets_exactly_the_derived_route() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    let before = world.cluster.release(APPS, "docs").map(|r| r.values);
    let exposed = world.expose(&selector("docs"), None)??;
    assert_eq!(exposed.host.as_str(), "docs.example.dev");
    assert_eq!(exposed.outcome, ExposeOutcome::Applied);
    assert_eq!(
        world.route_writes(),
        [json!({
            "global": { "tunnelBaseDomains": ["example.dev"] },
            "ix-service": { "ingress": { "exposeOnTunnel": true } },
        })]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "docs", "docs"),
        ["docs.dev.ix", "docs.example.dev"]
    );
    // Apart from the owned parts, every release value is the one from before.
    let after = world.cluster.release(APPS, "docs").map(|release| {
        release
            .set("/global/tunnelBaseDomains", json!([]))
            .set("/ix-service/ingress/exposeOnTunnel", json!(false))
            .values
    });
    assert_eq!(after, before);
    let [write] = &world.cluster.writes()[..] else {
        return Err("expected one provider write".into());
    };
    assert!(
        write.line().starts_with("upgrade docs /")
            && write
                .line()
                .contains(" --namespace apps --reuse-values --values "),
        "{}",
        write.line()
    );
    assert!(world.exposure()?.get("active").is_some());

    world.cluster.reset_calls();
    let again = world.expose(&selector("docs"), None)??;
    assert_eq!(again.outcome, ExposeOutcome::Unchanged);
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-120-AC-2", "FR-127-AC-1", "FR-127-AC-2")]
fn an_umbrella_exposes_only_its_declared_entry() -> TestResult {
    let world = World::new()?;
    world
        .profile
        .entries
        .borrow_mut()
        .insert("portal".to_owned(), "web".to_owned());
    // The sibling opted in to LAN suffixes and the entry did not.
    let release = Release::umbrella()
        .set("/global/extraBaseDomains", json!(["luna.ix"]))
        .set("/global/publicBaseUrl", json!("https://portal.example.net"))
        .set("/api/ix-service/ingress/exposeExtraHosts", json!(true));
    world.cluster.install(APPS, "portal", release);
    let sibling = ["portal-api.dev.ix", "portal-api.luna.ix"];
    assert_eq!(world.cluster.hosts(APPS, "portal", "portal-api"), sibling);

    let exposed = world.expose(&selector("portal"), None)??;
    assert_eq!(exposed.host.as_str(), "portal-web.example.dev");
    assert_eq!(
        world.route_writes(),
        [json!({
            "global": { "tunnelBaseDomains": ["example.dev"] },
            "web": { "ix-service": { "ingress": { "exposeOnTunnel": true } } },
        })]
    );
    assert_eq!(world.cluster.hosts(APPS, "portal", "portal-api"), sibling);
    assert_eq!(
        world.cluster.hosts(APPS, "portal", "portal-web"),
        ["portal-web.dev.ix", "portal-web.example.dev"]
    );
    let route = world.profile.routes.borrow().last().cloned();
    let route = route.ok_or("no admission was requested")?;
    assert_eq!(route.entry.as_deref(), Some("web"));
    assert_eq!(route.key.namespace.as_str(), APPS);
    Ok(())
}

#[test]
#[trace("FR-120-AC-1", "FR-120-AC-2")]
fn lan_settings_project_into_their_own_chart_values() -> TestResult {
    let world = World::new()?;
    let namespaces = [LOCAL];
    world.set("domain.hosts", r#"["dev.ix","luna.ix","lan.ix"]"#)?;
    world.set("domain.publicBaseUrl", "https://portal.example.net")?;
    let resolve = |plural: Option<&str>, singular: Option<&str>| {
        let env = |name: &str| {
            match name {
                "IX_INTERNAL_BASE_DOMAINS" => plural,
                "IX_INTERNAL_BASE_DOMAIN" => singular,
                _ => None,
            }
            .map(Into::into)
        };
        let store = ConfigStore::new(world.roots()?, &namespaces)?;
        let snapshot = store.snapshot("local", &env, &[])?;
        Ok::<_, Box<dyn std::error::Error>>(LocalIngress::resolve(&snapshot, &env)?.chart_values())
    };
    let values = resolve(None, None)?;
    let expected = [
        ("global.extraBaseDomains[0]", "luna.ix"),
        ("global.extraBaseDomains[1]", "lan.ix"),
        ("global.internalBaseDomain", "dev.ix"),
        ("global.publicBaseUrl", "https://portal.example.net"),
    ];
    assert_eq!(
        values
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>(),
        expected
    );
    let primary = |values: &std::collections::BTreeMap<String, String>| {
        values.get("global.internalBaseDomain").cloned()
    };
    let plural = resolve(Some("one.ix,two.ix"), None)?;
    assert_eq!(primary(&plural).as_deref(), Some("one.ix"));
    let singular = resolve(Some("one.ix,two.ix"), Some("only.ix"))?;
    assert_eq!(primary(&singular).as_deref(), Some("only.ix"));
    assert!(!singular.contains_key("global.extraBaseDomains[0]"));
    assert!(resolve(Some("bad"), None).is_err());
    world.set("domain.enableExternal", "true")?;
    assert!(resolve(None, None).is_err());
    Ok(())
}

#[test]
#[trace("FR-127-AC-2")]
fn an_explicit_host_does_not_publish_the_derived_name() -> TestResult {
    let world = World::new()?;
    let release = Release::service().set(
        "/ix-service/ingress/extraHosts",
        json!(["operator.example.net"]),
    );
    world.cluster.install(APPS, "docs", release);
    world.expose(&selector("docs"), Some("manual.example.dev"))??;
    assert_eq!(
        world.route_writes(),
        [json!({
            "ix-service": { "ingress": {
                "extraHosts": ["operator.example.net", "manual.example.dev"],
            } },
        })]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "docs", "docs"),
        ["docs.dev.ix", "operator.example.net", "manual.example.dev"]
    );
    Ok(())
}

#[test]
#[trace("FR-127-AC-1")]
fn conflicting_or_unsupported_releases_cause_no_write() -> TestResult {
    let toggle = "/ix-service/ingress/exposeOnTunnel";
    let domains = "/global/tunnelBaseDomains";
    let service = Release::service;
    let cases: [(&str, Release, Option<Value>); 7] = [
        ("unowned toggle", service().set(toggle, json!(true)), None),
        (
            "unowned domain",
            service().set(domains, json!(["example.dev"])),
            None,
        ),
        (
            "another domain",
            service().set(domains, json!(["other.dev"])),
            None,
        ),
        (
            "disabled ingress",
            service().set("/ix-service/ingress/enabled", json!(false)),
            None,
        ),
        (
            "taken host",
            service(),
            Some(foreign_ingress("taken", Some("docs.example.dev"))),
        ),
        (
            "wildcard",
            service(),
            Some(foreign_ingress("wild", Some("*.example.dev"))),
        ),
        (
            "default rule",
            service(),
            Some(foreign_ingress("default", None)),
        ),
    ];
    for (name, release, ingress) in cases {
        let world = World::new()?;
        world.cluster.install(APPS, "docs", release);
        world.cluster.foreign_ingresses.borrow_mut().extend(ingress);
        let refused = world.expose(&selector("docs"), None)?;
        assert_eq!(code(&refused), Some(ErrorCode::Conflict), "{name}");
        assert_eq!(world.cluster.write_lines(), [] as [String; 0], "{name}");
        assert_eq!(world.state()?, Value::Null, "{name}");
    }
    // An umbrella without entry metadata, one with a wrong entry, and one whose sibling is public.
    for (entry, sibling) in [(None, false), (Some("missing"), false), (Some("web"), true)] {
        let world = World::new()?;
        let release =
            Release::umbrella().set("/api/ix-service/ingress/exposeOnTunnel", json!(sibling));
        world.cluster.install(APPS, "portal", release);
        if let Some(entry) = entry {
            let mut entries = world.profile.entries.borrow_mut();
            entries.insert("portal".to_owned(), entry.to_owned());
        }
        let refused = world.expose(&selector("portal"), None)?;
        assert_eq!(code(&refused), Some(ErrorCode::Conflict), "{entry:?}");
        assert_eq!(world.cluster.write_lines(), [] as [String; 0], "{entry:?}");
        assert_eq!(world.state()?, Value::Null, "{entry:?}");
    }
    Ok(())
}

#[test]
#[trace("FR-127-AC-2")]
fn refused_routes_keep_the_active_exposure() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    let (state, served) = (world.state()?, world.cluster.hosts(APPS, "docs", "docs"));
    world.cluster.reset_calls();
    let refuse = |host| -> Result<_, Box<dyn std::error::Error>> {
        Ok(code(&world.expose(&selector("docs"), Some(host))?))
    };
    assert_eq!(refuse("docs.other.dev")?, Some(ErrorCode::Unadmitted));
    world.profile.revising.set(true);
    assert_eq!(refuse("new.example.dev")?, Some(ErrorCode::Unadmitted));
    world.profile.revising.set(false);
    *world.profile.suffixes.borrow_mut() = None;
    assert_eq!(refuse("new.example.dev")?, Some(ErrorCode::Unadmitted));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?, state);
    assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), served);
    for bad in [
        "localhost",
        "*.example.dev",
        "UPPER.example.dev",
        "10.0.0.1",
        "a..dev",
        "-a.dev",
    ] {
        assert!(Hostname::try_new(bad).is_err(), "{bad}");
        assert!(TunnelDomain::try_new(bad).is_err(), "{bad}");
    }
    Ok(())
}

#[test]
#[trace("FR-121-AC-3", "FR-129-AC-4", "FR-129-AC-5")]
fn a_domain_change_moves_only_admitted_derived_hosts() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.cluster.install(APPS, "blog", Release::service());
    world.expose(&selector("docs"), None)??;
    world.expose(&selector("blog"), Some("news.example.dev"))??;
    let state = world.state()?;
    world.cluster.reset_calls();

    world.set("tunnel.baseDomain", "moved.test")?;
    let report = world.up()??;
    assert!(report.is_incomplete());
    let Some(RowOutcome::Failed(error)) = outcome(&report.rows, "docs") else {
        return Err("an unadmitted domain must fail its row".into());
    };
    assert_eq!(error.code(), ErrorCode::Unadmitted);
    assert!(error.to_string().contains("stays in place"), "{error}");
    assert_eq!(
        outcome(&report.rows, "blog"),
        Some(&host("news.example.dev"))
    );
    let recorded = world.state()?;
    let preview = world.run(|tunnel, keys| tunnel.preview_deployment(&keys.key(APPS, "docs")))?;
    assert_eq!(code(&preview), Some(ErrorCode::Unadmitted));
    assert_eq!(world.state()?, recorded);
    let deployment =
        world.run(|tunnel, keys| tunnel.prepare_deployment(&keys.key(APPS, "docs")))?;
    assert_eq!(code(&deployment), Some(ErrorCode::Unadmitted));
    assert_eq!(world.route_writes(), [] as [Value; 0]);
    assert_eq!(world.state()?.get("exposures"), state.get("exposures"));

    world.profile.admit_only(&[".example.dev", ".moved.test"]);
    let report = world.up()??;
    assert!(!report.is_incomplete());
    assert_eq!(
        world.route_writes(),
        [json!({
            "global": { "tunnelBaseDomains": ["moved.test"] },
            "ix-service": { "ingress": { "exposeOnTunnel": true } },
        })]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "docs", "docs"),
        ["docs.dev.ix", "docs.moved.test"]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "blog", "blog"),
        ["blog.dev.ix", "news.example.dev"]
    );
    Ok(())
}

#[test]
#[trace("FR-127-AC-3", "FR-127-AC-4", "FR-055-AC-4", "FR-129-AC-5")]
fn uncertain_applications_are_classified_before_any_retry() -> TestResult {
    let cases = [
        (HelmFault::Refused, Classification::Prior),
        (HelmFault::Rejected, Classification::Prior),
        (HelmFault::RejectedLate, Classification::Mixed),
        (HelmFault::LostReply, Classification::Proposed),
        (HelmFault::Partial, Classification::Mixed),
    ];
    for replacement in [false, true] {
        for (fault, expected) in cases {
            let world = World::new()?;
            world.cluster.install(APPS, "docs", Release::service());
            if replacement {
                world.expose(&selector("docs"), None)??;
            }
            let prior = world.exposure()?.get("active").cloned();
            let wanted = Some("next.example.dev");
            world.cluster.helm_fault.set(fault);
            assert!(world.expose(&selector("docs"), wanted)?.is_err());
            let pending = world.exposure()?;
            assert_eq!(
                pending
                    .pointer("/applying/prior")
                    .cloned()
                    .unwrap_or_default(),
                prior.unwrap_or_default(),
                "{fault:?}"
            );
            assert_eq!(pending.get("active"), None, "{fault:?}");

            world.cluster.reset_calls();
            let report = world.up()??;
            assert_eq!(
                outcome(&report.rows, "docs"),
                Some(&RowOutcome::Pending(expected)),
                "{fault:?}, replacement={replacement}, rows={:?}",
                report.rows
            );
            assert!(report.is_incomplete());
            // A preview decides as the deployment does, and does not settle the application.
            let recorded = world.state()?;
            let preview =
                world.run(|tunnel, keys| tunnel.preview_deployment(&keys.key(APPS, "docs")))?;
            assert_eq!(world.state()?, recorded, "{fault:?}");
            let deployment =
                world.run(|tunnel, keys| tunnel.prepare_deployment(&keys.key(APPS, "docs")))?;
            assert_eq!(code(&preview), code(&deployment), "{fault:?}");
            assert_eq!(preview.ok(), deployment.as_ref().ok().cloned(), "{fault:?}");
            let settlement_is_proven = expected == Classification::Proposed
                || (expected == Classification::Prior && replacement);
            if settlement_is_proven {
                assert!(
                    deployment.as_ref().is_ok_and(Option::is_some),
                    "{fault:?}, replacement={replacement}"
                );
            } else {
                assert_eq!(
                    code(&deployment),
                    Some(ErrorCode::Pending),
                    "{fault:?}, replacement={replacement}"
                );
            }
            let after_prepare = world.exposure()?;
            world.cluster.fail_read("helm", ReadFault::Denied);
            assert!(world.expose(&selector("docs"), wanted)?.is_err());
            world.cluster.clear_faults();
            assert_eq!(world.route_writes(), [] as [Value; 0]);
            assert_eq!(world.exposure()?, after_prepare);

            let retry = world.expose(&selector("docs"), wanted)?;
            match expected {
                Classification::Mixed => {
                    assert_eq!(code(&retry), Some(ErrorCode::Pending));
                    assert_eq!(world.route_writes(), [] as [Value; 0]);
                    assert_eq!(world.exposure()?, pending);
                }
                Classification::Prior => {
                    assert_eq!(retry?.outcome, ExposeOutcome::Applied);
                    assert_eq!(world.route_writes().len(), 1);
                }
                Classification::Proposed => {
                    assert_eq!(retry?.outcome, ExposeOutcome::Unchanged);
                    assert_eq!(world.route_writes(), [] as [Value; 0]);
                }
            }
            if expected != Classification::Mixed {
                assert_eq!(
                    world.cluster.hosts(APPS, "docs", "docs"),
                    ["docs.dev.ix", "next.example.dev"]
                );
                assert!(world.exposure()?.get("active").is_some());
            }
        }
    }
    Ok(())
}

#[test]
#[trace("FR-127-AC-5")]
fn a_failed_application_upgrade_keeps_its_own_changes() -> TestResult {
    for applied in [false, true] {
        for chart in ["ix-app-1.2.3", "ix-app-1.3.0"] {
            let world = World::new()?;
            world.cluster.install(APPS, "docs", Release::service());
            world.expose(&selector("docs"), None)??;
            let exposed = world.cluster.release(APPS, "docs").ok_or("no release")?;
            let fail = |deployed: Release| {
                let mut next = deployed.clone();
                chart.clone_into(&mut next.chart);
                if chart == deployed.chart {
                    next = next.set("/credentials/database", json!("rotated"));
                }
                world
                    .cluster
                    .install(APPS, "docs", deployed.failed(next, applied));
            };
            fail(exposed);
            world.cluster.reset_calls();
            assert_eq!(
                outcome(&world.up()??.rows, "docs"),
                Some(&host("docs.example.dev"))
            );
            let again = world.expose(&selector("docs"), None)??;
            assert_eq!(again.outcome, ExposeOutcome::Unchanged);
            let active = world.exposure()?;

            // A write would start from the deployed revision and drop the failed change.
            let stored = |world: &World| {
                world
                    .cluster
                    .release(APPS, "docs")
                    .map(|release| (release.revision, release.values))
            };
            let before = stored(&world);
            assert_eq!(
                code(&world.expose(&selector("docs"), Some("next.example.dev"))?),
                Some(ErrorCode::Conflict)
            );
            assert_eq!(
                code(&world.unexpose(&selector("docs"))?),
                Some(ErrorCode::Conflict)
            );
            assert_eq!(stored(&world), before);

            fail(Release::service());
            let before = stored(&world);
            let report = world.up()??;
            assert!(matches!(
                outcome(&report.rows, "docs"),
                Some(RowOutcome::Failed(error)) if error.code() == ErrorCode::Conflict
            ));
            assert_eq!(world.route_writes(), [] as [Value; 0]);
            assert_eq!(world.exposure()?, active);
            assert_eq!(stored(&world), before);
        }
    }
    Ok(())
}

#[test]
#[trace("FR-127-AC-5")]
fn a_rollback_resolves_a_partly_applied_exposure() -> TestResult {
    for retry in [true, false] {
        let world = World::new()?;
        world.cluster.install(APPS, "docs", Release::service());
        world.cluster.helm_fault.set(HelmFault::RejectedLate);
        assert!(world.expose(&selector("docs"), None)?.is_err());
        let refused = world.unexpose(&selector("docs"))?;
        assert_eq!(code(&refused), Some(ErrorCode::Pending));
        let message = refused.err().map(|error| error.to_string());
        assert!(message.unwrap_or_default().contains("helm rollback"));
        world.cluster.roll_back(APPS, "docs");
        if retry {
            let exposed = world.expose(&selector("docs"), None)??;
            assert_eq!(exposed.outcome, ExposeOutcome::Applied);
            assert!(world.exposure()?.get("active").is_some());
        } else {
            world.unexpose(&selector("docs"))??;
            assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
            assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
        }
    }
    Ok(())
}

#[test]
#[trace("FR-127-AC-1")]
fn a_sibling_toggle_of_any_type_blocks_the_shared_domain() -> TestResult {
    const TOGGLE: &str = "/api/ix-service/ingress/exposeOnTunnel";
    let cases = [
        (TOGGLE, json!("true"), false),
        (TOGGLE, json!("false"), false),
        (TOGGLE, json!(1), false),
        ("/api/ix-service/ingress", json!("on"), false),
        ("/api/ix-service", json!([1]), false),
        (TOGGLE, json!(""), true),
        (TOGGLE, Value::Null, true),
        ("/api/ix-service/ingress", Value::Null, true),
    ];
    for (pointer, value, admitted) in cases {
        let world = World::new()?;
        let entries = &world.profile.entries;
        entries
            .borrow_mut()
            .insert("portal".to_owned(), "web".to_owned());
        let release = Release::umbrella().set(pointer, value.clone());
        world.cluster.install(APPS, "portal", release);
        let exposed = world.expose(&selector("portal"), None)?;
        if admitted {
            exposed?;
        } else {
            assert_eq!(code(&exposed), Some(ErrorCode::Conflict), "{value}");
            assert_eq!(world.cluster.write_lines(), [] as [String; 0], "{value}");
        }
    }
    Ok(())
}

#[test]
#[trace("FR-126-AC-3", "FR-127-AC-3")]
fn a_failed_final_publication_stays_pending() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    let state = world.user_root().join("tunnel");
    *world.cluster.seal_after_helm.borrow_mut() = Some(state.clone());
    let failed = world.expose(&selector("docs"), None)?;
    seal(&state, false);
    assert_eq!(code(&failed), Some(ErrorCode::State));
    assert!(world.exposure()?.get("applying").is_some());
    world.cluster.reset_calls();
    let report = world.up()??;
    assert_eq!(
        outcome(&report.rows, "docs"),
        Some(&RowOutcome::Pending(Classification::Proposed))
    );
    assert_eq!(
        world.expose(&selector("docs"), None)??.outcome,
        ExposeOutcome::Unchanged
    );
    assert_eq!(world.route_writes(), [] as [Value; 0]);

    // A state directory that refuses the first record stops the change before Helm.
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    let state = world.user_root().join("tunnel");
    std::fs::create_dir(&state)?;
    seal(&state, true);
    let failed = world.expose(&selector("docs"), None)?;
    seal(&state, false);
    assert_eq!(code(&failed), Some(ErrorCode::State));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-126-AC-3")]
fn malformed_state_fails_without_being_rewritten() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    let mode = std::fs::metadata(world.state_file())?.permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let valid = std::fs::read(world.state_file())?;
    world.status()??;
    assert_eq!(std::fs::read(world.state_file())?, valid);
    world.cluster.reset_calls();
    let text = String::from_utf8(valid)?;
    for broken in [
        "{".to_owned(),
        text.replace("\"version\": 1", "\"version\": 2"),
        text.replace("\"legacy\"", "\"unknown\""),
        text.replace("docs.example.dev", "*.example.dev"),
    ] {
        assert_ne!(broken, text);
        std::fs::write(world.state_file(), &broken)?;
        assert_eq!(code(&world.status()?), Some(ErrorCode::State));
        assert_eq!(code(&world.up()?), Some(ErrorCode::State));
        assert_eq!(
            code(&world.expose(&selector("docs"), None)?),
            Some(ErrorCode::State)
        );
        assert_eq!(
            code(&world.unexpose(&selector("docs"))?),
            Some(ErrorCode::State)
        );
        assert_eq!(std::fs::read_to_string(world.state_file())?, broken);
    }
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-126-AC-1", "FR-128-AC-3", "FR-055-AC-3")]
fn clusters_and_namespaces_keep_separate_records() -> TestResult {
    let world = World::new()?;
    let other = Fixture::new("other");
    for cluster in [&world.cluster, &other] {
        cluster.install(APPS, "docs", Release::service());
        cluster.install("team", "docs", Release::service());
    }
    let ambiguous = world.expose(&selector("docs"), None)?;
    assert_eq!(code(&ambiguous), Some(ErrorCode::Conflict));
    let absent = world.expose(&in_namespace("docs", "nowhere"), None)?;
    assert_eq!(code(&absent), Some(ErrorCode::Absent));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);

    let first = world.expose(&in_namespace("docs", APPS), Some("a.example.dev"))??;
    let second = world.expose(&in_namespace("docs", "team"), Some("b.example.dev"))??;
    let host = Hostname::try_new("a.example.dev")?;
    let third = world.run_on(&other, |tunnel, _| {
        tunnel.expose(&in_namespace("docs", APPS), Some(host))
    })??;
    assert!(first.key != second.key && first.key != third.key);
    let count = |world: &World| -> Result<_, Box<dyn std::error::Error>> {
        Ok(world
            .state()?
            .pointer("/exposures")
            .and_then(Value::as_array)
            .map(Vec::len))
    };
    assert_eq!(count(&world)?, Some(3));

    // An alias of the same cluster resolves to the recorded key.
    *world.cluster.alias.borrow_mut() = Some("my-dev-cluster".to_owned());
    let aliased = world.expose(&in_namespace("docs", APPS), Some("a.example.dev"))??;
    assert_eq!(aliased.key, first.key);
    assert_eq!(aliased.outcome, ExposeOutcome::Unchanged);

    world.unexpose(&in_namespace("docs", APPS))??;
    assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
    assert_eq!(
        world.cluster.hosts("team", "docs", "docs"),
        ["docs.dev.ix", "b.example.dev"]
    );
    assert_eq!(
        other.hosts(APPS, "docs", "docs"),
        ["docs.dev.ix", "a.example.dev"]
    );

    // A recreated cluster of the same name does not inherit the record.
    world.cluster.recreate();
    world.cluster.install("team", "docs", Release::service());
    world.cluster.reset_calls();
    let report = world.up()??;
    assert!(matches!(
        outcome(&report.rows, "docs"),
        Some(RowOutcome::Skipped(_))
    ));
    assert_eq!(world.route_writes(), [] as [Value; 0]);
    let renewed = world.expose(&selector("docs"), Some("b.example.dev"))??;
    assert_ne!(renewed.key, second.key);
    assert_eq!(count(&world)?, Some(3));
    Ok(())
}

#[test]
#[trace("FR-126-AC-2", "FR-055-AC-3")]
fn a_name_only_entry_needs_explicit_binding() -> TestResult {
    let world = World::new()?;
    world.set_legacy("docs", None)?;
    for namespace in [APPS, "team"] {
        world.cluster.install(namespace, "docs", Release::service());
    }
    let report = world.up()??;
    assert!(matches!(
        outcome(&report.rows, "docs"),
        Some(RowOutcome::Skipped(_))
    ));
    assert!(!report.is_incomplete());
    world.cluster.reset_calls();
    let refused = [
        in_namespace("docs", APPS),
        legacy("docs", "other/apps"),
        legacy("docs", "dev/nowhere"),
        ix_tunnel::Selector {
            namespace: in_namespace("docs", "team").namespace,
            ..legacy("docs", "dev/apps")
        },
    ];
    for selector in &refused {
        assert!(world.expose(selector, None)?.is_err(), "{selector:?}");
    }
    let changed = world.run(|tunnel, _| {
        world
            .set_legacy("docs", Some("changed.example.dev"))
            .unwrap_or_else(|error| panic!("{error}"));
        tunnel.expose(&legacy("docs", "dev/apps"), None)
    })?;
    assert_eq!(code(&changed), Some(ErrorCode::Conflict));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?.get("exposures"), None);

    // The adopted entry supplies its host name and stays for older readers.
    let exposed = world.expose(&legacy("docs", "dev/apps"), None)??;
    assert_eq!(exposed.host.as_str(), "changed.example.dev");
    assert_eq!(exposed.key.namespace.as_str(), APPS);
    assert_eq!(world.cluster.hosts("team", "docs", "docs"), ["docs.dev.ix"]);
    assert_eq!(
        world.legacy_entries()?,
        json!({ "docs": { "hostname": "changed.example.dev" } })
    );
    let stolen = world.expose(&legacy("docs", "dev/team"), None)?;
    assert_eq!(code(&stolen), Some(ErrorCode::Conflict));
    world.cluster.reset_calls();
    assert_eq!(
        outcome(&world.up()??.rows, "docs"),
        Some(&host("changed.example.dev"))
    );

    // A bound entry that changes afterwards needs a new decision.
    world.set_legacy("docs", None)?;
    let stale = world.expose(&in_namespace("docs", APPS), Some("x.example.dev"))?;
    assert_eq!(code(&stale), Some(ErrorCode::Conflict));
    assert_eq!(world.route_writes(), [] as [Value; 0]);
    Ok(())
}

#[test]
#[trace("FR-055-AC-3")]
fn start_and_deployment_follow_only_the_bound_release() -> TestResult {
    let world = World::new()?;
    world
        .profile
        .entries
        .borrow_mut()
        .insert("portal".to_owned(), "web".to_owned());
    let release = || {
        Release::umbrella()
            .set("/global/extraBaseDomains", json!(["luna.ix"]))
            .set("/api/ix-service/ingress/exposeExtraHosts", json!(true))
    };
    let namespaces = [APPS, "team"];
    for namespace in namespaces {
        world.cluster.install(namespace, "portal", release());
    }
    world.set_legacy("portal", None)?;
    assert!(matches!(
        outcome(&world.up()??.rows, "portal"),
        Some(RowOutcome::Skipped(_))
    ));
    assert_eq!(world.route_writes(), [] as [Value; 0]);

    world.expose(&legacy("portal", "dev/apps"), None)??;
    // Helm replaced the release and dropped the route.
    world.cluster.install(APPS, "portal", release());
    assert!(matches!(
        outcome(&world.up()??.rows, "portal"),
        Some(RowOutcome::Applied(_))
    ));
    let overlay = world.run(|tunnel, keys| {
        assert_eq!(
            tunnel.prepare_deployment(&keys.key("team", "portal"))?,
            None
        );
        tunnel.prepare_deployment(&keys.key(APPS, "portal"))
    })??;
    assert_eq!(
        overlay,
        Some(json!({
            "global": { "tunnelBaseDomains": ["example.dev"] },
            "web": { "ix-service": { "ingress": { "exposeOnTunnel": true } } },
        }))
    );
    assert_eq!(
        world.cluster.hosts(APPS, "portal", "portal-web"),
        ["portal-web.dev.ix", "portal-web.example.dev"]
    );
    assert_eq!(
        world.cluster.hosts("team", "portal", "portal-web"),
        ["portal-web.dev.ix"]
    );
    for namespace in namespaces {
        assert_eq!(
            world.cluster.hosts(namespace, "portal", "portal-api"),
            ["portal-api.dev.ix", "portal-api.luna.ix"]
        );
    }
    Ok(())
}

#[test]
#[trace("FR-126-AC-2")]
fn an_applied_legacy_route_is_adopted_without_a_conflict() -> TestResult {
    let world = World::new()?;
    world.set_legacy("docs", None)?;
    let applied = Release::service()
        .set("/global/tunnelBaseDomains", json!(["example.dev"]))
        .set("/ix-service/ingress/exposeOnTunnel", json!(true));
    world.cluster.install(APPS, "docs", applied);
    let adopted = world.expose(&legacy("docs", "dev/apps"), None)??;
    assert_eq!(adopted.outcome, ExposeOutcome::Unchanged);
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert!(world.exposure()?.get("active").is_some());
    Ok(())
}

#[test]
#[trace("FR-126-AC-2")]
fn a_project_layer_entry_cannot_be_bound() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    let project = world.root.path().join("project/.ix/config.d");
    std::fs::create_dir_all(&project)?;
    let file = project.join("local.yaml");
    std::fs::write(
        &file,
        "tunnel:\n  exposed:\n    docs:\n      hostname: null\n",
    )?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    assert_eq!(
        world.legacy_entries()?,
        json!({ "docs": { "hostname": null } })
    );
    let refused = world.expose(&legacy("docs", "dev/apps"), None)?;
    assert_eq!(code(&refused), Some(ErrorCode::Conflict));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-129-AC-3", "FR-129-AC-5")]
fn a_deployment_carries_and_confirms_the_recorded_route() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.cluster.install(APPS, "blog", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.reset_calls();
    let recorded = world.state()?;
    let previewed = world.run(|tunnel, keys| {
        assert_eq!(tunnel.preview_deployment(&keys.key(APPS, "blog"))?, None);
        tunnel.preview_deployment(&keys.key(APPS, "docs"))
    })??;
    assert_eq!(world.state()?, recorded);
    let prepared = world.run(|tunnel, keys| {
        assert_eq!(tunnel.prepare_deployment(&keys.key(APPS, "blog"))?, None);
        tunnel.prepare_deployment(&keys.key(APPS, "docs"))
    })??;
    assert_eq!(previewed, prepared);
    assert_eq!(
        prepared,
        Some(json!({
            "global": { "tunnelBaseDomains": ["example.dev"] },
            "ix-service": { "ingress": { "exposeOnTunnel": true } },
        }))
    );
    // Helm replaced the release and dropped the route.
    world.cluster.install(APPS, "docs", Release::service());
    let finish =
        |world: &World| world.run(|tunnel, keys| tunnel.finish_deployment(&keys.key(APPS, "docs")));
    assert_eq!(code(&finish(&world)?), Some(ErrorCode::Unresolved));
    assert!(world.exposure()?.get("applying").is_some());
    let applied = Release::service()
        .set("/global/tunnelBaseDomains", json!(["example.dev"]))
        .set("/ix-service/ingress/exposeOnTunnel", json!(true));
    world.cluster.install(APPS, "docs", applied);
    finish(&world)??;
    assert!(world.exposure()?.get("active").is_some());
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-129-AC-2")]
fn start_reports_healthy_missing_repaired_and_failed_releases() -> TestResult {
    let world = World::new()?;
    for name in ["healthy", "gone", "drifted", "broken"] {
        world.cluster.install(APPS, name, Release::service());
        world.expose(&selector(name), Some(&format!("{name}.example.dev")))??;
    }
    world.cluster.uninstall(APPS, "gone");
    world.cluster.install(APPS, "drifted", Release::service());
    world.cluster.reset_calls();
    let report = world.up()??;
    assert_eq!(
        outcome(&report.rows, "healthy"),
        Some(&host("healthy.example.dev"))
    );
    assert!(matches!(
        outcome(&report.rows, "gone"),
        Some(RowOutcome::Skipped(_))
    ));
    assert!(matches!(
        outcome(&report.rows, "drifted"),
        Some(RowOutcome::Applied(_))
    ));
    assert!(!report.is_incomplete());
    assert_eq!(world.route_writes().len(), 1);

    let mut broken = world
        .cluster
        .release(APPS, "broken")
        .ok_or("missing release")?;
    broken.status = "pending-upgrade".to_owned();
    world.cluster.install(APPS, "broken", broken);
    world.cluster.reset_calls();
    let report = world.up()??;
    assert!(matches!(
        outcome(&report.rows, "broken"),
        Some(RowOutcome::Failed(_))
    ));
    assert!(report.is_incomplete());
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    world.cluster.render.set(ChartRender::Refused);
    assert_eq!(code(&world.up()?), Some(ErrorCode::Unadmitted));
    Ok(())
}

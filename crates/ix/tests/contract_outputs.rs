// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise the shipped command registry and its two independent machine streams.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use ix_cli_kit::Outcome;
use ix_marketplace::lifecycle::{CommitPhase, GrantDecision, ReceiptId, TrustDecision};
use ix_marketplace::{
    ArtifactDigest, CatalogIndex, CatalogSource, ContributionDeclaration, ModuleId, TargetPlatform,
};
use ix_trace_rs::trace;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::TempDir;

type Test<T = ()> = Result<T, Box<dyn Error>>;
const CANARY: &str = "DO_NOT_LOG_831F2";

/// Confine config, discovery, credentials and tool lookup to this invocation's fixture.
struct Site(TempDir);

impl Site {
    fn new() -> Test<Self> {
        let site = Self(tempfile::tempdir()?);
        for directory in ["work", "state", "empty-bin", "out"] {
            fs::create_dir(site.0.path().join(directory))?;
        }
        Ok(site)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ix"));
        cmd.env_clear()
            .current_dir(self.0.path().join("work"))
            .env("HOME", self.0.path())
            .env("PATH", self.0.path().join("empty-bin"))
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("GH_TOKEN", CANARY)
            .env("IX_TEST_SECRET", CANARY)
            .args(["--config-root", "../state"])
            .args(args);
        cmd
    }

    fn invoke(&self, args: &[&str], outcome: Outcome) -> Test<Output> {
        let output = self
            .command(&["--diagnostics-format=json"])
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!bytes.contains(&0x1b), "{args:?} styled a machine stream");
            assert!(
                !std::str::from_utf8(bytes)?.contains(CANARY),
                "disclosed a credential or rejected argument"
            );
        }
        assert_eq!(
            output.status.code(),
            Some(i32::from(outcome.code())),
            "{args:?}: {output:?}"
        );
        Ok(output)
    }

    fn report<T: DeserializeOwned + Serialize>(&self, args: &[&str]) -> Test<T> {
        let output = self.invoke(args, Outcome::Ok)?;
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        decode(&output.stdout)
    }

    fn rejected(&self, args: &[&str], outcome: Outcome, kind: &str) -> Test {
        let output = self.invoke(args, outcome)?;
        assert!(output.stdout.is_empty(), "{args:?} published a result");
        let diagnostic: Diagnostic = diagnostic(&output.stderr)?;
        assert_eq!(diagnostic.kind, kind, "{args:?}");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_ne!(diagnostic.message.trim(), "");
        Ok(())
    }

    fn scaffold(&self) -> Test {
        self.invoke(
            &["module", "new", "acme/probe", "--kind", "server"],
            Outcome::Ok,
        )?;
        Ok(())
    }
}

/// A result is one canonical UTF-8 document with a single line terminator.
/// Decode into its consumer type before re-encoding so dropped fields are visible.
fn decode<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Test<T> {
    let payload: T = serde_json::from_slice(bytes)?;
    let mut expected = ix_cli_kit::json::encode_canonical(&payload, false)?;
    expected.push('\n');
    assert_eq!(std::str::from_utf8(bytes)?, expected);
    Ok(payload)
}

fn diagnostic(bytes: &[u8]) -> Test<Diagnostic> {
    let report: Diagnostic = serde_json::from_slice(bytes)?;
    assert_eq!(
        std::str::from_utf8(bytes)?,
        format!("{}\n", serde_json::to_string(&report)?)
    );
    Ok(report)
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Severity {
    Warning,
    Error,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Diagnostic {
    kind: String,
    message: String,
    severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remedy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<std::num::NonZeroUsize>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Authority {
    trust: Vec<TrustDecision>,
    grants: Vec<GrantDecision>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    generation: u64,
    phase: CommitPhase,
    receipts: Vec<ReceiptId>,
}

#[trace("FR-115-AC-2", "FR-060-AC-7", "FR-063-AC-8", "FR-133-AC-1")]
#[test]
fn failed_installs_have_no_success_payload_or_publication() -> Test {
    let site = Site::new()?;
    site.scaffold()?;
    let repair = ["modules", "repair", "--json"];
    let before: Publication = site.report(&repair)?;
    assert_eq!(before.phase, CommitPhase::Unchanged);
    assert_eq!(before.generation, 0);
    assert_eq!(before.receipts, [] as [ReceiptId; 0]);
    #[cfg(not(feature = "catalog-writer"))]
    for install in [
        &["install", "--json", "--offline", "acme/probe"][..],
        &["install", "--lock", CANARY, "--json"],
    ] {
        site.rejected(install, Outcome::Refused, "rollback_incompatible")?;
    }
    let denied = site.invoke(&["link", "--json", "probe"], Outcome::Refused)?;
    assert_eq!(denied.stdout, b"");
    let mut lines = denied.stderr.split_inclusive(|b| *b == b'\n');
    let plan: Diagnostic = diagnostic(lines.next().ok_or("missing install plan")?)?;
    assert_eq!(plan.kind, "module_install_plan");
    assert_eq!(plan.severity, Severity::Warning);
    assert!(plan.message.contains("acme/probe"));
    let refusal: Diagnostic = diagnostic(lines.next().ok_or("missing install refusal")?)?;
    assert_eq!(refusal.kind, "approval_required");
    assert_eq!(refusal.severity, Severity::Error);
    assert!(lines.next().is_none());
    let after: Publication = site.report(&repair)?;
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.phase, CommitPhase::Unchanged);
    assert_eq!(after.receipts, [] as [ReceiptId; 0]);
    let empty = site.report::<Vec<Listing>>(&["modules", "--json"])?;
    assert!(empty.is_empty());
    let authority: Authority = site.report(&["modules", "authority", "--json"])?;
    assert!(authority.grants.is_empty() && authority.trust.is_empty());
    Ok(())
}

#[trace("FR-048-AC-7", "FR-115-AC-4", "FR-133-AC-3", "FR-136-AC-1")]
#[test]
fn machine_refusals_exclude_argument_values_and_human_output() -> Test {
    let site = Site::new()?;
    for (args, outcome, kind) in [
        (
            &["rollback", CANARY, "--json"][..],
            Outcome::Invalid,
            "invalid_invocation",
        ),
        (
            &["uninstall", CANARY, "--json"],
            Outcome::Invalid,
            "invalid_invocation",
        ),
        (
            &["modules", "revoke", "--grant", CANARY, "--json"],
            Outcome::Invalid,
            "invalid_invocation",
        ),
        (
            &[
                "modules",
                "grant",
                "acme/probe",
                "demo",
                "--operation",
                "read@1",
                "--secret",
                CANARY,
                "--audience",
                "https://example.invalid",
                "--json",
            ],
            Outcome::Refused,
            "receipt_missing",
        ),
        (
            &["module", "validate", CANARY, "--json"],
            Outcome::Refused,
            "artifact_unavailable",
        ),
        (
            &["marketplace", "refresh", "--offline", "--json"],
            Outcome::Invalid,
            "offline_catalog_refresh",
        ),
        (
            &["local", "cluster", "create", "--name", CANARY, "--json"],
            Outcome::Partial,
            "cluster_invalid",
        ),
        (
            &["local", "release", "remove", CANARY, "--json"],
            Outcome::Invalid,
            "deploy_invalid",
        ),
    ] {
        site.rejected(args, outcome, kind)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Active,
    Installed,
    Superseded,
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    publisher: String,
    party: ix_marketplace::ModuleOrigin,
    review: Option<ix_marketplace::ReviewRecord>,
    artifact: ix_marketplace::ArtifactIdentity,
    receipt: ReceiptId,
    state: State,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assignments: Vec<ix_marketplace::RootAssignment>,
    activation: Option<ix_marketplace::lifecycle::ActivationId>,
    ineligible: Option<ix_marketplace::lifecycle::LifecycleCode>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "standing", rename_all = "snake_case", deny_unknown_fields)]
enum Outdated {
    Pinned {
        installed: ix_marketplace::ArtifactIdentity,
        receipt: ReceiptId,
    },
    Behind {
        installed: ix_marketplace::ArtifactIdentity,
        receipt: ReceiptId,
        available: semver::Version,
        #[serde(skip_serializing_if = "Option::is_none")]
        needs_host: Option<semver::VersionReq>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostIdentity {
    version: semver::Version,
    revision: String,
    source_state: String,
    state_formats: BTreeMap<String, u8>,
}

#[trace("FR-047-AC-2", "FR-048-AC-7")]
#[test]
fn host_identity_carries_the_complete_consumer_format_set() -> Test {
    let report: HostIdentity = Site::new()?.report(&["version", "--json"])?;
    assert_eq!(report.version.to_string(), env!("CARGO_PKG_VERSION"));
    assert_eq!(report.revision, env!("IX_SOURCE_REVISION"));
    assert_eq!(report.source_state, env!("IX_SOURCE_STATE"));
    let expected = ix_marketplace::STATE_FORMATS
        .into_iter()
        .chain([("tunnel-exposures", ix_tunnel::STATE_VERSION)])
        .map(|(name, version)| (name.to_owned(), version))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(report.state_formats, expected);
    Ok(())
}

#[trace("FR-190-AC-1", "FR-209-AC-5", "FR-048-AC-7", "FR-050-AC-1")]
#[test]
fn all_status_spellings_keep_the_typed_partial_report_on_stdout() -> Test {
    let site = Site::new()?;
    for args in [
        &["local", "status", "--json"][..],
        &["local", "cluster", "status", "--json"],
        &["local", "list", "--json"],
        &["list", "--json"],
    ] {
        let output = site.invoke(args, Outcome::Partial)?;
        let report: ix_cluster::LocalReport = decode(&output.stdout)?;
        assert_eq!(report.schema_version, ix_cluster::REPORT_SCHEMA_VERSION);
        assert!(matches!(
            report.apps,
            ix_cluster::Observed::Unreadable { .. }
        ));
        assert_ne!(report.cluster.reasons, [] as [ix_cluster::ClusterReason; 0]);
    }
    Ok(())
}

/// Walk the generated help registry, including global flags inherited from a topic.
/// Fail on a newly advertised producer until a consumer case is selected for it.
fn discover(site: &Site, prefix: &str, outputs: &mut BTreeSet<String>) -> Test {
    let help = site.invoke(
        &[prefix, "--help"]
            .into_iter()
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>(),
        Outcome::Ok,
    )?;
    let screen = std::str::from_utf8(&help.stdout)?;
    if screen
        .lines()
        .any(|line| line.split_whitespace().next() == Some("--json"))
    {
        outputs.insert(prefix.to_owned());
    }
    for section in ["TOPICS", "COMMANDS"] {
        let rows = screen.lines().skip_while(|line| *line != section).skip(1);
        for line in rows.take_while(|line| !line.trim().is_empty()) {
            let Some(label) = line
                .strip_prefix("  ")
                .and_then(|text| text.split_once("  "))
                .map(|(name, _)| name)
            else {
                continue;
            };
            if label.starts_with(char::is_whitespace)
                || label.is_empty()
                || label.ends_with(" help")
                || label == "help"
            {
                continue;
            }
            let child = if prefix.is_empty() {
                label
            } else {
                label
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix(' '))
                    .ok_or("unqualified child name")?
            };
            if !child.is_empty() && !child.contains(' ') {
                discover(site, label, outputs)?;
            }
        }
    }
    Ok(())
}

#[trace("FR-047-AC-1", "FR-048-AC-7")]
#[test]
fn every_advertised_json_route_keeps_diagnostics_separate_on_invalid_input() -> Test {
    let site = Site::new()?;
    let mut discovered = BTreeSet::new();
    discover(&site, "", &mut discovered)?;
    let routes = [
        "version",
        "install",
        "link",
        "rollback",
        "uninstall",
        "modules",
        "modules pin",
        "modules unpin",
        "modules authority",
        "modules grant",
        "modules lock",
        "modules repair",
        "modules revoke",
        "module validate",
        "module package",
        "marketplace list",
        "marketplace refresh",
        "search",
        "marketplace search",
        "local cluster create",
        "local cluster status",
        "local status",
        "local up",
        "up",
        "list",
        "local list",
        "local catalog",
        "local refresh",
        "local release remove",
        "tunnel status",
    ];
    assert_eq!(discovered, routes.into_iter().map(str::to_owned).collect());
    for path in discovered {
        let args = path
            .split_whitespace()
            .chain(["--json", "--unknown-option", CANARY])
            .collect::<Vec<_>>();
        site.rejected(&args, Outcome::Invalid, "invalid_invocation")?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Validation {
    module: ModuleId,
    version: semver::Version,
    platform: TargetPlatform,
    protocol: Option<u32>,
    contributions: Vec<ContributionDeclaration>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Packaged {
    module: ModuleId,
    version: semver::Version,
    platform: TargetPlatform,
    digest: ArtifactDigest,
    index: PathBuf,
    package: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Hit {
    source: ix_marketplace::CatalogSourceId,
    publisher: ix_marketplace::PublisherId,
    name: ix_marketplace::ModuleName,
    version: semver::Version,
    contributions: Vec<ix_marketplace::ContributionKind>,
    party: ix_marketplace::ModuleOrigin,
    review: Option<ix_marketplace::ReviewRecord>,
    origin: Origin,
    age_seconds: u64,
}

#[derive(Deserialize, Serialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Fetched,
    Cached,
    Bundled,
}

#[trace("FR-136-AC-1", "FR-138-AC-2", "FR-202-AC-1", "FR-073-AC-5")]
#[test]
fn authored_release_is_consumable_as_a_typed_catalog_without_installing() -> Test {
    let site = Site::new()?;
    site.scaffold()?;
    let validation: Validation = site.report(&["module", "validate", "probe", "--json"])?;
    let package: Packaged = site.report(&[
        "module",
        "package",
        "probe",
        "--output-dir",
        "../out",
        "--json",
    ])?;
    assert_eq!(validation.module, ModuleId::try_new("acme", "probe")?);
    assert_eq!(validation.module, package.module);
    assert_eq!(validation.version, package.version);
    assert_eq!(validation.platform, package.platform);
    assert_eq!(validation.protocol, None);
    let [server] = validation.contributions.as_slice() else {
        return Err("expected one contribution".into());
    };
    assert_eq!(server.key.kind, ix_marketplace::ContributionKind::Server);
    let index = CatalogIndex::read_file(&package.index)?;
    let [entry] = index.entries() else {
        return Err("expected one version".into());
    };
    assert_eq!(entry.version(), &package.version);
    assert!(package.package.is_file());
    let [artifact] = entry.release().ok_or("no release")?.artifacts.as_slice() else {
        return Err("expected one artifact".into());
    };
    assert_eq!(artifact.digest, package.digest);
    site.invoke(
        &[
            "marketplace",
            "add",
            "fixture",
            "--kind",
            "local",
            "--location",
            package.index.to_str().ok_or("fixture path")?,
            "--publisher",
            "acme",
        ],
        Outcome::Ok,
    )?;
    let sources: Vec<CatalogSource> = site.report(&["marketplace", "list", "--json"])?;
    let [source] = sources.as_slice() else {
        return Err("expected exactly one catalog".into());
    };
    assert_eq!(source.id().as_str(), "fixture");
    for (args, origin) in [
        (
            &["marketplace", "refresh", "--source", "fixture", "--json"][..],
            Origin::Fetched,
        ),
        (
            &["marketplace", "search", "probe", "--offline", "--json"],
            Origin::Cached,
        ),
        (&["search", "probe", "--offline", "--json"], Origin::Cached),
    ] {
        let rows: Vec<Hit> = site.report(args)?;
        let [hit] = rows.as_slice() else {
            return Err("expected exactly one listing".into());
        };
        assert_eq!(hit.origin, origin);
        assert_eq!(&hit.source, source.id());
        assert_eq!(&hit.publisher, source.publisher());
        assert_eq!(hit.name.as_str(), "probe");
        assert_eq!(hit.version, validation.version);
        assert_eq!(hit.contributions, [server.key.kind]);
        assert_eq!(hit.party, ix_marketplace::ModuleOrigin::Community);
        assert!(hit.review.is_none());
    }
    assert!(
        site.report::<Vec<Listing>>(&["modules", "--json"])?
            .is_empty()
    );
    assert!(
        site.report::<Vec<Outdated>>(&["modules", "--outdated", "--offline", "--json"])?
            .is_empty()
    );
    Ok(())
}

#[cfg(unix)]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PinChange {
    module: ModuleId,
    pinned: bool,
}

#[cfg(unix)]
#[path = "support/approval.rs"]
mod approval;

#[cfg(unix)]
#[trace("FR-115-AC-7", "FR-048-AC-13")]
#[test]
fn a_link_reports_json_after_an_approval_on_the_terminal() -> Test {
    const LINK: &[&str] = &["link", "probe", "--json"];
    let site = Site::new()?;
    site.scaffold()?;
    let declined = approval::answer(site.command(LINK), "n");
    assert_eq!(
        declined.status.code(),
        Some(i32::from(Outcome::Refused.code())),
        "{declined:?}"
    );
    assert!(declined.stdout.is_empty(), "{declined:?}");
    let unchanged: Vec<Listing> = site.report(&["modules", "--json"])?;
    assert!(unchanged.is_empty());

    let linked = approval::answer(site.command(LINK), "y");
    assert!(linked.status.success(), "{linked:?}");
    assert!(!linked.stderr.contains(&b'\x1b'), "{linked:?}");
    let publication: Publication = decode(&linked.stdout)?;
    assert_eq!(publication.phase, CommitPhase::Active);
    let rows: Vec<Listing> = site.report(&["modules", "--json"])?;
    let [row] = rows.as_slice() else {
        return Err("expected one linked module".into());
    };
    assert_eq!(publication.receipts, [row.receipt]);
    Ok(())
}

#[cfg(unix)]
#[trace("FR-188-AC-4", "FR-048-AC-7", "FR-133-AC-1")]
#[test]
fn module_pin_changes_are_json_for_an_installed_module() -> Test {
    let site = Site::new()?;
    site.scaffold()?;
    let linked = approval::answer(site.command(&["link", "probe"]), "y");
    assert!(linked.status.success(), "{linked:?}");

    let rows: Vec<Listing> = site.report(&["modules", "--json"])?;
    let [row] = rows.as_slice() else {
        return Err("expected one active server".into());
    };
    assert_eq!(row.artifact.module, ModuleId::try_new("acme", "probe")?);
    assert!(row.activation.is_some() && row.ineligible.is_none());
    assert!(matches!(row.state, State::Active));

    let authority: Authority = site.report(&["modules", "authority", "--json"])?;
    let [decision] = authority.trust.as_slice() else {
        return Err("expected one trust decision".into());
    };
    assert_eq!(decision.artifact, row.artifact);
    assert_eq!(
        authority.grants,
        [] as [ix_marketplace::lifecycle::GrantDecision; 0]
    );
    for verb in ["pin", "unpin"] {
        let event: PinChange = site.report(&["modules", verb, "acme/probe", "--json"])?;
        assert_eq!(event.module, row.artifact.module);
        assert_eq!(event.pinned, verb == "pin");
        let outdated: Vec<Outdated> =
            site.report(&["modules", "--outdated", "--offline", "--json"])?;
        if verb == "pin" {
            let [Outdated::Pinned { receipt, installed }] = outdated.as_slice() else {
                return Err("expected one pinned module".into());
            };
            assert_eq!(*receipt, row.receipt);
            assert_eq!(installed, &row.artifact);
        } else {
            assert!(outdated.is_empty());
        }
    }
    Ok(())
}

#[test]
#[trace("FR-050-AC-1", "FR-048-AC-7")]
fn builtin_aliases_return_the_same_wire_records_as_the_canonical_routes() -> Test {
    let site = Site::new()?;
    for (alias, canonical, args) in [
        (
            "up",
            "up",
            &["probe", "--from-source", "--offline", "--plan", "--json"][..],
        ),
        ("down", "halt", &["--yes"]),
        ("list", "list", &["--json"]),
    ] {
        let direct = site
            .command(&["--diagnostics-format=json", alias])
            .args(args)
            .env("IX_ORG", "INVALID REGISTRY")
            .output()?;
        let full = site
            .command(&["--diagnostics-format=json", "local", canonical])
            .args(args)
            .env("IX_ORG", "INVALID REGISTRY")
            .output()?;
        assert!(!direct.status.success());
        assert_eq!(direct, full, "{alias}");
        if alias == "list" {
            let report: ix_cluster::LocalReport = decode(&full.stdout)?;
            assert_eq!(report.schema_version, ix_cluster::REPORT_SCHEMA_VERSION);
        } else {
            assert_eq!(full.stdout, b"");
            let error = diagnostic(&full.stderr)?;
            assert_eq!(error.severity, Severity::Error);
            assert_ne!(error.kind, "invalid_invocation");
            assert_ne!(error.kind, "command_not_found");
        }
    }
    Ok(())
}

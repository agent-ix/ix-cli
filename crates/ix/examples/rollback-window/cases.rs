// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic operator roots for the native release qualification.

use super::*;
use std::ffi::OsStr;

#[path = "live.rs"]
mod live;

#[derive(Debug, Eq, PartialEq)]
enum Evidence {
    Directory,
    Link(PathBuf),
    Bytes(Vec<u8>),
}

type Snapshot = BTreeMap<PathBuf, Evidence>;

/// Record directories too: a failed publication must leave no abandoned intent or allocation.
fn snapshot(base: &Path) -> Test<Snapshot> {
    let mut pending = vec![base.to_path_buf()];
    let mut found = BTreeMap::new();
    while let Some(dir) = pending.pop() {
        for entry in dir.read_dir()? {
            let file = entry?.path();
            let kind = file.symlink_metadata()?.file_type();
            let value = if kind.is_symlink() {
                Evidence::Link(fs::read_link(&file)?)
            } else if kind.is_dir() {
                pending.push(file.clone());
                Evidence::Directory
            } else {
                Evidence::Bytes(fs::read(&file)?)
            };
            found.insert(file.strip_prefix(base)?.to_owned(), value);
        }
    }
    Ok(found)
}

const RUN: &[&str] = &["demo", "export", "exit", "7"];
const PROBE: &[&str] = &["demo", "inspect", "window-operation"];
const GRANT: &[&str] = &[
    "modules",
    "grant",
    DEMO,
    "demo",
    "inspect",
    "--operation",
    "ix.local.up@1",
    "--audience",
    "ix-local",
];

fn refused(output: &Output, reason: &str) {
    assert_eq!(
        output.status.code(),
        Some(i32::from(ix_cli_kit::Outcome::Refused.code())),
        "{output:?}"
    );
    assert!(
        output.stdout.is_empty() && String::from_utf8_lossy(&output.stderr).contains(reason),
        "{output:?}"
    );
}

fn same(before: &Output, after: &Output) {
    assert_eq!(before.status, after.status);
    assert_eq!(before.stdout, after.stdout);
    assert_eq!(before.stderr, after.stderr);
}

impl Site<'_> {
    fn record(&self, host: &Path, args: &[&str]) -> Test<Value> {
        let out = self.run(host, args)?;
        success(&out);
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    /// Reader generations expose distinct provenance fields. Match the actual
    /// receipt and activation identities used to dispatch each installed route.
    fn selected(&self, host: &Path) -> Test<Vec<(Value, Value, Value)>> {
        let listed = self.record(host, &["modules", "--json"])?;
        let rows = listed.as_array().ok_or("no installed list")?;
        if rows.is_empty() {
            return Err("linked module missing from inventory".into());
        }
        rows.iter()
            .map(|row| {
                let field = |name: &str| row.get(name).cloned().ok_or("missing receipt identity");
                Ok((field("artifact")?, field("receipt")?, field("activation")?))
            })
            .collect()
    }

    fn observe_args(&self, host: &Path) -> Test<Output> {
        let marker = self.home.join("arguments");
        let result = self.run(
            host,
            &[
                "demo",
                "export",
                "record",
                marker.to_str().ok_or("marker")?,
                "one",
                "two words",
                "--literal",
            ],
        )?;
        success(&result);
        let record = fs::read(&marker)?;
        let environment = record
            .strip_prefix(&b"one\0two words\0--literal\0\n"[..])
            .ok_or("the module received different arguments")?;
        assert!(
            !environment
                .split(|byte| *byte == 0)
                .any(|part| part == b"IX_WINDOW_SENTINEL")
        );
        fs::remove_file(marker)?;
        Ok(result)
    }

    fn launch_probe(&self, host: &Path, root: &str) -> Test<(Output, PathBuf)> {
        let marker = self.home.join("launch-probe");
        let output = self.run(
            host,
            &[
                "--diagnostics-format",
                "json",
                root,
                "export",
                "record",
                marker.to_str().ok_or("marker")?,
            ],
        )?;
        Ok((output, marker))
    }

    fn no_launch(&self, host: &Path, root: &str, reason: &str) -> Test {
        let (output, marker) = self.launch_probe(host, root)?;
        refused(&output, reason);
        assert!(!marker.try_exists()?);
        let records = String::from_utf8(output.stderr)?;
        let last: Value = serde_json::from_str(
            records
                .lines()
                .last()
                .ok_or("missing dispatch diagnostic")?,
        )?;
        assert_eq!(last.get("kind"), Some(&json!(reason)), "{records}");
        Ok(())
    }

    #[implements("FR-214-AC-5", "FR-214-AC-10")]
    fn refused_inventory(&self, host: &Path) -> Test {
        self.invalid_state(host, &["modules", "--json"])
    }

    #[implements("FR-214-AC-5", "FR-214-AC-10")]
    fn invalid_state(&self, host: &Path, args: &[&str]) -> Test {
        let output = self.run(host, &[&["--diagnostics-format", "json"], args].concat())?;
        assert_eq!(
            output.status.code(),
            Some(i32::from(ix_cli_kit::Outcome::Internal.code())),
            "{output:?}"
        );
        assert!(output.stdout.is_empty(), "{output:?}");
        let records = String::from_utf8(output.stderr)?;
        let last: Value =
            serde_json::from_str(records.lines().last().ok_or("missing diagnostic")?)?;
        assert_eq!(last.get("kind"), Some(&json!("state_invalid")), "{records}");
        Ok(())
    }

    fn listen(&self, host: &Path) -> Test {
        let result = self.run(host, RUN)?;
        assert_eq!(result.status.code(), Some(7), "{result:?}");
        Ok(())
    }

    fn refuse(&self, operation: impl FnOnce() -> Test<Output>) -> Test {
        // Probe with the very same invocation before and after a denied switch.
        // A missing selector must remain absent and must not execute anything.
        let active = self.active();
        let observed = if active.is_file() {
            let invocation = self.run(&active, RUN)?;
            let dispatch = (invocation.status.code() == Some(7))
                .then(|| self.observe_args(&active))
                .transpose()?;
            Some((
                invocation,
                self.run(&active, PROBE)?,
                self.run(&active, &["modules", "--json"])?,
                dispatch,
            ))
        } else {
            None
        };
        let before = snapshot(&self.home)?;
        let refusal = operation()?;
        assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
        assert!(refusal.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&refusal.stderr).contains("rollback_incompatible"),
            "{refusal:?}"
        );
        assert_eq!(before, snapshot(&self.home)?);
        if let Some((invocation, operation, listing, dispatch)) = observed {
            same(&listing, &self.run(&active, &["modules", "--json"])?);
            if let Some(arguments) = dispatch {
                same(&arguments, &self.observe_args(&active)?);
            }
            same(&invocation, &self.run(&active, RUN)?);
            same(&operation, &self.run(&active, PROBE)?);
        } else {
            assert!(!active.try_exists()?);
        }
        Ok(())
    }

    fn reject_variant(&self, name: &str) -> Test {
        let prior = snapshot(&self.home)?;
        let output = self.install(name)?;
        assert_eq!(output.status.code(), Some(1));
        assert!(
            output.stdout.is_empty()
                && String::from_utf8_lossy(&output.stderr)
                    .contains("another build of this revision"),
            "{output:?}"
        );
        assert_eq!(prior, snapshot(&self.home)?);
        Ok(())
    }

    fn refused_mutation(&self, args: &[&str]) -> Test {
        let before = snapshot(&self.state())?;
        let output = self.run(
            &self.lab.writer,
            &[&["--diagnostics-format", "json"], args].concat(),
        )?;
        assert_eq!(
            output.status.code(),
            Some(i32::from(ix_cli_kit::Outcome::Refused.code())),
            "{output:?}"
        );
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("rollback_incompatible"),
            "{output:?}"
        );
        assert_eq!(before, snapshot(&self.state())?);
        Ok(())
    }

    fn switch_back(&self) -> Test {
        let current = self.active();
        let before = snapshot(&self.state())?;
        let listed = self.selected(&current)?;
        let authority = self.record(&current, &["modules", "authority", "--json"])?;
        let invocation = self.run(&current, RUN)?;
        let arguments = invocation.status.code() == Some(7);
        let observed = arguments.then(|| self.observe_args(&current)).transpose()?;
        let request = self.run(&current, PROBE)?;
        success(&self.rollback(READER)?);
        pin(&current, READER, "0.1.0")?;
        assert_eq!(listed, self.selected(&current)?);
        assert_eq!(
            authority,
            self.record(&current, &["modules", "authority", "--json"])?
        );
        same(&invocation, &self.run(&current, RUN)?);
        if let Some(prior) = observed {
            same(&prior, &self.observe_args(&current)?);
        }
        same(&request, &self.run(&current, PROBE)?);
        assert_eq!(before, snapshot(&self.state())?);
        Ok(())
    }
}

#[implements("FR-214-AC-4", "FR-214-AC-9", "FR-057-AC-2")]
fn positive(lab: &Lab) -> Test {
    for (name, first, second) in [
        ("binary-only", "writer", "bundled"),
        ("with-catalog", "bundled", "writer"),
    ] {
        let variant = lab.site(name)?;
        success(&variant.install(first)?);
        variant.reject_variant(second)?;
    }
    let site = lab.site("roundtrip")?;
    success(&site.install("reader")?);
    let host = site.active();
    site.link(&host);
    let listing = site.selected(&host)?;
    let original_args = site.observe_args(&host)?;
    let other = lab.site("unrelated-installation")?;
    success(&other.install("reader")?);
    other.link(&other.active());
    let untouched = snapshot(&other.home)?;
    let prior_run = site.run(&host, RUN)?;
    assert_eq!(prior_run.status.code(), Some(7), "{prior_run:?}");
    let before = snapshot(&site.state())?;
    success(&site.install("writer")?);
    assert_eq!(before, snapshot(&site.state())?);
    assert_eq!(listing, site.selected(&host)?);
    same(&prior_run, &site.run(&host, RUN)?);
    same(&original_args, &site.observe_args(&host)?);
    let version = manifest(DEMO, "demo").replace("1.0.0", "1.0.1");
    fs::write(site.home.join("demo/ix-module.toml"), version)?;
    site.link(&host);
    let updated = site.selected(&host)?;
    let old = listing.first().ok_or("old receipt")?;
    let active = updated
        .iter()
        .find(|row| !row.2.is_null())
        .ok_or("no upgraded activation")?;
    assert_eq!(active.0.get("version"), Some(&json!("1.0.1")));
    assert_ne!(active.1, old.1);
    assert_ne!(active.2, old.2);
    refused(&site.run(&host, PROBE)?, "capability_denied");
    site.switch_back()?;
    success(&site.rollback(&lab.revision)?);
    // The operation is admitted but cannot have effects with an empty parameter set.
    site.approve(&host, GRANT);
    assert_eq!(site.run(&host, PROBE)?.stdout, b"\"invalid_parameters\"\n");
    let recorded = site.record(&host, &["modules", "authority", "--json"])?;
    assert_eq!(
        recorded.pointer("/grants/0/binding/receipt"),
        Some(&active.1)
    );
    assert_eq!(
        recorded.pointer("/grants/0/binding/activation"),
        Some(&active.2)
    );
    let grant = recorded
        .pointer("/grants/0/id")
        .ok_or("no operator grant")?
        .to_string();
    site.switch_back()?;
    success(&site.rollback(&lab.revision)?);
    site.approve(&host, &["modules", "revoke", "--grant", &grant]);
    refused(&site.run(&host, PROBE)?, "capability_denied");
    site.switch_back()?;
    success(&site.rollback(&lab.revision)?);
    site.approve(&host, &["modules", "revoke", "--publisher", "agent-ix"]);
    site.no_launch(&host, "demo", "trust_denied")?;
    site.switch_back()?;
    site.no_launch(&host, "demo", "trust_denied")?;

    assert_eq!(snapshot(&other.home)?, untouched);
    writer_first(lab, &site)
}

fn writer_first(lab: &Lab, site: &Site<'_>) -> Test {
    let fresh = lab.site("writer-first")?;
    success(&fresh.install("writer")?);
    let binary = fresh.active();
    success(&fresh.run(&binary, &["config", "set", "theme", "dark"])?);
    fresh.link(&binary);
    fresh.listen(&binary)?;
    fresh.add_catalog()?;
    fresh.refused_mutation(&["install", "agent-ix/other"])?;
    let selection = fresh.selected(&binary)?;
    let prior = fresh.run(&binary, RUN)?;
    let arguments = fresh.observe_args(&binary)?;
    let decisions = fresh.record(&binary, &["modules", "authority", "--json"])?;
    unbound_dependency(&fresh)?;
    let before = snapshot(&fresh.state())?;
    let sibling = snapshot(&site.home)?;
    success(&fresh.install("reader")?);
    assert_eq!(snapshot(&fresh.state())?, before);
    assert_eq!(selection, fresh.selected(&binary)?);
    assert_eq!(
        decisions,
        fresh.record(&binary, &["modules", "authority", "--json"])?
    );
    same(&prior, &fresh.run(&binary, RUN)?);
    same(&arguments, &fresh.observe_args(&binary)?);
    assert_eq!(snapshot(&site.home)?, sibling);
    fresh.listen(&binary)?;
    let settings = fresh.run(&binary, &["config", "get", "theme"])?;
    success(&settings);
    assert!(String::from_utf8_lossy(&settings.stdout).contains("dark"));
    Ok(())
}

/// Resolve the actual locally published dependency while keeping the link and
/// catalog origins distinct. The pinned reader cannot enforce that registration.
#[implements("FR-214-AC-9")]
fn unbound_dependency(site: &Site<'_>) -> Test {
    use ix_marketplace::{
        CatalogCache, InstallScope, Marketplace, ModuleName, ModuleRequest, NativeFetcher,
        ResolutionRequest, SearchMode, TargetPlatform,
    };
    let roots = [ModuleRequest {
        name: ModuleName::try_new("other")?,
        publisher: None,
        version: "*".parse()?,
        source: None,
    }];
    let source = CatalogSources::new(site.state().join("marketplace"));
    let platform = TargetPlatform::try_new(&format!(
        "{}/{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    ))?;
    let lock = Marketplace::try_new(
        source.list()?,
        CatalogCache::new(site.home.join("resolution")),
        NativeFetcher::new(),
    )?
    .resolve(
        ResolutionRequest {
            scope: &InstallScope::user(&site.state())?,
            platform: &platform,
            roots: &roots,
            pins: &[],
        },
        SearchMode::Refresh,
        1,
    )?
    .into_lock();
    let path = site.home.join("external.lock");
    fs::write(&path, lock.encode()?)?;
    let linked = site.home.join("bundle");
    fs::create_dir(&linked)?;
    fs::write(
        linked.join("ix-module.toml"),
        r#"
        manifest_version=1
        id="agent-ix/linked-bundle"
        version="1.0.0"
        [compatibility]
        host="*"
        [[bundles]]
        name="demo-set"
        members=[{module="agent-ix/other",kind="command",name="other"}]
    "#,
    )?;
    let before = snapshot(&site.home)?;
    site.refused_mutation(&[
        "link",
        linked.to_str().ok_or("link path")?,
        "--dependency-lock",
        path.to_str().ok_or("lock path")?,
    ])?;
    assert_eq!(before, snapshot(&site.home)?);
    Ok(())
}

/// Let the historical host resolve, approve and persist a reviewed community
/// release. Take the entire source offline before either host reopens it.
#[implements("FR-214-AC-10")]
fn reviewed_catalog(lab: &Lab) -> Test {
    let site = lab.site("reviewed-community")?;
    success(&site.install("broken")?);
    let source = site.home.join("published");
    fs::create_dir(&source)?;
    package::publish(
        &source,
        &lab.directory.join("demo/bin/demo"),
        &manifest(DEMO, "demo"),
        &[],
    )?;
    let index = source.join("ix-index.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&index)?)?;
    let review = json!({"reviewer":"Morgan","date":"2026-11-11"});
    document
        .pointer_mut("/entries/0")
        .and_then(Value::as_object_mut)
        .ok_or("missing community release")?
        .insert("review".to_owned(), review.clone());
    fs::write(index, serde_json::to_vec(&document)?)?;
    CatalogSources::new(site.state().join("marketplace")).add(package::source(&source)?)?;
    site.approve(&site.active(), &["install", DEMO]);
    fs::rename(&source, site.home.join("offline"))?;

    let before = snapshot(&site.state())?;
    let original = site.selected(&lab.broken)?;
    let mut launch = None;
    for binary in [&lab.broken, &lab.writer] {
        let rows = site.record(binary, &["modules", "--json"])?;
        assert_eq!(rows.pointer("/0/party"), Some(&json!("community")));
        assert_eq!(rows.pointer("/0/review"), Some(&review));
        assert!(rows.pointer("/0/assignments").is_none());
        assert_eq!(original, site.selected(binary)?);
        // The argument recorder runs the installed package and rejects delivery
        // of the unassigned IX_WINDOW_SENTINEL provided by Site::run.
        let output = site.observe_args(binary)?;
        if let Some(previous) = &launch {
            same(previous, &output);
        }
        launch = Some(output);
        assert_eq!(before, snapshot(&site.state())?);
    }
    site.refused_inventory(&lab.reader)?;
    site.refuse(|| site.install("reader"))?;
    Ok(())
}

#[implements("FR-214-AC-5", "FR-214-AC-10")]
fn historical(lab: &Lab) -> Test {
    let old = lab.site("original-receipt")?;
    success(&old.install("reader")?);
    old.link(&old.active());
    old.listen(&lab.reader)?;
    let before = snapshot(&old.state())?;
    old.refused_inventory(&lab.broken)?;
    assert_eq!(snapshot(&old.state())?, before);
    assert_eq!(old.selected(&lab.reader)?, old.selected(&lab.writer)?);
    old.listen(&lab.writer)?;
    old.refuse(|| old.install("broken"))?;
    old.approve(&lab.writer, GRANT);
    assert_eq!(
        old.run(&lab.reader, PROBE)?.stdout,
        b"\"invalid_parameters\"\n"
    );
    old.add_catalog()?;
    let upgraded = manifest(DEMO, "demo").replace("1.0.0", "1.0.1");
    fs::write(old.home.join("demo/ix-module.toml"), upgraded)?;
    old.link(&lab.writer);
    assert_eq!(old.selected(&lab.reader)?, old.selected(&lab.writer)?);
    old.listen(&lab.reader)?;
    old.refused_mutation(&["install", "agent-ix/other"])?;

    reviewed_catalog(lab)?;
    let rich = lab.site("enriched-receipt")?;
    success(&rich.install("broken")?);
    rich.link(&rich.active());
    rich.listen(&lab.broken)?;
    let before = snapshot(&rich.state())?;
    let grants = rich.record(&lab.broken, &["modules", "authority", "--json"])?;
    assert_eq!(
        grants,
        rich.record(&lab.writer, &["modules", "authority", "--json"])?
    );
    rich.refused_inventory(&lab.reader)?;
    let original = rich.selected(&lab.broken)?;
    let reopened = rich.selected(&lab.writer)?;
    assert_eq!(original, reopened);
    let rows = rich.record(&lab.writer, &["modules", "--json"])?;
    assert_eq!(rows.pointer("/0/review"), Some(&Value::Null));
    assert!(rows.pointer("/0/assignments").is_none());
    assert_eq!(rows.pointer("/0/party"), Some(&json!("linked")));
    same(
        &rich.observe_args(&lab.broken)?,
        &rich.observe_args(&lab.writer)?,
    );
    rich.listen(&lab.writer)?;
    assert_eq!(snapshot(&rich.state())?, before);
    rich.refuse(|| rich.install("reader"))?;
    // Reverse the selection in its own home. The earlier negative control stays intact.
    let retained = lab.site("newest-facing-reader")?;
    success(&retained.install("reader")?);
    success(&retained.install("writer")?);
    retained.link(&lab.broken);
    retained.listen(&lab.writer)?;
    retained.refuse(|| retained.rollback(READER))?;
    retained.listen(&retained.active())?;
    rich.listen(&rich.active())?;
    Ok(())
}

#[implements("FR-214-AC-5", "FR-214-AC-11")]
fn damaged(lab: &Lab) -> Test {
    let unknown = lab.site("unrecognized-target")?;
    success(&unknown.install("reader")?);
    unknown.link(&unknown.active());
    unknown.refuse(|| unknown.install("broken"))?;
    let false_declaration = lab.site("writer-mismatch")?;
    success(&false_declaration.install("reader")?);
    false_declaration.link(&false_declaration.active());
    let candidate = lab.directory.join("incorrect-report");
    fs::create_dir(&candidate)?;
    let writer = lab.directory.join("writer");
    let path = writer
        .read_dir()?
        .filter_map(Result::ok)
        .map(|file| file.path())
        .find(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path.file_name() != Some(OsStr::new("candidate.json"))
        })
        .ok_or("writer report missing")?;
    let mut report: Value = serde_json::from_slice(&fs::read(&path)?)?;
    *report
        .pointer_mut("/state_formats/module-generations")
        .ok_or("missing declaration")? = json!(0);
    let archive = report
        .pointer("/archive/file")
        .and_then(Value::as_str)
        .ok_or("no archive")?;
    fs::hard_link(writer.join(archive), candidate.join(archive))?;
    fs::write(
        candidate.join(path.file_name().ok_or("no record")?),
        serde_json::to_vec(&report)?,
    )?;
    false_declaration.refuse(|| false_declaration.install("incorrect-report"))?;
    let metadata = lab.site("unsupported-format")?;
    success(&metadata.install("reader")?);
    success(&metadata.install("writer")?);
    let record = metadata
        .home
        .join("native/revisions")
        .join(READER)
        .join("record.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&record)?)?;
    document
        .as_object_mut()
        .ok_or("invalid reader record")?
        .insert("state_formats".to_owned(), json!({"module-generations":0}));
    fs::write(&record, serde_json::to_vec_pretty(&document)?)?;
    metadata.refuse(|| metadata.rollback(READER))?;
    malformed_receipt(lab)?;
    damaged_project(lab)?;
    retained_generation(lab)?;
    damaged_authority(lab)?;
    withdrawn(lab)
}

#[implements("FR-214-AC-5")]
fn malformed_receipt(lab: &Lab) -> Test {
    let invalid = lab.site("malformed-receipt")?;
    success(&invalid.install("reader")?);
    invalid.link(&invalid.active());
    success(&invalid.install("writer")?);
    let (path, mut current) = live::generation(&invalid.state(), None)?;
    live::damage_verification(&mut current)?;
    fs::write(path, serde_json::to_vec(&current)?)?;
    let before = snapshot(&invalid.state())?;
    invalid.refused_inventory(&lab.reader)?;
    invalid.refused_inventory(&lab.writer)?;
    assert_eq!(snapshot(&invalid.state())?, before);
    invalid.refuse(|| invalid.rollback(READER))?;

    Ok(())
}

#[implements("FR-214-AC-5")]
fn damaged_project(lab: &Lab) -> Test {
    let missing = lab.site("missing-active")?;
    success(&missing.install("reader")?);
    success(&missing.install("writer")?);
    missing.link(&missing.active());
    fs::remove_file(missing.active())?;
    missing.refuse(|| missing.rollback(READER))?;
    missing.refuse(|| missing.install("reader"))?;
    let malformed = lab.site("retained")?;
    let elsewhere = malformed.home.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    success(&malformed.install("reader")?);
    let mut link = command(&elsewhere, &malformed.active());
    link.env("IX_CONFIG_ROOT", malformed.state())
        .arg("link")
        .arg(lab.directory.join("demo"))
        .arg("--project");
    success(&approval::answer(link, "y"));
    success(&malformed.install("writer")?);
    let (generation, current) = live::generation(&malformed.state(), Some(&elsewhere))?;
    live::demo_receipt(&current)?;
    fs::write(generation, b"{")?;
    malformed.refuse(|| malformed.rollback(READER))?;

    Ok(())
}

/// Both inventories can read the new activation. A damaged prior publication
/// still prevents deactivation of the host that enforces the rollback window.
#[implements("FR-214-AC-5", "FR-214-AC-11")]
fn retained_generation(lab: &Lab) -> Test {
    let site = lab.site("inactive-generation")?;
    success(&site.install("reader")?);
    site.link(&site.active());
    let (retained, prior) = live::generation(&site.state(), None)?;
    live::demo_receipt(&prior)?;
    success(&site.install("writer")?);
    let upgraded = manifest(DEMO, "demo").replace("1.0.0", "1.0.1");
    fs::write(site.home.join("demo/ix-module.toml"), upgraded)?;
    site.link(&site.active());
    let (current, generation) = live::generation(&site.state(), None)?;
    live::demo_receipt(&generation)?;
    assert_ne!(current, retained);
    let selected = site.selected(&lab.writer)?;
    fs::write(&retained, b"{")?;
    for host in [&lab.reader, &lab.writer] {
        assert_eq!(site.selected(host)?, selected);
        site.listen(host)?;
    }
    site.refuse(|| site.rollback(READER))
}

#[implements("FR-214-AC-5", "FR-214-AC-11")]
fn damaged_authority(lab: &Lab) -> Test {
    let site = lab.site("malformed-authority")?;
    success(&site.install("reader")?);
    site.link(&site.active());
    success(&site.install("writer")?);
    let path = site.state().join("module-lifecycle/v1/authority.json");
    let original = fs::read(&path)?;
    site.listen(&site.active())?;
    fs::write(&path, b"{}")?;
    for host in [&lab.reader, &lab.writer] {
        site.invalid_state(host, &["modules", "authority", "--json"])?;
    }
    site.refuse(|| site.rollback(READER))?;
    fs::write(path, original)?;
    site.listen(&site.active())
}

/// Distinguish the catalog decision from an unrelated loss of artifact trust.
#[implements("FR-214-AC-10")]
fn other_activation(inventory: &Value, expected: &Value) -> Test<(Value, Value, Value)> {
    let [row] = inventory
        .as_array()
        .ok_or("expected an inventory")?
        .as_slice()
    else {
        return Err("expected only the catalog module".into());
    };
    if row.pointer("/artifact/module").and_then(Value::as_str) != Some("agent-ix/other")
        || row.get("ineligible") != Some(expected)
    {
        return Err(
            format!("expected agent-ix/other with ineligible={expected}, got {row}").into(),
        );
    }
    let field = |name: &str| {
        row.get(name)
            .filter(|value| !value.is_null())
            .cloned()
            .ok_or("missing selected identity")
    };
    Ok((field("artifact")?, field("receipt")?, field("activation")?))
}

#[implements("FR-214-AC-5", "FR-214-AC-10")]
fn withdrawn(lab: &Lab) -> Test {
    let catalog = lab.site("enriched-catalog")?;
    success(&catalog.install("reader")?);
    success(&catalog.install("writer")?);
    catalog.add_catalog()?;
    catalog.approve(&lab.broken, &["install", "agent-ix/other"]);
    let inventory = || catalog.record(&lab.writer, &["modules", "--json"]);
    let installed = other_activation(&inventory()?, &Value::Null)?;
    let (allowed, marker) = catalog.launch_probe(&lab.writer, "other")?;
    success(&allowed);
    // The empty argument list ends at the newline. Environment names follow it.
    assert!(fs::read(&marker)?.starts_with(b"\n"));
    fs::remove_file(&marker)?;
    let index = lab.directory.join("ix-index.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&index)?)?;
    let digest = document
        .pointer("/entries/0/release/artifacts/0/digest")
        .ok_or("no digest")?
        .clone();
    let decision = json!({
        "module": "agent-ix/other", "version": "1.0.0", "digests": [digest],
        "status": "blocked", "revision": 1, "reason": "qualification block"
    });
    document
        .as_object_mut()
        .ok_or("invalid fixture document")?
        .insert("withdrawals".to_owned(), json!([decision]));
    fs::write(&index, serde_json::to_vec(&document)?)?;
    success(&catalog.run(&lab.broken, &["search", "other", "--refresh", "--json"])?);
    // Inventory reports the withdrawal. An already ineligible command root
    // is refused by the registry before dispatch can inspect a live route.
    assert_eq!(
        other_activation(&inventory()?, &json!("release_withdrawn"))?,
        installed
    );
    catalog.no_launch(&lab.writer, "other", "trust_denied")?;
    let directory = catalog.state().join("marketplace");
    let ledger = directory
        .read_dir()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("withdrawals-"))
        })
        .ok_or("no durable decision")?;
    let isolated = lab.site("ledger-only")?;
    success(&isolated.install("reader")?);
    success(&isolated.install("writer")?);
    isolated.link(&isolated.active());
    isolated.add_catalog()?;
    fs::create_dir_all(isolated.state().join("marketplace"))?;
    fs::hard_link(
        &ledger,
        isolated
            .state()
            .join("marketplace")
            .join(ledger.file_name().ok_or("ledger")?),
    )?;
    for host in [&lab.writer, &lab.reader] {
        for args in [
            &["config", "doctor"][..],
            &["marketplace", "list"],
            &["modules"],
            &["modules", "authority"],
        ] {
            success(&isolated.run(host, args)?);
        }
    }
    isolated.refuse(|| isolated.rollback(READER))?;
    catalog.refuse(|| catalog.rollback(READER))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    #[test]
    #[trace("FR-214-AC-10")]
    fn a_generic_trust_refusal_is_not_evidence_of_a_withdrawal() -> Test {
        let mut rows = json!([{
            "artifact": {"module":"agent-ix/other","version":"1.0.0"},
            "receipt": 1, "activation": 2, "ineligible": null
        }]);
        let selected = other_activation(&rows, &Value::Null)?;
        let blocked = json!("release_withdrawn");
        *rows.pointer_mut("/0/ineligible").ok_or("missing status")? = json!("trust_denied");
        assert!(other_activation(&rows, &blocked).is_err());
        *rows.pointer_mut("/0/ineligible").ok_or("missing status")? = blocked.clone();
        assert_eq!(other_activation(&rows, &blocked)?, selected);
        *rows
            .pointer_mut("/0/activation")
            .ok_or("missing activation")? = json!(3);
        assert_ne!(other_activation(&rows, &blocked)?, selected);
        Ok(())
    }
}

#[implements(
    "FR-214-AC-4",
    "FR-214-AC-5",
    "FR-214-AC-9",
    "FR-214-AC-10",
    "FR-214-AC-11",
    "FR-057-AC-2"
)]
pub(super) fn qualify(lab: &Lab) -> Test {
    historical(lab)?;
    positive(lab)?;
    damaged(lab)?;
    println!("Pinned native rollback qualification passed.");
    Ok(())
}

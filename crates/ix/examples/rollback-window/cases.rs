// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic operator roots for the native release qualification.

use super::*;
use std::ffi::OsStr;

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
const PROBE: &[&str] = &["demo", "inspect", "broker-request=ix.local.up"];
const DENIED: &[u8] = b"\"capability_denied\"\n";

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

    fn listen(&self, host: &Path) -> Test {
        let result = self.run(host, RUN)?;
        assert_eq!(result.status.code(), Some(7), "{result:?}");
        Ok(())
    }

    fn refuse(&self, operation: impl FnOnce() -> Test<Output>) -> Test {
        let before = snapshot(&self.home)?;
        let refusal = operation()?;
        assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
        assert!(refusal.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&refusal.stderr).contains("rollback_incompatible"),
            "{refusal:?}"
        );
        assert_eq!(before, snapshot(&self.home)?);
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
        let listed = self.record(&current, &["modules", "--json"])?;
        let authority = self.record(&current, &["modules", "authority", "--json"])?;
        let invocation = self.run(&current, RUN)?;
        let request = self.run(&current, PROBE)?;
        success(&self.rollback(READER)?);
        pin(&current, READER, "0.1.0")?;
        assert_eq!(listed, self.record(&current, &["modules", "--json"])?);
        assert_eq!(
            authority,
            self.record(&current, &["modules", "authority", "--json"])?
        );
        same(&invocation, &self.run(&current, RUN)?);
        same(&request, &self.run(&current, PROBE)?);
        assert_eq!(before, snapshot(&self.state())?);
        Ok(())
    }
}

#[implements("FR-214-AC-4", "FR-214-AC-9", "FR-057-AC-2")]
fn positive(lab: &Lab) -> Test {
    let site = lab.site("roundtrip")?;
    success(&site.install("reader")?);
    let host = site.active();
    site.link(&host);
    let listing = site.record(&host, &["modules", "--json"])?;
    let prior_run = site.run(&host, RUN)?;
    assert_eq!(prior_run.status.code(), Some(7), "{prior_run:?}");
    let before = snapshot(&site.state())?;
    success(&site.install("writer")?);
    assert_eq!(before, snapshot(&site.state())?);
    assert_eq!(listing, site.record(&host, &["modules", "--json"])?);
    same(&prior_run, &site.run(&host, RUN)?);
    // The operation is admitted but cannot have effects with an empty parameter set.
    site.approve(
        &host,
        &[
            "modules",
            "grant",
            DEMO,
            "demo",
            "inspect",
            "--operation",
            "ix.local.up@1",
            "--audience",
            "ix-local",
        ],
    );
    assert_eq!(site.run(&host, PROBE)?.stdout, b"\"invalid_parameters\"\n");
    let recorded = site.record(&host, &["modules", "authority", "--json"])?;
    let grant = recorded
        .pointer("/grants/0/id")
        .ok_or("no operator grant")?
        .to_string();
    site.switch_back()?;
    success(&site.rollback(&lab.revision)?);
    site.approve(&host, &["modules", "revoke", "--grant", &grant]);
    assert_eq!(site.run(&host, PROBE)?.stdout, DENIED);
    site.switch_back()?;
    success(&site.rollback(&lab.revision)?);
    site.approve(&host, &["modules", "revoke", "--publisher", "agent-ix"]);
    let blocked = site.run(&host, &[&["--diagnostics-format", "json"], RUN].concat())?;
    assert!(
        blocked.stdout.is_empty()
            && String::from_utf8_lossy(&blocked.stderr).contains("trust_denied"),
        "{blocked:?}"
    );
    site.switch_back()?;

    let fresh = lab.site("writer-first")?;
    success(&fresh.install("writer")?);
    let binary = fresh.active();
    success(&fresh.run(&binary, &["config", "set", "theme", "dark"])?);
    fresh.link(&binary);
    fresh.listen(&binary)?;
    fresh.refused_mutation(&["install", "agent-ix/other"])?;
    success(&fresh.install("reader")?);
    fresh.listen(&binary)?;
    let settings = fresh.run(&binary, &["config", "get", "theme"])?;
    success(&settings);
    assert!(String::from_utf8_lossy(&settings.stdout).contains("dark"));
    Ok(())
}

#[implements("FR-214-AC-5", "FR-214-AC-10")]
fn historical(lab: &Lab) -> Test {
    let old = lab.site("original-receipt")?;
    success(&old.install("reader")?);
    old.link(&old.active());
    old.listen(&lab.reader)?;
    let before = snapshot(&old.state())?;
    let failed = old.run(&lab.broken, &["modules"])?;
    assert!(
        !failed.status.success() && !failed.stderr.is_empty(),
        "{failed:?}"
    );
    assert_eq!(snapshot(&old.state())?, before);
    old.listen(&lab.writer)?;
    old.refuse(|| old.install("broken"))?;

    let rich = lab.site("enriched-receipt")?;
    success(&rich.install("broken")?);
    rich.link(&rich.active());
    rich.listen(&lab.broken)?;
    let before = snapshot(&rich.state())?;
    let failed = rich.run(&lab.reader, &["modules"])?;
    assert!(
        !failed.status.success() && !failed.stderr.is_empty(),
        "{failed:?}"
    );
    let original = rich.record(&lab.broken, &["modules", "--json"])?;
    let reopened = rich.record(&lab.writer, &["modules", "--json"])?;
    assert_eq!(original, reopened);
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
    let records = snapshot(&malformed.state())?;
    let generation = records
        .keys()
        .find(|file| {
            file.parent().and_then(Path::file_name) == Some(OsStr::new("generations"))
                && fs::read(malformed.state().join(file))
                    .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(DEMO))
        })
        .ok_or("missing project receipt")?;
    fs::write(malformed.state().join(generation), b"{")?;
    malformed.refuse(|| malformed.rollback(READER))?;

    let catalog = lab.site("enriched-catalog")?;
    success(&catalog.install("reader")?);
    success(&catalog.install("writer")?);
    catalog.approve(&lab.broken, &["install", "agent-ix/other"]);
    let index = lab.directory.join("ix-index.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&index)?)?;
    let digest = document
        .pointer("/entries/0/release/artifacts/0/digest")
        .ok_or("no digest")?
        .clone();
    document.as_object_mut().ok_or("invalid fixture document")?.insert("withdrawals".to_owned(),json!([{"module":"agent-ix/other","version":"1.0.0","digests":[digest],"status":"blocked","revision":1,"reason":"qualification block"}]));
    fs::write(&index, serde_json::to_vec(&document)?)?;
    success(&catalog.run(&lab.broken, &["search", "other", "--refresh", "--json"])?);
    let blocked = catalog.run(&lab.writer, &["other", "export", "exit", "7"])?;
    assert!(
        blocked.stdout.is_empty()
            && String::from_utf8_lossy(&blocked.stderr).contains("qualification block"),
        "{blocked:?}"
    );
    catalog.refuse(|| catalog.rollback(READER))?;
    Ok(())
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

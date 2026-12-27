// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local, pre-window catalog evidence only. Keep the real catalog and the
//! synthetic two-reporter exercise separate. Never substitute the current host.

use std::os::unix::fs::PermissionsExt as _;

use sha2::{Digest, Sha256};

use super::{
    Command, Distribution, Error, Path, PathBuf, Test, Value, approval, fs, success, trace,
};

const RUNNER_SHA: &str = "c48023195b99247c0807b675fdb8dddd7c3878a2db6696adabafe9a829cce1f3";
const FLOW_REVISION: &str = "81c0e8d630799e1813d2014f6e19e9c01cb8b3f6";
const REVIEWED_HOST: &str = "db77890bc777b808e392ce7de83f141b8191bee7";

pub(super) fn inputs() -> Result<PathBuf, Box<dyn Error>> {
    let root = PathBuf::from(
        std::env::var_os("IX_TEST_STARTER")
            .ok_or("set IX_TEST_STARTER to the local AGE-2377 evidence directory containing ix")?,
    );
    if !root.is_absolute() {
        return Err("IX_TEST_STARTER must be absolute".into());
    }
    Ok(root.canonicalize()?)
}

pub(super) fn qualify_host(host: &Path) -> Test {
    let output = success(
        Command::new(host)
            .env_clear()
            .args(["version", "--json"])
            .output()?,
    );
    let identity: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        identity.get("revision").and_then(Value::as_str),
        Some(REVIEWED_HOST),
        "required pre-window host db77890: {identity}"
    );
    assert_eq!(
        identity.get("source_state").and_then(Value::as_str),
        Some("clean")
    );
    Ok(())
}

/// The `flow` package of the recorded sets starts an `ix-flow` from `PATH`, so the replay
/// puts their locked runner there. The sets are no evidence for FR-173.
fn stage_runner(source: &Path, destination: &Path) -> Test {
    let expected = fs::read(source)?;
    assert_eq!(
        hex::encode(Sha256::digest(&expected)),
        RUNNER_SHA,
        "expected locked ix-flow at {FLOW_REVISION}"
    );
    let mode = fs::metadata(source)?.permissions().mode();
    assert_ne!(mode & 0o111, 0);
    let size = fs::copy(source, destination)?;
    assert_eq!(fs::read(destination)?, expected);
    assert_eq!(fs::metadata(destination)?.permissions().mode(), mode);
    eprintln!(
        "bin/ix-flow linux/x86_64 {FLOW_REVISION} {size} bytes sha256:{}",
        hex::encode(Sha256::digest(&expected))
    );
    Ok(())
}

struct Generation {
    directory: &'static str,
    starter: &'static str,
    quoin: &'static str,
    catalog_sha: &'static str,
}

// These descriptors were assembled locally. The native versions correspond
// to what each reviewed program printed, including its prerelease suffix.
const A: Generation = Generation {
    directory: "a/ix-catalog",
    starter: "0.0.138+local.g603f0d612",
    quoin: "0.53.0-138-g603f0d612",
    catalog_sha: "28da08225042ee772a8769346fc9e84426040710d23f5191306a15752a1a2b56",
};
const B: Generation = Generation {
    directory: "b/ix-catalog",
    starter: "0.0.155+local.ga05c4e3b8",
    quoin: "0.53.0-155-ga05c4e3b8",
    catalog_sha: "3cfcfc93182043127803ce57c0bc5181b1eb43ef3da737511024fcad99c92753",
};

impl Generation {
    /// Stage only the files named by the reviewed index. Preserve old archives
    /// on update and replace the index only after all four digests agree.
    fn stage(&self, root: &Path, site: &Distribution) -> Test {
        let input = root.join(self.directory);
        let published = fs::read(input.join("ix-index.json"))?;
        assert_eq!(hex::encode(Sha256::digest(&published)), self.catalog_sha);
        let index: Value = serde_json::from_slice(&published)?;
        let rows = index
            .get("entries")
            .and_then(Value::as_array)
            .ok_or("no entries")?;
        assert_eq!(rows.len(), 4);
        let catalog = site.bin.join("ix-catalog");
        for row in rows {
            let archive = row.pointer("/release/artifacts/0").ok_or("no archive")?;
            let name = archive
                .get("location")
                .and_then(Value::as_str)
                .ok_or("no file")?;
            assert_eq!(
                Path::new(name).file_name(),
                Some(std::ffi::OsStr::new(name))
            );
            let bytes = fs::read(input.join(name))?;
            let actual = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
            assert_eq!(
                archive.get("digest").and_then(Value::as_str),
                Some(actual.as_str())
            );
            fs::write(catalog.join(name), bytes)?;
        }
        fs::write(catalog.join("ix-index.json"), published)?;
        Ok(())
    }

    fn installed(&self, site: &Distribution) -> Test {
        let mut rows: Vec<Value> = serde_json::from_str(&site.run(&["modules", "--json"])?)?;
        rows.retain(|row| row.get("activation").is_some_and(|id| !id.is_null()));
        assert_eq!(rows.len(), 4);
        for (name, version) in [
            ("flow", "0.1.0"),
            ("quire", "0.59.0"),
            ("quoin", self.quoin),
            ("starter", self.starter),
        ] {
            assert!(
                rows.iter().any(
                    |row| row.pointer("/artifact/module").and_then(Value::as_str)
                        == Some(&format!("agent-ix/{name}"))
                        && row.pointer("/artifact/version").and_then(Value::as_str)
                            == Some(version)
                ),
                "{rows:?}"
            );
        }
        assert_eq!(site.run(&["flow", "--version"])?.trim(), "0.3.5");
        assert_eq!(
            site.run(&["quire", "--version"])?.trim(),
            "quire 0.59.0 (engine 0.73.1)"
        );
        assert_eq!(site.run(&["quoin", "--version"])?.trim(), self.quoin);
        Ok(())
    }
}

#[test]
#[trace("FR-187-AC-2", "FR-187-AC-3")]
#[ignore = "pre-window replay only: supply IX_TEST_STARTER/{ix,ix-flow,a/ix-catalog,b/ix-catalog} with the exact inputs from AGE-2377"]
fn native_catalog_sets_restore_the_reviewed_commands() -> Test {
    let root = inputs()?;
    let site = Distribution::new(Some(&root))?;
    stage_runner(&root.join("ix-flow"), &site.bin.join("ix-flow"))?;
    A.stage(&root, &site)?;
    success(
        site.command(&["install", "agent-ix/starter", "--offline"])
            .env(
                "IX_APPROVED_RELEASE",
                format!("agent-ix/starter@{}", A.starter),
            )
            .stdin(std::process::Stdio::null())
            .output()?,
    );
    A.installed(&site)?;
    B.stage(&root, &site)?;
    let output = success(approval::answer(
        site.command(&["update", "--modules", "--offline"]),
        "y",
    ));
    B.installed(&site)?;
    let report = String::from_utf8(output.stdout)?;
    let line = report
        .lines()
        .find_map(|line| line.trim().strip_prefix("ix rollback "))
        .ok_or("missing receipt plan")?;
    let args: Vec<_> = std::iter::once("rollback")
        .chain(line.split_whitespace())
        .collect();
    success(approval::answer(site.command(&args), "y"));
    A.installed(&site)
}

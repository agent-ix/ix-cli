// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The private plan, sample signatures and record tools used by the cluster test.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{Lab, Test, run, text};

const CLUSTER: &str = "AST-CONTROL-CLUSTER";
const SIGNER: &str = "PERSON-LIV-MARKEN";
const PLAN: &str = "north-reach-recovery";
const KEY: &str = "BKP-SIGNING-KEY.md";
const DATA: &str = "BKP-CONTROL-RECORDS.md";

pub(super) struct Measurement {
    pub started: String,
    pub ended: String,
    pub old: String,
    pub new: String,
    pub loss: Duration,
    pub elapsed: Duration,
    pub finished: Vec<Option<String>>,
}

/// Compare the observed time, then round up for the signed whole-minute field.
pub(super) fn minutes_within(actual: Duration, limit: u64) -> Test<u64> {
    let seconds = limit.checked_mul(60).ok_or("invalid recovery limit")?;
    if actual > Duration::from_secs(seconds) {
        return Err(format!("recovery took {actual:?}, target {limit} minutes").into());
    }
    Ok(u64::try_from(actual.as_nanos().div_ceil(60_000_000_000))?.max(1))
}

pub(super) fn utc() -> Test<String> {
    text(
        Command::new("date")
            .env_clear()
            .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"]),
    )
}

fn files(root: &Path) -> Test<Vec<PathBuf>> {
    let mut all = Vec::new();
    for entry in root.read_dir()? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            all.push(entry.path());
        } else if entry.file_type()?.is_dir() {
            all.extend(files(&entry.path())?);
        } else {
            return Err("unexpected plan entry".into());
        }
    }
    all.sort();
    Ok(all)
}

fn digest(plan: &Path) -> Test<String> {
    let mut hash = Sha256::new();
    for path in files(plan)? {
        hash.update(b"/");
        hash.update(path.strip_prefix(plan)?.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(fs::read(path)?);
        hash.update([0]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn id(address: &str) -> Test<&str> {
    address
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing record ID".into())
}

/// Bind this fixed exercise to its actual two plans and reject another order or backup.
pub(super) fn order<'a>(repo: &str, plan: &'a Value, corrected: bool) -> Test<Vec<&'a Value>> {
    let rows = plan["restore_order"].as_array().ok_or("restore order")?;
    assert_eq!(plan["prerequisites"].as_array().map(Vec::len), Some(0));
    let sequence = [
        CLUSTER,
        "AST-SIGNING-KEY",
        "AST-CONTROL-RECORDS",
        "AST-CONTROL-SERVICE",
        "AST-TURBINE-LINK",
    ];
    assert_eq!(rows.len(), sequence.len());
    let mut steps = Vec::new();
    for expected in sequence {
        let row = rows
            .iter()
            .find(|row| row["system"] == format!("ix://{repo}/{expected}"))
            .ok_or_else(|| format!("no step for {expected}"))?;
        assert_eq!(
            row["last_good_backup"].is_object(),
            corrected || expected != "AST-SIGNING-KEY",
            "{expected} plan: {row}"
        );
        let rank = row["order"].as_u64().ok_or("step without a rank")?;
        assert!(
            steps
                .iter()
                .all(|prior: &&Value| prior["order"].as_u64() <= Some(rank))
        );
        steps.push(row);
    }
    Ok(steps)
}

impl Lab {
    pub(super) fn plan(&self, corrected: bool) -> Test<PathBuf> {
        let folder = self.path(if corrected {
            "corrected"
        } else {
            "unprotected"
        });
        fs::create_dir(&folder)?;
        for name in ["north-reach-wind", PLAN] {
            run(self
                .cmd("cp")
                .arg("-R")
                .arg(self.kit("records").join(name))
                .arg(&folder))?;
        }
        if !corrected {
            let backups = folder.join(PLAN).join("backups");
            fs::remove_file(backups.join(KEY))?;
            fs::copy(
                self.kit("records/north-reach-recovery-first").join(DATA),
                backups.join(DATA),
            )?;
        }
        Ok(folder)
    }
    fn tool(&self, name: &str, args: &[&str], folder: &Path) -> Test<Command> {
        let mut command = self.cmd(self.inputs.join("bin").join(name));
        command
            .args(args)
            .args(["--repo", &format!("{}={}", self.repo, folder.display())]);
        let mut modules =
            fs::read_dir(self.inputs.join("modules"))?.collect::<std::io::Result<Vec<_>>>()?;
        modules.sort_by_key(fs::DirEntry::file_name);
        assert_eq!(modules.len(), 12);
        for entry in modules {
            assert!(entry.file_type()?.is_dir());
            command.arg("--module").arg(entry.path());
        }
        Ok(command)
    }
    pub(super) fn query(&self, folder: &Path, evidence: bool) -> Test<Value> {
        let name = if evidence {
            "recovery-evidence"
        } else {
            "recovery"
        };
        let mut c = self.tool("quoin", &[name, CLUSTER], folder)?;
        if evidence {
            c.arg("--signers")
                .arg(self.evidence.join("allowed_signers"));
        }
        let answer = run(c.arg("--as-of").arg(utc()?))?;
        let report: Value = serde_json::from_slice(&answer)?;
        let label = folder.file_name().ok_or("plan name")?.to_string_lossy();
        fs::write(self.evidence.join(format!("{label}-{name}.json")), answer)?;
        Ok(report)
    }
    pub(super) fn refresh(&self, folder: &Path, plan: &Value) -> Test {
        let day = text(self.cmd("date").args(["-u", "+%F"]))?;
        for backup in plan["restore_order"]
            .as_array()
            .ok_or("systems")?
            .iter()
            .filter_map(|s| s["last_good_backup"]["record"].as_str())
        {
            let file = folder
                .join(PLAN)
                .join("backups")
                .join(format!("{}.md", id(backup)?));
            let source = fs::read_to_string(&file)?;
            let checked = source
                .lines()
                .find(|line| line.starts_with("checked_on: "))
                .ok_or("checked_on")?;
            fs::write(
                file,
                source.replacen(checked, &format!("checked_on: {day}"), 1),
            )?;
        }
        Ok(())
    }

    pub(super) fn signer(&self) -> Test {
        let key = self.path("exercise-key");
        run(self
            .cmd("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "exercise", "-f"])
            .arg(&key))?;
        let public = text(self.cmd("ssh-keygen").args(["-y", "-f"]).arg(&key))?;
        let space = format!("quoin-recovery-drill:ix://{}/{CLUSTER}", self.repo);
        fs::write(
            self.evidence.join("allowed_signers"),
            format!("{SIGNER} namespaces=\"{space}\" {public}\n"),
        )?;
        Ok(())
    }
    pub(super) fn sign(
        &self,
        folder: &Path,
        steps: &[&Value],
        measurement: &Measurement,
        prior: Option<&str>,
    ) -> Test<String> {
        let name = format!("DRL-{}", measurement.started.replace(['-', ':'], ""));
        let body = self.record(&name, folder, steps, measurement, prior)?;
        let unsigned = self.path(&format!("{name}.md"));
        let space = format!("quoin-recovery-drill:ix://{}/{CLUSTER}", self.repo);
        fs::write(&unsigned, &body)?;
        run(self
            .cmd("ssh-keygen")
            .args(["-Y", "sign", "-q", "-f"])
            .arg(self.path("exercise-key"))
            .args(["-n", &space])
            .arg(&unsigned))?;
        let signature = unsigned.with_extension("md.sig");
        run(self
            .cmd("ssh-keygen")
            .args(["-Y", "verify", "-q", "-f"])
            .arg(self.evidence.join("allowed_signers"))
            .args(["-I", SIGNER, "-n", &space, "-s"])
            .arg(&signature)
            .stdin(File::open(&unsigned)?))?;
        let block = fs::read_to_string(signature)?;
        fs::write(
            self.evidence.join(format!("{name}.md")),
            format!(
                "{body}\n## Signature\n\n```text\n{}\n```\n",
                block.trim_end()
            ),
        )?;
        Ok(name)
    }

    pub(super) fn evidence(&self, first: &str, second: &str) -> Test {
        fs::remove_file(self.path("exercise-key"))?;
        let corrected = self.path("corrected");
        let drills = corrected.join("drills");
        fs::create_dir_all(&drills)?;
        for name in [first, second] {
            let file = format!("{name}.md");
            fs::copy(self.evidence.join(&file), drills.join(&file))?;
        }
        let mut validate = self.tool(
            "quire",
            &[
                "validate",
                "--okf",
                "--strict",
                "--vault",
                "--severity",
                "trace:archetype-matches-nothing=off",
                "--severity",
                "trace:critical-system-without-passed-drill=off",
            ],
            &corrected,
        )?;
        let output = run(&mut validate)?;
        fs::write(self.evidence.join("validation.txt"), output)?;
        let mut report = self.query(&corrected, true)?;
        assert_eq!(
            report["counted"]["record"],
            format!("ix://{}/{second}", self.repo)
        );
        for (name, result, counts) in [(first, "failed", false), (second, "passed", true)] {
            let entry = report["drills"]
                .as_array()
                .ok_or("drills")?
                .iter()
                .find(|drill| drill["record"] == format!("ix://{}/{name}", self.repo))
                .ok_or("missing signed drill")?;
            assert_eq!(entry["signed_by"], SIGNER);
            assert_eq!(entry["result"], result);
            assert_eq!(entry["counts"], counts);
        }
        report["sample_key"] = Value::Bool(true);
        fs::write(
            self.evidence.join("evidence.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        Ok(())
    }
}

impl Lab {
    #[expect(
        clippy::too_many_lines,
        reason = "one function writes the record in the order of its sections"
    )]
    fn record(
        &self,
        name: &str,
        folder: &Path,
        steps: &[&Value],
        times: &Measurement,
        prior: Option<&str>,
    ) -> Test<String> {
        use std::fmt::Write as _;
        let cluster = steps.first().ok_or("cluster")?;
        let target = &cluster["recovery_targets"][0];
        let downtime = minutes_within(
            times.elapsed,
            target["max_downtime_minutes"]
                .as_u64()
                .ok_or("downtime target")?,
        )?;
        let loss = minutes_within(
            times.loss,
            target["max_data_loss_minutes"]
                .as_u64()
                .ok_or("loss target")?,
        )?;
        let passed = prior.is_some();
        let days = target["test_interval_days"]
            .as_u64()
            .ok_or("test interval")?;
        let end = text(self.cmd("date").args([
            "-u",
            "-d",
            &format!("{} +{days} days", times.ended),
            "+%F",
        ]))?;
        let mut record = format!(
            "---\nid: {name}\ntitle: \"Control service recovery exercise\"\ntype: recovery_drill\nobject: recovery_drill\nrecord_source: exercise\nenvironment: \"local Kubernetes cluster {}\"\nstarted: {}\nended: {}\nresult: {}\nmeasured_downtime_minutes: {downtime}\nmeasured_data_loss_minutes: {loss}\nvalidity_interval:\n  start: {}\n  end: {end}\nrelationships:\n",
            self.name,
            times.started,
            times.ended,
            if passed { "passed" } else { "failed" },
            times.ended
        );
        let book = cluster["runbooks"][0]["record"].as_str().ok_or("runbook")?;
        for (relation, reference) in [
            ("drills", &cluster["system"]),
            ("follows", &cluster["runbooks"][0]["record"]),
            ("restores_from", &cluster["last_good_backup"]["record"]),
            ("measured_against", &target["record"]),
            (
                "performed_by",
                &Value::String(format!("ix://{}/{SIGNER}", self.repo)),
            ),
        ] {
            let address = reference.as_str().ok_or("missing drill relationship")?;
            writeln!(record, "  - {{type: {relation}, target: \"{address}\"}}")?;
        }
        record.push_str("---\n\n# Control service recovery exercise\n\n");
        writeln!(
            record,
            "**This record is a sample.** This drill used a disposable exercise key, not a personal key belonging to {SIGNER}."
        )?;
        record.push_str("\n## Steps\n\n| Step | Result | Finished At |\n|---|---|---|\n");
        assert_eq!(steps.len(), times.finished.len());
        for (step, finish) in steps.iter().zip(&times.finished) {
            let system = id(step["system"].as_str().ok_or("system")?)?;
            let status = if finish.is_none() {
                "not-run"
            } else if system == "AST-CONTROL-RECORDS" && !passed {
                "failed"
            } else {
                "passed"
            };
            let title = step["title"]
                .as_str()
                .ok_or("step title")?
                .replace('|', " ");
            writeln!(
                record,
                "| {system}: {title} | {status} | {} |",
                finish.as_deref().unwrap_or_default()
            )?;
        }
        record.push_str("\n## Corrective Actions\n\n| Action | Reference |\n|---|---|\n");
        if let Some(failed) = prior {
            writeln!(
                record,
                "| Completed since {failed}: protect the signing key independently | BKP-SIGNING-KEY |"
            )?;
        } else {
            record
                .push_str("| Keep an independent backup of the signing key | AST-SIGNING-KEY |\n");
        }
        record.push_str("\n## Circumstances\n\n| What | Value |\n|---|---|\n");
        writeln!(
            record,
            "| Plan | {}, records with the digest sha256:{} |",
            id(book)?,
            digest(folder)?
        )?;
        writeln!(
            record,
            "| Cluster that was lost | {}, node {} |",
            self.name, times.old
        )?;
        writeln!(
            record,
            "| Cluster that was made | {}, node {} |",
            self.name, times.new
        )?;
        for row in steps {
            let system = id(row["system"].as_str().ok_or("system")?)?;
            let backup = &row["last_good_backup"];
            let summary = if let Some(address) = backup["record"].as_str() {
                format!(
                    "{}, checked {}",
                    id(address)?,
                    backup["checked_on"].as_str().ok_or("backup date")?
                )
            } else {
                "none".to_owned()
            };
            writeln!(record, "| Backup of {system} | {summary} |")?;
        }
        if !passed {
            record.push_str("| Why AST-SIGNING-KEY did not pass | No protected key backup was recorded |\n| Why AST-CONTROL-RECORDS did not pass | The package check failed because there is no public key |\n| Why AST-CONTROL-SERVICE did not pass | Stopped at record verification |\n| Why AST-TURBINE-LINK did not pass | Stopped at record verification |\n");
        }
        Ok(record)
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The committed parity report against the baseline routes, the built host, the
//! specification and the tests that it cites.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

use ix_cli_kit::Outcome;
use ix_trace_rs::trace;

type Test<T = ()> = Result<T, Box<dyn Error>>;

const REPORT: &str = include_str!("../../../docs/parity-report.md");
const BASELINE: &str = include_str!("../../../tests/compatibility/argv.tsv");
const NPM_REVISION: &str = "091ba35d93d3d7b74d9e5813a2f8df3a31171c9c";

/// The data rows of the table under a heading, with their cells trimmed.
fn table(heading: &str) -> Test<Vec<Vec<&'static str>>> {
    let (_, section) = REPORT
        .split_once(&format!("\n## {heading}\n"))
        .ok_or_else(|| format!("no section {heading}"))?;
    let section = section
        .split_once("\n## ")
        .map_or(section, |(section, _)| section);
    let rows: Vec<Vec<_>> = section
        .lines()
        .filter_map(|line| line.strip_prefix('|')?.strip_suffix('|'))
        .map(|line| line.split('|').map(str::trim).collect())
        .skip(2)
        .collect();
    if rows.is_empty() {
        return Err(format!("{heading} has no rows").into());
    }
    Ok(rows)
}

/// The text of every file with an extension below a directory of the repository.
fn sources(directory: &str, extension: &str) -> Test<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(directory);
    let mut pending = vec![root];
    let mut text = String::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|found| found == extension) {
                text.push_str(&fs::read_to_string(path)?);
            }
        }
    }
    Ok(text)
}

fn code(cell: &str) -> impl Iterator<Item = &str> {
    cell.split('`').skip(1).step_by(2)
}

#[trace("FR-057-AC-3")]
#[test]
fn the_report_has_each_baseline_route_once_with_its_present_result() -> Test {
    let spec = sources("spec", "md")?;
    let mut reported = BTreeMap::new();
    for row in table("Routes")? {
        let [route, result, criteria, difference] = row[..] else {
            return Err(format!("bad row {row:?}").into());
        };
        let route = code(route).next().ok_or("a route is code")?;
        let route = route.strip_prefix("ix ").ok_or("a route starts with ix")?;
        assert!(reported.insert(route, result).is_none(), "{route} repeats");
        if result == "matches" {
            assert_eq!((criteria, difference), ("", ""), "{route}");
        } else {
            assert!(!criteria.is_empty() && !difference.is_empty(), "{route}");
        }
        for criterion in criteria.split(", ").filter(|text| !text.is_empty()) {
            assert!(
                spec.contains(&format!("\n| {criterion} |")),
                "{route} cites {criterion}, which no specification has"
            );
        }

        let output = Command::new(env!("CARGO_BIN_EXE_ix"))
            .args(route.split_whitespace())
            .arg("--help")
            .output()?;
        let refusal = String::from_utf8_lossy(&output.stderr);
        match result {
            "matches" | "differs" | "unavailable" => {
                assert!(output.status.success(), "{route}: {refusal}");
                assert_eq!(
                    result == "unavailable",
                    route.starts_with("local auth ") || route == "local admin-reset",
                    "{route}"
                );
            }
            "module" => {
                let refused = i32::from(Outcome::Refused.code());
                assert_eq!(output.status.code(), Some(refused), "{route}");
                assert!(refusal.contains("ix install agent-ix/auth"), "{refusal}");
            }
            other => return Err(format!("{route} has the unknown result {other}").into()),
        }
    }
    let baseline: Vec<_> = BASELINE
        .lines()
        .filter_map(|line| line.split_once('\t').map(|(route, _)| route))
        .collect();
    let missing: Vec<_> = baseline
        .iter()
        .filter(|route| !reported.contains_key(*route))
        .collect();
    assert!(missing.is_empty(), "no row for {missing:?}");
    assert_eq!(
        reported.len(),
        baseline.len(),
        "a row has no baseline route"
    );
    Ok(())
}

#[trace("FR-057-AC-3")]
#[test]
fn the_report_has_both_startup_times_and_every_kind_of_result() -> Test {
    let revision =
        |text: &str| text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    let compared: Vec<_> = table("Compared revisions")?
        .into_iter()
        .filter_map(|row| code(row.get(1).copied()?).next())
        .collect();
    assert!(
        matches!(compared[..], [rust, npm] if revision(rust) && npm == NPM_REVISION),
        "{compared:?}"
    );

    let mut commands = Vec::new();
    for row in table("Startup time")? {
        let [command, npm, rust] = row[..] else {
            return Err(format!("bad row {row:?}").into());
        };
        for time in [npm, rust] {
            let time: f64 = time.strip_suffix(" ms").ok_or("no unit")?.parse()?;
            assert!(time > 0.0, "{command}");
        }
        commands.extend(code(command));
    }
    assert_eq!(commands, ["ix --version", "ix config get theme"]);

    let tests = sources("crates", "rs")? + &sources("tests", "rs")?;
    let mut kinds = Vec::new();
    for row in table("Results by kind")? {
        let [kind, result, revision, cited] = row[..] else {
            return Err(format!("bad row {row:?}").into());
        };
        assert!(
            ["passed", "failed", "open"].contains(&result),
            "{kind}: {result}"
        );
        let revision = code(revision).next().ok_or("a revision is code")?;
        assert!(
            revision.len() >= 8 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{kind}: {revision}"
        );
        let mut names = 0;
        for name in code(cited) {
            assert!(
                tests.contains(&format!("fn {name}(")),
                "{kind}: no test {name}"
            );
            names += 1;
        }
        assert!(names > 0, "{kind} cites no test");
        if kinds.last() != Some(&kind) {
            kinds.push(kind);
        }
    }
    assert_eq!(
        kinds,
        [
            "Isolated cluster",
            "PTY",
            "Migration",
            "Offline",
            "Synthetic executable"
        ]
    );
    Ok(())
}

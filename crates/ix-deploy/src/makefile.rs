// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Prove that a captured Makefile loads images only into the bound cluster (FR-106).

use ix_trace_rs::implements;

use crate::plan::SourceBuild;

const LOAD: &str = "kind-load";
const CLUSTER: &str = "IX_KIND_CLUSTER_NAME";
const TARGET: &str = "$(IX_KIND_CLUSTER_NAME)";
/// Constructs that can redefine a rule or a variable outside the lines read here.
const DYNAMIC: [&str; 3] = ["$(eval", "${eval", ".RECIPEPREFIX"];
const DIRECTIVES: [&str; 6] = [
    "include", "-include", "sinclude", "define", "override", "load",
];
const MAX_REFERENCES: usize = 8;

/// Classify the build and load pair of one captured Makefile.
#[implements("FR-106-AC-3")]
pub(crate) fn source_build(bytes: &[u8]) -> SourceBuild {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return SourceBuild::None;
    };
    let declares = |target: &str| {
        text.lines()
            .filter_map(rule)
            .any(|(targets, _)| targets.split_whitespace().any(|name| name == target))
    };
    if !declares("build") || !declares(LOAD) {
        SourceBuild::None
    } else if loads_bound_cluster(text) {
        SourceBuild::Bound
    } else {
        SourceBuild::Unbound
    }
}

/// Targets and the rest of a rule line, or none for another kind of line.
fn rule(line: &str) -> Option<(&str, &str)> {
    if line.starts_with(['\t', '#']) {
        return None;
    }
    let (targets, rest) = line.split_once(':')?;
    let assignment = targets.contains('=') || rest.trim_start_matches(':').starts_with('=');
    (!assignment).then_some((targets, rest))
}

fn loads_bound_cluster(text: &str) -> bool {
    if DYNAMIC.iter().any(|construct| text.contains(construct)) {
        return false;
    }
    let computed_name = |line: &str| {
        line.split([':', '='])
            .next()
            .is_some_and(|name| name.len() < line.len() && name.contains('$'))
    };
    if text
        .lines()
        .filter(|line| !line.starts_with(['\t', '#']))
        .any(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|word| DIRECTIVES.contains(&word))
                || computed_name(line)
        })
    {
        return false;
    }
    let mut lines = text.lines();
    let Some((targets, prerequisites)) = lines
        .by_ref()
        .filter_map(rule)
        .find(|(targets, _)| names_load(targets))
    else {
        return false;
    };
    if targets.trim() != LOAD || !matches!(prerequisites.trim(), "" | "build") {
        return false;
    }
    let mut commands = 0;
    for line in lines.by_ref() {
        if let Some(command) = line.strip_prefix('\t') {
            if command.trim().is_empty() {
                continue;
            }
            if !selects_bound_target(command, text) {
                return false;
            }
            commands += 1;
        } else if !line.trim().is_empty() && !line.starts_with('#') {
            if is_conditional(line) {
                return false;
            }
            // Any other line ends the recipe. It may itself be another rule.
            if rule(line).is_some_and(|(targets, _)| names_load(targets)) {
                return false;
            }
            break;
        }
    }
    commands > 0
        && !lines
            .filter_map(rule)
            .any(|(targets, _)| names_load(targets))
        && assignments(text, CLUSTER)
            .is_some_and(|found| found.iter().all(|(operator, _)| *operator == "?="))
}

fn names_load(targets: &str) -> bool {
    targets.split_whitespace().any(|name| name == LOAD)
}

fn is_conditional(line: &str) -> bool {
    matches!(
        line.split(|c: char| c.is_whitespace() || c == '(').next(),
        Some("ifeq" | "ifneq" | "ifdef" | "ifndef" | "else" | "endif")
    )
}

/// Whether one command is a `kind load` of proven images into the bound target only.
fn selects_bound_target(command: &str, makefile: &str) -> bool {
    let command = command.trim();
    let mut words = command
        .strip_prefix('@')
        .unwrap_or(command)
        .split_whitespace();
    if words.next() != Some("kind")
        || words.next() != Some("load")
        || !matches!(words.next(), Some("docker-image" | "image-archive"))
    {
        return false;
    }
    let mut images = 0;
    let mut targets = 0;
    while let Some(word) = words.next() {
        if word == "--name" {
            if words.next() != Some(TARGET) {
                return false;
            }
            targets += 1;
        } else if is_literal(word, makefile, MAX_REFERENCES) {
            images += 1;
        } else {
            return false;
        }
    }
    images > 0 && targets == 1
}

/// Whether a word is literal text or references that expand to one literal word.
fn is_literal(word: &str, makefile: &str, depth: usize) -> bool {
    let Some(depth) = depth.checked_sub(1) else {
        return false;
    };
    let plain = |text: &str| {
        text.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"./:_@-".contains(&byte))
    };
    if word.is_empty() || word.starts_with('-') {
        return false;
    }
    let mut parts = word.split("$(");
    parts.next().is_some_and(plain)
        && parts.all(|part| {
            part.split_once(')').is_some_and(|(name, rest)| {
                plain(rest)
                    && assignments(makefile, name).is_some_and(|found| {
                        !found.is_empty()
                            && found
                                .iter()
                                .all(|(_, value)| is_literal(value, makefile, depth))
                    })
            })
        })
}

/// Every plain assignment of one variable, or none when a line sets it in another way.
fn assignments<'a>(makefile: &'a str, name: &str) -> Option<Vec<(&'a str, &'a str)>> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    {
        return None;
    }
    let reference = format!("$({name})");
    let mut found = Vec::new();
    // A line that starts with a tab is a command only while a rule is open.
    let mut in_rule = false;
    for line in makefile.lines() {
        if line.trim().is_empty() || line.starts_with('#') || (in_rule && line.starts_with('\t')) {
            continue;
        }
        in_rule = rule(line).is_some_and(|(_, rest)| !rest.contains('='))
            || in_rule && is_conditional(line);
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(name)
            && let rest = rest.trim_start()
            && let Some(operator) = ["?=", "::=", ":=", "="]
                .into_iter()
                .find(|operator| rest.starts_with(operator))
        {
            found.push((operator, rest.get(operator.len()..)?.trim()));
        } else if line
            .replace(&reference, " ")
            .split(|c: char| !(c.is_ascii_alphanumeric() || "_.-".contains(c)))
            .any(|word| word == name)
        {
            return None;
        }
    }
    Some(found)
}

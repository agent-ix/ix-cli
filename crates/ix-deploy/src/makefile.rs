// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Prove that a captured Makefile loads images only into the bound cluster (FR-106).

use std::collections::{BTreeMap, BTreeSet};

use ix_trace_rs::implements;

use crate::plan::SourceBuild;

const LOAD: &str = "kind-load";
const CLUSTER: &str = "IX_KIND_CLUSTER_NAME";
const TARGET: &str = "$(IX_KIND_CLUSTER_NAME)";
/// Constructs that can redefine a rule or a variable outside the lines read here.
const DYNAMIC: [&str; 3] = ["$(eval", "${eval", ".RECIPEPREFIX"];
const DIRECTIVES: [&str; 7] = [
    "include", "-include", "sinclude", "define", "override", "load", "-load",
];
/// Directives that cannot add a rule but can contain a colon.
const LISTS: [&str; 4] = ["vpath", "export", "unexport", "undefine"];
const MAX_REFERENCES: usize = 8;

/// One logical line, as Make reads it.
enum Line {
    /// A command of an open rule, without its leading tab.
    Recipe(String),
    /// Makefile syntax, without surrounding space.
    Syntax(String),
}

impl Line {
    fn syntax(&self) -> Option<&str> {
        match self {
            Self::Syntax(line) => Some(line),
            Self::Recipe(_) => None,
        }
    }
}

/// Classify the build and load pair of one captured Makefile.
#[implements("FR-106-AC-3")]
pub(crate) fn source_build(bytes: &[u8]) -> SourceBuild {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return SourceBuild::None;
    };
    let lines = logical_lines(text);
    let declares = |target: &str| {
        lines
            .iter()
            .filter_map(Line::syntax)
            .filter_map(rule)
            .any(|(targets, _)| targets.split_whitespace().any(|name| name == target))
    };
    if !declares("build") || !declares(LOAD) {
        SourceBuild::None
    } else if !DYNAMIC.iter().any(|construct| text.contains(construct))
        && loads_bound_cluster(&lines)
    {
        SourceBuild::Bound
    } else {
        SourceBuild::Unbound
    }
}

/// Join continued lines, drop blank lines and comments, and tell commands from syntax.
///
/// A line that starts with a tab is a command only while a rule is certainly open.
fn logical_lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut physical = text.lines();
    let mut depth = 0_usize;
    // Conditional depth at which the open rule started.
    let mut open: Option<usize> = None;
    while let Some(first) = physical.next() {
        let mut line = first.to_owned();
        while is_continued(&line)
            && let Some(next) = physical.next()
        {
            line.push('\n');
            line.push_str(next);
        }
        if open.is_some()
            && let Some(command) = line.strip_prefix('\t')
        {
            if !command.trim().is_empty() {
                lines.push(Line::Recipe(command.to_owned()));
            }
            continue;
        }
        let line = line.replace("\\\n", " ").trim().to_owned();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(keyword) = conditional(&line) {
            if keyword.starts_with("if") {
                depth += 1;
            } else {
                // The branch that opened this rule may not be the active one.
                open = open.filter(|start| *start < depth);
                if keyword == "endif" {
                    depth = depth.saturating_sub(1);
                }
            }
        } else {
            open = rule(&line)
                .is_some_and(|(_, rest)| !uncommented(rest).contains('='))
                .then_some(depth);
        }
        lines.push(Line::Syntax(line));
    }
    lines
}

/// Whether an odd number of backslashes ends the line.
fn is_continued(line: &str) -> bool {
    line.bytes().rev().take_while(|byte| *byte == b'\\').count() % 2 == 1
}

fn uncommented(rest: &str) -> &str {
    match rest.split_once('#') {
        Some((before, _)) if !before.ends_with('\\') => before,
        _ => rest,
    }
}

/// Targets and the rest of a rule line, or none for another kind of syntax.
fn rule(line: &str) -> Option<(&str, &str)> {
    let (targets, rest) = line.split_once(':')?;
    let directive = targets
        .split_whitespace()
        .next()
        .is_some_and(|word| DIRECTIVES.contains(&word) || LISTS.contains(&word));
    let assignment = targets.contains('=') || rest.trim_start_matches(':').starts_with('=');
    (!directive && !assignment).then_some((targets, rest))
}

/// Whether a line can add a rule or a variable that its own text does not show.
fn is_opaque(line: &str) -> bool {
    line.split_whitespace()
        .next()
        .is_some_and(|word| DIRECTIVES.contains(&word))
        || conditional(line).is_none()
            && line
                .split([':', '='])
                .next()
                .is_some_and(|name| name.contains('$'))
}

fn loads_bound_cluster(makefile: &[Line]) -> bool {
    if makefile.iter().filter_map(Line::syntax).any(is_opaque) {
        return false;
    }
    let mut lines = makefile.iter();
    let Some((targets, prerequisites)) = lines
        .by_ref()
        .filter_map(Line::syntax)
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
        match line {
            Line::Recipe(command) if selects_bound_target(command, makefile) => commands += 1,
            Line::Recipe(_) => return false,
            // Any other line ends the recipe. It may itself be another rule.
            Line::Syntax(line) => {
                if conditional(line).is_some()
                    || rule(line).is_some_and(|(targets, _)| names_load(targets))
                {
                    return false;
                }
                break;
            }
        }
    }
    commands > 0
        && !lines
            .filter_map(Line::syntax)
            .filter_map(rule)
            .any(|(targets, _)| names_load(targets))
        && assignments(makefile, CLUSTER)
            .is_some_and(|found| found.iter().all(|(operator, _)| *operator == "?="))
}

fn names_load(targets: &str) -> bool {
    targets.split_whitespace().any(|name| name == LOAD)
}

/// The keyword of a conditional line.
fn conditional(line: &str) -> Option<&str> {
    line.split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .filter(|word| {
            matches!(
                *word,
                "ifeq" | "ifneq" | "ifdef" | "ifndef" | "else" | "endif"
            )
        })
}

/// Whether one command is a `kind load` of proven images into the bound target only.
fn selects_bound_target(command: &str, makefile: &[Line]) -> bool {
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
fn is_literal(word: &str, makefile: &[Line], depth: usize) -> bool {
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
fn assignments<'a>(makefile: &'a [Line], name: &str) -> Option<Vec<(&'a str, &'a str)>> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    {
        return None;
    }
    let reference = format!("$({name})");
    let mut found = Vec::new();
    for line in makefile.iter().filter_map(Line::syntax) {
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

/// Images that a proven load recipe names, with the variables that name them.
pub(crate) struct LoadedImages {
    /// Exact references, once each.
    pub(crate) references: BTreeSet<String>,
    /// Single value of each referenced variable.
    pub(crate) variables: BTreeMap<String, String>,
}

/// Resolve the images of a load recipe that [`source_build`] proved.
///
/// Returns nothing when a variable has more than one assignment or when the recipe
/// loads an archive, because no single image identity follows from either.
#[implements("FR-106-AC-3")]
pub(crate) fn loaded_images(bytes: &[u8]) -> Option<LoadedImages> {
    let lines = logical_lines(std::str::from_utf8(bytes).ok()?);
    let recipe = lines
        .iter()
        .skip_while(|line| {
            line.syntax()
                .and_then(rule)
                .is_none_or(|(targets, _)| !names_load(targets))
        })
        .skip(1)
        .map_while(|line| match line {
            Line::Recipe(command) => Some(command),
            Line::Syntax(_) => None,
        });
    let mut loaded = LoadedImages {
        references: BTreeSet::new(),
        variables: BTreeMap::new(),
    };
    for command in recipe {
        let command = command.trim();
        let command = command.strip_prefix('@').unwrap_or(command);
        let mut words = command
            .strip_prefix("kind load docker-image ")?
            .split_whitespace();
        while let Some(word) = words.next() {
            if word == "--name" {
                words.next()?;
            } else {
                let image = expand(word, &lines, &mut loaded.variables, MAX_REFERENCES)?;
                loaded.references.insert(image);
            }
        }
    }
    (!loaded.references.is_empty()).then_some(loaded)
}

fn expand(
    word: &str,
    makefile: &[Line],
    variables: &mut BTreeMap<String, String>,
    depth: usize,
) -> Option<String> {
    let depth = depth.checked_sub(1)?;
    let mut parts = word.split("$(");
    let mut text = parts.next()?.to_owned();
    for part in parts {
        let (name, rest) = part.split_once(')')?;
        let found = assignments(makefile, name)?;
        let [(_, value)] = found.as_slice() else {
            return None;
        };
        let value = expand(value, makefile, variables, depth)?;
        text.push_str(&value);
        text.push_str(rest);
        variables.insert(name.to_owned(), value);
    }
    Some(text)
}

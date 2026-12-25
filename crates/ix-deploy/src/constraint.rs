// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Helm's version ranges for chart dependencies (FR-106).
//!
//! Helm reads a bare `1.2.3` as exact and accepts wildcards, spaces and `||`.
//! Cargo's requirement grammar differs on each of these.

use semver::{Prerelease, Version};

/// Whether a packaged version satisfies a declared dependency version or range.
///
/// A malformed range matches nothing.
pub(crate) fn satisfies(range: &str, version: &str) -> bool {
    let Ok(version) = Version::parse(version.strip_prefix('v').unwrap_or(version)) else {
        return false;
    };
    range
        .split("||")
        .map(comparators)
        .collect::<Option<Vec<_>>>()
        .is_some_and(|sets| {
            sets.iter()
                .any(|set| set.iter().all(|comparator| comparator.admits(&version)))
        })
}

#[derive(Clone, Copy)]
enum Operator {
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    Tilde,
    Caret,
}

const OPERATORS: [(&str, Operator); 11] = [
    ("!=", Operator::NotEqual),
    (">=", Operator::GreaterEqual),
    ("=>", Operator::GreaterEqual),
    ("<=", Operator::LessEqual),
    ("=<", Operator::LessEqual),
    ("~>", Operator::Tilde),
    ("~", Operator::Tilde),
    ("^", Operator::Caret),
    (">", Operator::Greater),
    ("<", Operator::Less),
    ("=", Operator::Equal),
];

type Core = (u64, u64, u64);

/// One operator and its version, in which trailing parts may be wildcards.
struct Comparator {
    operator: Operator,
    low: Version,
    /// Number of parts given before the first wildcard or omission.
    parts: usize,
}

/// Parse the comparators of one alternative. All of them must hold.
fn comparators(text: &str) -> Option<Vec<Comparator>> {
    let mut words = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .peekable();
    let mut found = Vec::new();
    while let Some(word) = words.next() {
        let (operator, rest) = OPERATORS
            .iter()
            .find_map(|(sign, operator)| Some((*operator, word.strip_prefix(sign)?)))
            .map_or((None, word), |(operator, rest)| (Some(operator), rest));
        let version = if rest.is_empty() { words.next()? } else { rest };
        if operator.is_none() && words.peek() == Some(&"-") {
            words.next();
            found.push(Comparator::parse(Operator::GreaterEqual, version)?);
            found.push(Comparator::parse(Operator::LessEqual, words.next()?)?);
        } else {
            found.push(Comparator::parse(
                operator.unwrap_or(Operator::Equal),
                version,
            )?);
        }
    }
    (!found.is_empty()).then_some(found)
}

impl Comparator {
    fn parse(operator: Operator, text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split_once('+').map_or(text, |(version, _)| version);
        let (core, pre) = text
            .split_once('-')
            .map_or((text, None), |(core, pre)| (core, Some(pre)));
        let mut numbers = [0; 3];
        let mut parts = 0;
        let mut wild = false;
        for (index, part) in core.split('.').enumerate() {
            let number = numbers.get_mut(index)?;
            if matches!(part, "*" | "x" | "X") {
                wild = true;
            } else {
                *number = part.parse().ok()?;
                if !wild {
                    parts += 1;
                }
            }
        }
        if wild {
            for number in numbers.iter_mut().skip(parts) {
                *number = 0;
            }
        }
        let [major, minor, patch] = numbers;
        let mut low = Version::new(major, minor, patch);
        if let Some(pre) = pre {
            low.pre = Prerelease::new(pre).ok().filter(|_| parts == 3)?;
        }
        Some(Self {
            operator,
            low,
            parts,
        })
    }

    fn admits(&self, version: &Version) -> bool {
        // A range selects a prerelease only when it names one itself.
        if !version.pre.is_empty() && self.low.pre.is_empty() {
            return false;
        }
        let core = (version.major, version.minor, version.patch);
        let order = version.cmp_precedence(&self.low);
        let below = |end: Option<Core>| end.is_none_or(|end| core < end);
        let block = match self.parts {
            0 => None,
            1 => Some((self.low.major.saturating_add(1), 0, 0)),
            _ => Some((self.low.major, self.low.minor.saturating_add(1), 0)),
        };
        let exact = self.parts == 3;
        let equal = if exact {
            order.is_eq()
        } else {
            order.is_ge() && below(block)
        };
        match self.operator {
            Operator::Equal => equal,
            Operator::NotEqual => !equal,
            Operator::Greater if exact => order.is_gt(),
            Operator::Greater => !below(block),
            Operator::GreaterEqual => order.is_ge(),
            Operator::Less => order.is_lt(),
            Operator::LessEqual if exact => order.is_le(),
            Operator::LessEqual => below(block),
            Operator::Tilde => order.is_ge() && below(block),
            Operator::Caret => order.is_ge() && below(self.compatible()),
        }
    }

    /// First version outside the leftmost nonzero part.
    fn compatible(&self) -> Option<Core> {
        let (major, minor, patch) = (self.low.major, self.low.minor, self.low.patch);
        match self.parts {
            0 => None,
            _ if major > 0 || self.parts == 1 => Some((major.saturating_add(1), 0, 0)),
            _ if minor > 0 || self.parts == 2 => Some((0, minor.saturating_add(1), 0)),
            _ => Some((0, 0, patch.saturating_add(1))),
        }
    }
}

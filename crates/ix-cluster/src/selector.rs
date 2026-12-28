// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Label selector of a Kubernetes workload (FR-190 and FR-162).

use std::collections::BTreeMap;

use ix_trace_rs::implements;
use serde::Deserialize;

/// The objects that a workload controller owns, by their labels.
///
/// An object matches when it has every label of `matchLabels` and satisfies every requirement of
/// `matchExpressions`. A selector without both selects nothing, because Kubernetes admits no such
/// workload.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelSelector {
    match_labels: BTreeMap<String, String>,
    match_expressions: Vec<Requirement>,
}

/// One requirement on the value of a label.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
struct Requirement {
    key: String,
    operator: Operator,
    #[serde(default)]
    values: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
enum Operator {
    In,
    NotIn,
    Exists,
    DoesNotExist,
}

impl Requirement {
    fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        let value = labels.get(&self.key);
        match self.operator {
            Operator::In => value.is_some_and(|value| self.values.contains(value)),
            Operator::NotIn => value.is_none_or(|value| !self.values.contains(value)),
            Operator::Exists => value.is_some(),
            Operator::DoesNotExist => value.is_none(),
        }
    }

    fn query(&self) -> String {
        let Self { key, values, .. } = self;
        match self.operator {
            Operator::In => format!("{key} in ({})", values.join(",")),
            Operator::NotIn => format!("{key} notin ({})", values.join(",")),
            Operator::Exists => key.clone(),
            Operator::DoesNotExist => format!("!{key}"),
        }
    }
}

impl LabelSelector {
    /// Whether the selector has no term.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.match_labels.is_empty() && self.match_expressions.is_empty()
    }

    /// Whether an object with these labels is selected.
    #[must_use]
    #[implements("FR-190-AC-7")]
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        !self.is_empty()
            && self
                .match_labels
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
            && self
                .match_expressions
                .iter()
                .all(|requirement| requirement.matches(labels))
    }

    /// The `labelSelector` parameter of a list request, or `None` when nothing is selected.
    #[must_use]
    #[implements("FR-162-AC-2")]
    pub fn query(&self) -> Option<String> {
        let labels = self
            .match_labels
            .iter()
            .map(|(key, value)| format!("{key}={value}"));
        let terms = labels
            .chain(self.match_expressions.iter().map(Requirement::query))
            .collect::<Vec<_>>();
        (!terms.is_empty()).then(|| terms.join(","))
    }
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;
    use serde_json::json;

    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    #[trace("FR-190-AC-7", "FR-162-AC-2")]
    fn every_operator_selects_by_the_kubernetes_rules() -> Result<(), serde_json::Error> {
        let red = labels(&[("tier", "red")]);
        let blue = labels(&[("tier", "blue")]);
        let bare = labels(&[("app", "demo")]);
        for (requirement, query, selected) in [
            (
                json!({"key": "tier", "operator": "In", "values": ["red", "green"]}),
                "tier in (red,green)",
                [true, false, false],
            ),
            (
                json!({"key": "tier", "operator": "NotIn", "values": ["red"]}),
                "tier notin (red)",
                [false, true, true],
            ),
            (
                json!({"key": "tier", "operator": "Exists"}),
                "tier",
                [true, true, false],
            ),
            (
                json!({"key": "tier", "operator": "DoesNotExist"}),
                "!tier",
                [false, false, true],
            ),
        ] {
            let selector = LabelSelector::deserialize(json!({"matchExpressions": [requirement]}))?;
            assert_eq!(selector.query().as_deref(), Some(query));
            assert_eq!(
                [&red, &blue, &bare].map(|labels| selector.matches(labels)),
                selected,
                "{query}"
            );
        }
        let both = LabelSelector::deserialize(json!({
            "matchLabels": {"app": "demo"},
            "matchExpressions": [{"key": "tier", "operator": "Exists"}],
        }))?;
        assert_eq!(both.query().as_deref(), Some("app=demo,tier"));
        assert!(!both.matches(&bare) && !both.matches(&red));
        assert!(both.matches(&labels(&[("app", "demo"), ("tier", "red")])));
        let empty = LabelSelector::default();
        assert!(!empty.matches(&bare) && empty.query().is_none());
        // An operator that this version does not know is an error, never a wider selection.
        let unknown = json!({"matchExpressions": [{"key": "tier", "operator": "Near"}]});
        assert!(LabelSelector::deserialize(unknown).is_err());
        Ok(())
    }
}

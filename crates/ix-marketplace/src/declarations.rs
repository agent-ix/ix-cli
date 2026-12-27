// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! What an index declares beside its releases: publishers, reviews, withdrawals and root
//! assignments (FR-072).
//!
//! A released host refuses an unknown index field, so the format holds these members before the
//! host acts on them.

use std::num::NonZeroU64;

use ix_trace_rs::implements;
use jiff::civil::Date;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::index::index_invalid;
use crate::release::present;
use crate::source::RootName;
use crate::{
    ArtifactDigest, CatalogError, HttpsEndpoint, ModuleId, OFFICIAL_PUBLISHER, PublisherId,
};

const MAX_REVIEWER_BYTES: usize = 128;
const MAX_REASON_BYTES: usize = 1024;
const MAX_VARIABLE_BYTES: usize = 128;

/// A publisher other than the catalog's own whose modules the index can list.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogPublisher {
    /// Publisher name.
    pub name: PublisherId,
    /// Repository that was verified to belong to the publisher.
    pub repository: HttpsEndpoint,
}

impl CatalogPublisher {
    /// The verified repository as a GitHub `owner/name`, if it is on GitHub.
    pub(crate) fn github_repository(&self) -> Option<&str> {
        self.repository.as_str().strip_prefix("https://github.com/")
    }
}

/// Who accepted a listed release, and when.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRecord {
    /// Reviewer of the accepted change.
    pub reviewer: String,
    /// Date of the accepted change.
    pub date: Date,
}

/// Effect of a withdrawal.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawalStatus {
    /// New installs are refused, and an installed copy runs with a notice.
    Advisory,
    /// New installs and the commands of an installed copy are refused.
    Blocked,
    /// An earlier withdrawal no longer applies.
    Lifted,
}

/// Withdrawal of one exact release.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Withdrawal {
    /// Qualified module.
    pub module: ModuleId,
    /// Exact version.
    pub version: Version,
    /// Artifact digests of the release.
    pub digests: Vec<ArtifactDigest>,
    /// Effect.
    pub status: WithdrawalStatus,
    /// Text for the operator.
    pub reason: String,
    /// Version of the same module that fixes the problem.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub replacement: Option<Version>,
    /// Number that rises with each change to this withdrawal.
    pub revision: NonZeroU64,
}

/// Variable name, or a prefix that ends in `_*`, that an assigned module receives.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct VariablePattern(String);

impl VariablePattern {
    /// Returns the validated pattern.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for VariablePattern {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let name = match value.strip_suffix('*') {
            Some(prefix) if prefix.ends_with('_') => prefix,
            Some(_) => "",
            None => &value,
        };
        let valid = value.len() <= MAX_VARIABLE_BYTES
            && name
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !valid {
            return Err(index_invalid("invalid assigned variable name"));
        }
        Ok(Self(value))
    }
}

/// Command root that a first-party private source assigns to one of its modules.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RootAssignment {
    /// Assigned command root.
    pub root: RootName,
    /// Module that the index lists.
    pub module: ModuleId,
    /// Additional variables that the module receives.
    pub environment: Vec<VariablePattern>,
}

/// Declarations of one index, apart from its entries.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CatalogDeclarations {
    /// Publishers other than the catalog's own.
    pub publishers: Vec<CatalogPublisher>,
    /// Withdrawn releases.
    pub withdrawals: Vec<Withdrawal>,
    /// Assigned command roots.
    pub assignments: Vec<RootAssignment>,
}

/// Whether `text` is one nonempty line within `limit` bytes.
fn is_line(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

/// Whether sorted neighbours have distinct keys.
fn distinct<T>(items: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    !items
        .windows(2)
        .any(|pair| matches!(pair, [left, right] if same(left, right)))
}

impl ReviewRecord {
    pub(crate) fn validate(&self) -> Result<(), CatalogError> {
        if is_line(&self.reviewer, MAX_REVIEWER_BYTES) {
            Ok(())
        } else {
            Err(index_invalid("invalid reviewer of a marketplace entry"))
        }
    }
}

impl CatalogDeclarations {
    /// Whether the index can name modules of `publisher`.
    pub(crate) fn lists(&self, catalog: &PublisherId, publisher: &str) -> bool {
        catalog.as_str() == publisher
            || self
                .publishers
                .iter()
                .any(|listed| listed.name.as_str() == publisher)
    }

    /// Orders the declarations and checks them against the catalog's own publisher.
    #[implements("FR-072-AC-7")]
    pub(crate) fn canonicalize(&mut self, catalog: &PublisherId) -> Result<(), CatalogError> {
        self.publishers
            .sort_unstable_by(|left, right| left.name.cmp(&right.name));
        if !distinct(&self.publishers, |left, right| left.name == right.name)
            || self.publishers.iter().any(|listed| listed.name == *catalog)
        {
            return Err(index_invalid(
                "listed publishers must be distinct and differ from the catalog publisher",
            ));
        }
        for withdrawal in &mut self.withdrawals {
            withdrawal
                .digests
                .sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        }
        self.withdrawals.sort_unstable_by(|left, right| {
            (&left.module, &left.version).cmp(&(&right.module, &right.version))
        });
        let valid = distinct(&self.withdrawals, |left, right| {
            left.module == right.module && left.version == right.version
        }) && self.withdrawals.iter().all(|withdrawal| {
            self.lists(catalog, withdrawal.module.publisher())
                && !withdrawal.digests.is_empty()
                && distinct(&withdrawal.digests, |left, right| left == right)
                && is_line(&withdrawal.reason, MAX_REASON_BYTES)
                && withdrawal.replacement.as_ref() != Some(&withdrawal.version)
        });
        if !valid {
            return Err(index_invalid("invalid marketplace withdrawal"));
        }
        for assignment in &mut self.assignments {
            assignment.environment.sort_unstable();
        }
        self.assignments
            .sort_unstable_by(|left, right| left.root.cmp(&right.root));
        let valid = distinct(&self.assignments, |left, right| left.root == right.root)
            && self.assignments.iter().all(|assignment| {
                assignment.module.publisher() == OFFICIAL_PUBLISHER
                    && distinct(&assignment.environment, |left, right| left == right)
            });
        if !valid {
            return Err(index_invalid("invalid marketplace root assignment"));
        }
        Ok(())
    }
}

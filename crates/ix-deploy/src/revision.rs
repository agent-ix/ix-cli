// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Decode the revision Secrets in which Helm records a release (FR-110 and FR-160).

use std::fmt::Write as _;
use std::io::Read as _;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use flate2::read::GzDecoder;
use ix_cluster::ReleaseUnknown;
use ix_trace_rs::implements;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::effects::HELM_STORAGE;
use crate::plan::Intent;
use crate::{DeployError, DeployErrorCode, ObjectKey, ObjectVersion, ReleaseKey};

/// Label of a revision Secret that holds the applied intent.
pub(crate) const INTENT_LABEL: &str = "ix.agent-ix.org/intent";
/// Label of a revision Secret that holds the image identity of a source install.
pub(crate) const IMAGE_LABEL: &str = "ix.agent-ix.org/image";
const SECRET_TYPE: &str = "helm.sh/release.v1";
const MAX_RELEASE: u64 = 64 * 1024 * 1024;

/// State that Helm recorded for one revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RevisionState {
    /// The current deployed revision.
    Deployed,
    /// A revision whose command ended with a failure.
    Failed,
    /// A former revision, or one whose uninstall kept its history.
    Past,
    /// A command changed this revision and did not finish.
    Pending,
}

/// One observed revision Secret.
pub(crate) struct Revision {
    pub(crate) number: u64,
    pub(crate) state: RevisionState,
    pub(crate) intent: Option<Intent>,
    /// Label form of the image identity that this revision was applied with.
    pub(crate) image: Option<String>,
    pub(crate) version: ObjectVersion,
    pub(crate) record: Record,
}

/// Recorded release content without its progress information.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Record(Map<String, Value>);

impl Record {
    /// Decode the payload of a revision Secret in its API form.
    fn decode(encoded: &str) -> Option<Self> {
        let inner = STANDARD.decode(encoded).ok()?;
        let packed = STANDARD.decode(inner).ok()?;
        let mut bytes = Vec::new();
        GzDecoder::new(packed.as_slice())
            .take(MAX_RELEASE)
            .read_to_end(&mut bytes)
            .ok()?;
        let Value::Object(mut release) = serde_json::from_slice(&bytes).ok()? else {
            return None;
        };
        release.remove("info");
        // Helm records the last run of each hook beside its fixed definition.
        for hook in release
            .get_mut("hooks")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(hook) = hook.as_object_mut() {
                hook.remove("last_run");
            }
        }
        Some(Self(release))
    }

    fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    /// Whether this record names the release and revision of its Secret.
    fn names(&self, release: &ReleaseKey, number: u64) -> bool {
        self.text("name") == release.name().as_str()
            && self.text("namespace") == release.namespace().as_str()
            && self.0.get("version").and_then(Value::as_u64) == Some(number)
    }

    /// Name that the recorded chart declares.
    pub(crate) fn chart(&self) -> Option<&str> {
        self.0.get("chart")?.pointer("/metadata/name")?.as_str()
    }

    pub(crate) fn chart_version(&self) -> Option<&str> {
        self.0.get("chart")?.pointer("/metadata/version")?.as_str()
    }

    /// Recorded objects and hooks in the document form of `helm template`.
    pub(crate) fn documents(&self) -> String {
        let mut text = self.text("manifest").to_owned();
        for hook in self
            .0
            .get("hooks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let field = |key| hook.get(key).and_then(Value::as_str).unwrap_or_default();
            let _ = write!(
                text,
                "\n---\n# Source: {}\n{}\n",
                field("path"),
                field("manifest")
            );
        }
        text
    }
}

/// Name of the Secret that holds one revision.
pub(crate) fn secret_name(release: &ReleaseKey, number: u64) -> String {
    format!("{HELM_STORAGE}{}.v{number}", release.name().as_str())
}

/// Key of the Secret that holds one revision.
///
/// # Errors
/// Refuses a name outside the Kubernetes grammar.
pub(crate) fn secret_key(release: &ReleaseKey, number: u64) -> Result<ObjectKey, DeployError> {
    ObjectKey::try_new(
        "v1",
        "Secret",
        release.namespace().clone(),
        &secret_name(release, number),
    )
}

/// Label selector that limits a list to the revisions of one release.
pub(crate) fn selector(release: &ReleaseKey) -> String {
    format!("owner=helm,name={}", release.name().as_str())
}

#[derive(Deserialize)]
struct Secret {
    metadata: SecretMetadata,
    #[serde(rename = "type")]
    kind: String,
    data: SecretData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretMetadata {
    name: String,
    #[serde(default)]
    uid: String,
    #[serde(default)]
    resource_version: String,
    labels: SecretLabels,
}

#[derive(Deserialize)]
struct SecretLabels {
    owner: String,
    name: String,
    status: String,
    version: String,
    #[serde(rename = "ix.agent-ix.org/intent")]
    intent: Option<String>,
    #[serde(rename = "ix.agent-ix.org/image")]
    image: Option<String>,
}

#[derive(Deserialize)]
struct SecretData {
    release: String,
}

/// A revision Secret that Helm asks to write.
pub(crate) struct ProposedRevision {
    pub(crate) number: u64,
    pub(crate) intent: Option<Intent>,
    pub(crate) record: Record,
}

/// Decode a requested revision Secret of the selected release.
#[implements("FR-160-AC-5")]
pub(crate) fn proposed(release: &ReleaseKey, body: &Value) -> Option<ProposedRevision> {
    let (secret, number) = parse(release, body)?;
    Some(ProposedRevision {
        number,
        intent: secret.metadata.labels.intent.as_deref().and_then(intent),
        record: record(release, number, &secret)?,
    })
}

fn parse(release: &ReleaseKey, body: &Value) -> Option<(Secret, u64)> {
    let secret = Secret::deserialize(body).ok()?;
    let labels = &secret.metadata.labels;
    let number = labels.version.parse::<u64>().ok().filter(|n| *n > 0)?;
    (secret.kind == SECRET_TYPE
        && labels.owner == "helm"
        && labels.name == release.name().as_str()
        && secret.metadata.name == secret_name(release, number))
    .then_some((secret, number))
}

fn record(release: &ReleaseKey, number: u64, secret: &Secret) -> Option<Record> {
    Record::decode(&secret.data.release).filter(|record| record.names(release, number))
}

/// Decode every listed revision of one release in ascending order.
///
/// # Errors
/// A Secret that does not decode as a revision of this release is indeterminate.
#[implements("FR-110-AC-2")]
pub(crate) fn observed(release: &ReleaseKey, list: &[Value]) -> Result<Vec<Revision>, DeployError> {
    let failure = || {
        DeployError::new(
            DeployErrorCode::Indeterminate,
            "The recorded Helm revisions are unreadable.",
        )
    };
    let mut revisions = list
        .iter()
        .map(|item| {
            let (secret, number) = parse(release, item)?;
            Some(Revision {
                number,
                state: state(&secret.metadata.labels.status)?,
                intent: secret.metadata.labels.intent.as_deref().and_then(intent),
                image: secret.metadata.labels.image.clone(),
                record: record(release, number, &secret)?,
                version: ObjectVersion::try_new(
                    secret.metadata.uid,
                    secret.metadata.resource_version,
                )
                .ok()?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(failure)?;
    revisions.sort_by_key(|revision| revision.number);
    Ok(revisions)
}

/// The last revision of a release, or why no effect may start from it.
///
/// `chart` is the name of the chart that the operation expects.
#[implements("FR-110-AC-2", "FR-110-AC-6", "FR-210-AC-2")]
pub(crate) fn current<'r>(
    chart: &str,
    revisions: &'r [Revision],
) -> Result<Option<&'r Revision>, ReleaseUnknown> {
    let Some(last) = revisions.last() else {
        return Ok(None);
    };
    if last.record.chart() != Some(chart) {
        return Err(ReleaseUnknown::ForeignOwner);
    }
    match last.state {
        RevisionState::Deployed | RevisionState::Failed => Ok(Some(last)),
        RevisionState::Pending | RevisionState::Past => Err(ReleaseUnknown::OperationPending),
    }
}

fn state(status: &str) -> Option<RevisionState> {
    Some(match status {
        "deployed" => RevisionState::Deployed,
        "failed" => RevisionState::Failed,
        "superseded" | "uninstalled" => RevisionState::Past,
        "pending-install" | "pending-upgrade" | "pending-rollback" | "uninstalling" => {
            RevisionState::Pending
        }
        _ => return None,
    })
}

/// Label form of an intent. A label value starts and ends with a letter or digit.
pub(crate) fn intent_label(intent: Intent) -> String {
    format!("i{}i", URL_SAFE_NO_PAD.encode(intent.bytes()))
}

fn intent(label: &str) -> Option<Intent> {
    let digest = label.strip_prefix('i')?.strip_suffix('i')?;
    let bytes = URL_SAFE_NO_PAD.decode(digest).ok()?;
    Some(Intent::from_bytes(bytes.try_into().ok()?))
}

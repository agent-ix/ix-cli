// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable catalog decisions. A source key binds the registration, not the mutable source ID.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use semver::Version;

use crate::index::{encode, index_invalid};
use crate::lifecycle::window::CATALOG_WRITER;
use crate::storage::{open_regular, publish_bytes, read_bounded};
use crate::{
    ArtifactIdentity, CatalogError, CatalogErrorCode, CatalogIndex, ModuleId, Withdrawal,
    WithdrawalStatus,
};

const MAX_DECISIONS: usize = 32 * 1024 * 1024;

fn path(directory: &Path, registration: &[u8; 32]) -> PathBuf {
    directory.join(format!("withdrawals-{}.json", hex::encode(registration)))
}

#[implements("FR-060-AC-6", "FR-214-AC-5")]
pub(crate) fn decisions(
    directory: &Path,
) -> Result<BTreeMap<PathBuf, Vec<Withdrawal>>, CatalogError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(items) => items,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(crate::storage::write_failed(&error)),
    };
    let mut ledgers = BTreeMap::new();
    for item in entries {
        let entry = item.map_err(|error| crate::storage::write_failed(&error))?;
        let name = entry.file_name();
        let Some(name) = name
            .to_str()
            .and_then(|name| name.strip_prefix("withdrawals-"))
        else {
            continue;
        };
        let key = name.strip_suffix(".json").ok_or_else(invalid_ledger)?;
        let mut binding = [0; 32];
        hex::decode_to_slice(key, &mut binding).map_err(|_| invalid_ledger())?;
        if path(directory, &binding) != entry.path() {
            return Err(invalid_ledger());
        }
        let records = read(directory, &binding)?;
        if merge(Vec::new(), records.clone())? != records {
            return Err(invalid_ledger());
        }
        ledgers.insert(entry.path(), records);
    }
    Ok(ledgers)
}

fn invalid_ledger() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::CacheInvalid,
        "Malformed withdrawal decisions.",
    )
}

fn read(directory: &Path, registration: &[u8; 32]) -> Result<Vec<Withdrawal>, CatalogError> {
    let invalid = || {
        CatalogError::new(
            CatalogErrorCode::CacheInvalid,
            "cannot read withdrawal decisions",
        )
    };
    let file = match open_regular(&path(directory, registration)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(invalid()),
    };
    let bytes = read_bounded(file, MAX_DECISIONS).map_err(|_| invalid())?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

/// The decisions that apply to an index, without a write.
///
/// The pinned reader cannot enforce a new ledger entry, so only the catalog writer
/// accepts an index that adds one.
#[implements("FR-203-AC-3", "FR-203-AC-4", "FR-203-AC-7", "FR-060-AC-7")]
pub(crate) fn retained(
    directory: &Path,
    registration: &[u8; 32],
    index: &CatalogIndex,
) -> Result<Vec<Withdrawal>, CatalogError> {
    pending(directory, registration, index).map(|(next, _)| next)
}

/// Record the decisions of an index before its snapshot is published.
///
/// Call under the source registration lock. Nothing is written until the whole batch agrees.
#[implements("FR-203-AC-3", "FR-203-AC-4", "FR-203-AC-7", "FR-060-AC-10")]
pub(crate) fn record(
    directory: &Path,
    registration: &[u8; 32],
    index: &CatalogIndex,
) -> Result<Vec<Withdrawal>, CatalogError> {
    let (next, changed) = pending(directory, registration, index)?;
    if changed {
        let bytes = encode(&next, MAX_DECISIONS)?;
        publish_bytes(directory, &path(directory, registration), &bytes)?;
    }
    Ok(next)
}

/// The merged decisions, and whether they differ from the ledger.
fn pending(
    directory: &Path,
    registration: &[u8; 32],
    index: &CatalogIndex,
) -> Result<(Vec<Withdrawal>, bool), CatalogError> {
    let prior = read(directory, registration)?;
    let next = merge(prior.clone(), index.declarations().withdrawals)?;
    let changed = next != prior;
    if changed && !CATALOG_WRITER {
        return Err(rollback_refusal());
    }
    Ok((next, changed))
}

#[implements("FR-060-AC-7")]
pub(crate) fn rollback_refusal() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::RollbackIncompatible,
        "The rollback reader rust-v0.1.0 cannot enforce catalog withdrawals.",
    )
}

fn merge(
    previous: Vec<Withdrawal>,
    incoming: Vec<Withdrawal>,
) -> Result<Vec<Withdrawal>, CatalogError> {
    let mut decisions: BTreeMap<_, Withdrawal> = BTreeMap::new();
    for record in previous.into_iter().chain(incoming) {
        let key = (record.module.clone(), record.version.clone());
        if let Some(old) = decisions.get(&key) {
            if record.revision == old.revision && &record != old {
                return Err(index_invalid("conflicting withdrawal at the same revision"));
            }
            if record.revision <= old.revision {
                continue;
            }
        }
        decisions.insert(key, record);
    }
    Ok(decisions.into_values().collect())
}

#[implements("FR-203-AC-1", "FR-203-AC-4")]
pub(crate) fn withdrawn(index: &CatalogIndex, module: &ModuleId, version: &Version) -> bool {
    index.withdrawals().iter().any(|entry| {
        &entry.module == module
            && &entry.version == version
            && entry.status != WithdrawalStatus::Lifted
    })
}

#[implements(
    "FR-060-AC-6",
    "FR-060-AC-7",
    "FR-203-AC-2",
    "FR-203-AC-5",
    "FR-203-AC-6",
    "FR-203-AC-8"
)]
pub(crate) fn decision(
    root: &Path,
    registration: Option<&[u8; 32]>,
    artifact: &ArtifactIdentity,
) -> Result<Option<Withdrawal>, CatalogError> {
    let Some(registration) = registration else {
        return Ok(None);
    };
    let records = read(&root.join("marketplace"), registration)?;
    let Some(mut record) = records
        .iter()
        .find(|item| {
            item.module == artifact.module
                && item.version == artifact.version
                && item.status != WithdrawalStatus::Lifted
                && item.digests.contains(&artifact.digest)
        })
        .cloned()
    else {
        return Ok(None);
    };
    if let Some(replacement) = &record.replacement
        && records.iter().any(|other| {
            other.module == record.module
                && &other.version == replacement
                && other.status != WithdrawalStatus::Lifted
        })
    {
        record.replacement = None;
    }
    Ok(Some(record))
}

impl std::fmt::Display for Withdrawal {
    #[implements("FR-203-AC-2", "FR-203-AC-5")]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} withdrawn: {}. ",
            self.module, self.version, self.reason
        )?;
        match &self.replacement {
            Some(version) => write!(f, "Replacement: {version}."),
            None => f.write_str("No fixed version is available."),
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use ix_trace_rs::trace;
    use serde_json::json;
    use tempfile::tempdir;

    #[cfg(not(feature = "catalog-writer-draft"))]
    use super::decision;
    use super::{path, record, retained};
    #[cfg(not(feature = "catalog-writer-draft"))]
    use crate::ArtifactIdentity;
    use crate::CatalogIndex;

    #[test]
    #[cfg(feature = "catalog-writer-draft")]
    #[trace("FR-203-AC-3", "FR-203-AC-4", "FR-203-AC-7", "FR-060-AC-10")]
    fn the_writer_records_one_agreed_batch_and_reading_records_nothing() {
        let root = tempdir().unwrap();
        let directory = root.path();
        let ledger = path(directory, &[1; 32]);
        let index = |items: serde_json::Value| {
            CatalogIndex::decode(
                json!({
                    "schema_version":1, "publisher":"fixture", "entries":[], "withdrawals":items
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap()
        };
        let item = |version: &str, status: &str, revision: u64| {
            json!({
                "module":"fixture/tool", "version":version,
                "digests":[format!("sha256:{}", "a".repeat(64))],
                "status":status, "revision":revision, "reason":"broken output"
            })
        };
        let blocked = index(json!([item("1.0.0", "blocked", 2)]));
        assert_eq!(retained(directory, &[1; 32], &blocked).unwrap().len(), 1);
        assert!(!ledger.exists());
        let recorded = record(directory, &[1; 32], &blocked).unwrap();
        let bytes = std::fs::read(&ledger).unwrap();

        // An index without the decision, or with an older one, changes nothing.
        for older in [json!([]), json!([item("1.0.0", "lifted", 1)])] {
            assert_eq!(
                record(directory, &[1; 32], &index(older)).unwrap(),
                recorded
            );
            assert_eq!(std::fs::read(&ledger).unwrap(), bytes);
        }
        // One conflicting record refuses the batch.
        let conflict = json!([item("1.0.0", "advisory", 2), item("1.1.0", "blocked", 1)]);
        assert_eq!(
            record(directory, &[1; 32], &index(conflict))
                .unwrap_err()
                .code(),
            crate::CatalogErrorCode::IndexInvalid
        );
        assert_eq!(std::fs::read(&ledger).unwrap(), bytes);
        let lifted = index(json!([item("1.0.0", "lifted", 3)]));
        assert_ne!(record(directory, &[1; 32], &lifted).unwrap(), recorded);
        assert_ne!(std::fs::read(&ledger).unwrap(), bytes);
    }

    #[test]
    #[cfg(not(feature = "catalog-writer-draft"))]
    #[trace(
        "FR-203-AC-2",
        "FR-203-AC-4",
        "FR-203-AC-5",
        "FR-203-AC-6",
        "FR-203-AC-7"
    )]
    fn withdrawal_scopes_decisions_and_refuses_partial_revision_updates() {
        let root = tempdir().unwrap();
        let directory = root.path().join("marketplace");
        std::fs::create_dir(&directory).unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        let identity: ArtifactIdentity = serde_json::from_value(json!({
            "source":"fixture", "module":"fixture/tool", "version":"1.0.0",
            "platform":"linux/x86_64", "digest":digest
        }))
        .unwrap();
        let item = |version: &str, status: &str, revision: u64| {
            json!({
                "module":"fixture/tool", "version":version, "digests":[digest],
                "status":status, "revision":revision, "reason":"broken output"
            })
        };
        let update = |withdrawals: serde_json::Value| {
            let index = CatalogIndex::decode(json!({
                "schema_version":1, "publisher":"fixture", "entries":[], "withdrawals":withdrawals
            }).to_string().as_bytes()).unwrap();
            assert_eq!(
                retained(&directory, &[1; 32], &index).is_err(),
                record(&directory, &[1; 32], &index).is_err()
            );
            record(&directory, &[1; 32], &index)
        };
        let active = || decision(root.path(), Some(&[1; 32]), &identity).unwrap();
        let mut original = item("1.0.0", "blocked", 1);
        original["replacement"] = json!("1.1.0");
        let ledger = path(&directory, &[1; 32]);
        let persisted =
            |items: serde_json::Value| std::fs::write(&ledger, items.to_string()).unwrap();
        assert_eq!(
            update(json!([original])).unwrap_err().code(),
            crate::CatalogErrorCode::RollbackIncompatible
        );
        assert!(!ledger.exists());
        persisted(json!([original]));
        assert!(active().unwrap().to_string().contains("1.1.0"));
        assert!(
            decision(root.path(), Some(&[2; 32]), &identity)
                .unwrap()
                .is_none()
        );
        assert!(decision(root.path(), None, &identity).unwrap().is_none());
        let later = item("1.1.0", "advisory", 1);
        assert!(update(json!([later])).is_err());
        persisted(json!([original, later]));
        let reason = active().unwrap().to_string();
        assert!(reason.contains("broken output"));
        assert!(reason.contains("No fixed version is available"));
        let lift = item("1.0.0", "lifted", 2);
        assert!(update(json!([lift, item("1.1.0", "blocked", 1)])).is_err());
        assert!(active().is_some());
        assert!(update(json!([lift])).is_err());
        assert!(active().is_some());
        persisted(json!([lift, later]));
        assert!(active().is_none());
    }
}

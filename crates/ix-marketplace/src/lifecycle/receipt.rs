// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Strict generation-one receipt shapes. Deserialization records evidence; it cannot grant trust.

use ix_trace_rs::implements;
use serde::{Deserialize, Deserializer};

use super::model::{ArtifactOrigin, Receipt, ReceiptId, TrustId, invalid};
use crate::{
    ArtifactDigest, ArtifactIdentity, ModuleId, ModuleOrigin, ReviewRecord, RootAssignment,
};

/// Distinguishes an omitted member from an explicitly recorded null.
#[derive(Default)]
enum Member<T> {
    #[default]
    Missing,
    Present(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Member<T> {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        T::deserialize(reader).map(Self::Present)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredReceipt {
    id: ReceiptId,
    artifact: ArtifactIdentity,
    origin: ArtifactOrigin,
    verification: TrustId,
    seal: ArtifactDigest,
    manifest: Box<serde_json::value::RawValue>,
    lock: Box<serde_json::value::RawValue>,
    dependencies: Vec<(ModuleId, ReceiptId)>,
    #[serde(default)]
    party: Member<ModuleOrigin>,
    #[serde(default)]
    review: Member<Option<ReviewRecord>>,
    #[serde(default)]
    registration: Member<Option<[u8; 32]>>,
    #[serde(default)]
    assignments: Member<Vec<RootAssignment>>,
}

impl TryFrom<StoredReceipt> for Receipt {
    type Error = &'static str;

    #[implements("FR-060-AC-3", "FR-060-AC-5", "FR-060-AC-8")]
    fn try_from(wire: StoredReceipt) -> Result<Self, Self::Error> {
        use Member::{Missing, Present};
        let local = matches!(wire.origin, ArtifactOrigin::Link { .. });
        let inferred = if local {
            ModuleOrigin::Linked
        } else {
            ModuleOrigin::Community
        };
        let (party, review, registration, assignments, enriched) =
            match (wire.party, wire.review, wire.registration, wire.assignments) {
                (Missing, Missing, Missing, Missing) => (inferred, None, None, Vec::new(), false),
                (Missing, Present(review), Present(binding), Missing) => {
                    (inferred, review, binding, Vec::new(), true)
                }
                (Present(party), Present(review), Present(binding), grants) => {
                    let approvals = match grants {
                        Missing => Vec::new(),
                        Present(items) => items,
                    };
                    (party, review, binding, approvals, true)
                }
                _ => return Err("incomplete receipt evidence"),
            };
        if review
            .as_ref()
            .is_some_and(|entry| entry.validate().is_err())
            || local != (party == ModuleOrigin::Linked)
            || (local && (review.is_some() || registration.is_some() || !assignments.is_empty()))
            || (!local && enriched && registration.is_none())
            || (party == ModuleOrigin::FirstParty
                && wire.artifact.module.publisher() != crate::OFFICIAL_PUBLISHER)
        {
            return Err("contradictory receipt evidence");
        }
        Ok(Self {
            party,
            review,
            registration,
            assignments,
            enriched,
            id: wire.id,
            artifact: wire.artifact,
            origin: wire.origin,
            verification: wire.verification,
            seal: wire.seal,
            manifest: wire.manifest,
            lock: wire.lock,
            dependencies: wire.dependencies,
        })
    }
}

impl Receipt {
    /// Rollback targets consume only the host's concrete manifest contract.
    #[implements("FR-060-AC-4", "FR-060-AC-8")]
    pub(super) fn native_manifest(
        &self,
    ) -> super::model::Result<ix_module::manifest::ModuleManifest> {
        let document: ix_module::manifest::ModuleManifest =
            serde_json::from_str(self.manifest.get()).map_err(|_| invalid())?;
        if document.manifest_version != 1
            || document.id != self.artifact.module
            || document.version != self.artifact.version
        {
            return Err(invalid());
        }
        Ok(document)
    }

    pub(super) fn validate_native(&self, scope: &crate::InstallScope) -> super::model::Result<()> {
        let manifest = self.native_manifest()?;
        let mut declared = crate::manifest_contributions(&manifest).map_err(|_| invalid())?;
        let lock = crate::ResolutionLock::decode(self.lock.get().as_bytes(), scope)
            .map_err(|_| invalid())?;
        let node = lock
            .artifacts()
            .iter()
            .find(|item| item.identity() == &self.artifact)
            .ok_or_else(invalid)?;
        if !crate::release::canonicalize_contributions(&mut declared)
            || declared != node.contributions()
        {
            return Err(invalid());
        }
        Ok(())
    }

    #[implements("FR-060-AC-5", "FR-060-AC-6")]
    pub(super) fn require_evidence(&self) -> super::model::Result<()> {
        if matches!(self.origin, ArtifactOrigin::Catalog) {
            let Some(binding) = self.registration else {
                return Err(super::model::LifecycleError::new(
                    super::model::LifecycleCode::TrustDenied,
                    "The original catalog registration needs renewed approval.",
                ));
            };
            // Public registrations cannot carry private command approvals.
            if self.artifact.source.as_str() != crate::OFFICIAL_SOURCE_ID {
                return Ok(());
            }
            let official = crate::CatalogSource::official().map_err(|_| invalid())?;
            if crate::storage::registration(&official).map_err(|_| invalid())? != binding
                || !self.assignments.is_empty()
            {
                return Err(super::model::LifecycleError::new(
                    super::model::LifecycleCode::TrustDenied,
                    "The source binding does not prove the recorded privileges.",
                ));
            }
        }
        Ok(())
    }
}

#[implements("FR-060-AC-4", "FR-060-AC-8")]
pub(super) fn check_assignments(
    receipt: &Receipt,
    lock: &crate::ResolutionLock,
) -> super::model::Result<()> {
    let mut roots = std::collections::BTreeSet::new();
    let node = lock
        .artifacts()
        .iter()
        .find(|entry| entry.identity() == &receipt.artifact)
        .ok_or_else(invalid)?;
    for item in &receipt.assignments {
        if receipt.party != ModuleOrigin::FirstParty
            || item.module != receipt.artifact.module
            || !roots.insert(&item.root)
            || !node.contributions().iter().any(|entry| {
                entry.key.kind == crate::ContributionKind::Command
                    && entry.key.name.as_str() == item.root.as_str()
            })
            || item
                .environment
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != item.environment.len()
        {
            return Err(invalid());
        }
    }
    Ok(())
}

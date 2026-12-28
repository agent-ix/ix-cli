// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lifecycle boundaries shared by installation, recovery and operation start.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ix_module::manifest::ManifestErrorCode;
use ix_module::protocol::Operation;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::execution::OperationGrant;
use crate::{
    ArtifactDigest, ArtifactIdentity, CatalogRelease, ContributionDeclaration, ContributionKey,
    InstallScope, ModuleId,
};

macro_rules! lifecycle_codes {
    ($($(#[$doc:meta])* $variant:ident => $name:literal),+ $(,)?) => {
        /// Stable lifecycle diagnostic conditions.
        #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
        #[serde(rename_all = "snake_case")]
        #[non_exhaustive]
        pub enum LifecycleCode { $($(#[$doc])* $variant),+ }

        impl LifecycleCode {
            /// Returns the machine-readable spelling.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        }
    }
}

lifecycle_codes! {
    /// The source withdrew the selected release.
    ReleaseWithdrawn => "release_withdrawn",
    /// The artifact source or current authorization denies use.
    TrustDenied => "trust_denied",
    /// The exact artifact could not be retrieved.
    ArtifactUnavailable => "artifact_unavailable",
    /// No eligible local bytes are available offline.
    OfflineArtifactMissing => "offline_artifact_missing",
    /// Bytes or materialization differ from the verified receipt.
    ArtifactMismatch => "artifact_mismatch",
    /// A path or file kind refused materialization.
    UnsafeArtifact => "unsafe_artifact",
    /// An artifact exceeds its configured bounds.
    ArtifactLimitExceeded => "artifact_limit_exceeded",
    /// The selected release requirements are unavailable.
    ReleaseMetadataUnavailable => "release_metadata_unavailable",
    /// The supplied dependency selection disagrees with its release.
    ResolutionConflict => "resolution_conflict",
    /// The canonical module admission provider is unavailable.
    AdmissionUnavailable => "admission_unavailable",
    /// Static admission rejected the candidate.
    AdmissionRejected => "admission_rejected",
    /// The selected module is incompatible with the current host.
    IncompatibleCandidate => "incompatible_candidate",
    /// No matching approval authorized this plan.
    ApprovalRequired => "approval_required",
    /// The plan's predecessor is no longer current.
    ScopeChanged => "scope_changed",
    /// The future registry or exact dependency closure is invalid.
    ActivationRejected => "activation_rejected",
    /// A retained receipt needs a receipt selected for removal.
    DependencyInUse => "dependency_in_use",
    /// A selected receipt is absent.
    ReceiptMissing => "receipt_missing",
    /// A known contribution is installed and inactive.
    ModuleInactive => "module_inactive",
    /// The requested activation has been replaced or removed.
    ActivationStale => "activation_stale",
    /// The operation grant is absent or invalid for the selected binding.
    CapabilityDenied => "capability_denied",
    /// A pending intent prevents new use.
    PublicationUncertain => "publication_uncertain",
    /// Publication is durable and intent retirement remains unconfirmed.
    RetirementUnconfirmed => "retirement_unconfirmed",
    /// Persisted state is malformed or inconsistent.
    StateInvalid => "state_invalid",
    /// Storage cannot provide the required guarantees.
    StorageUnavailable => "storage_unavailable",
    /// Cancellation arrived before publication.
    OperationCancelled => "operation_cancelled",
}

/// Condition that distinguishes refusals sharing one lifecycle code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LifecycleCause {
    /// The host reserves a proposed command route.
    ReservedRoute,
    /// Another active module owns a proposed command route.
    RouteConflict,
    /// The selection contains two receipts of one module.
    ModuleConflict,
    /// An exact dependency receipt would not be active.
    DependencyInactive,
    /// Admitted declarations differ from the exact lock or retained manifest.
    LockMismatch,
    /// The authority record has no lock file, so no change can exclude a lease.
    AuthorityLockMissing,
    /// The manifest declares another version than the resolved identity.
    VersionMismatch,
    /// The artifact's deployment definition is invalid.
    DeploymentDefinition,
    /// Canonical module admission refused the manifest.
    Manifest(ManifestErrorCode),
}

impl LifecycleCause {
    /// Returns the machine-readable spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReservedRoute => "reserved_route",
            Self::RouteConflict => "route_conflict",
            Self::ModuleConflict => "module_conflict",
            Self::DependencyInactive => "dependency_inactive",
            Self::LockMismatch => "lock_mismatch",
            Self::AuthorityLockMissing => "authority_lock_missing",
            Self::VersionMismatch => "version_mismatch",
            Self::DeploymentDefinition => "invalid_deployment_definition",
            Self::Manifest(code) => code.as_str(),
        }
    }
}

/// Lifecycle diagnostic with safe committed-state context when applicable.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct LifecycleError {
    code: LifecycleCode,
    message: std::borrow::Cow<'static, str>,
    cause: Option<LifecycleCause>,
    module: Option<Box<ModuleId>>,
    committed: Option<Publication>,
}

impl LifecycleError {
    /// Constructs a diagnostic using a static, credential-free message.
    #[must_use]
    pub const fn new(code: LifecycleCode, message: &'static str) -> Self {
        Self {
            code,
            message: std::borrow::Cow::Borrowed(message),
            cause: None,
            module: None,
            committed: None,
        }
    }

    #[implements("FR-203-AC-1", "FR-203-AC-5")]
    pub(super) fn withdrawn(record: &crate::Withdrawal) -> Self {
        let mut error = Self::new(
            LifecycleCode::ReleaseWithdrawn,
            "The catalog withdrew this release.",
        );
        error.message = std::borrow::Cow::Owned(record.to_string());
        error.with_module(&record.module)
    }

    /// Attaches the condition that produced this refusal.
    #[must_use]
    pub const fn with_cause(mut self, cause: LifecycleCause) -> Self {
        self.cause = Some(cause);
        self
    }

    /// Names the module that the refusal is about.
    #[must_use]
    pub fn with_module(mut self, module: &ModuleId) -> Self {
        self.module = Some(Box::new(module.clone()));
        self
    }

    /// Returns the refused module, when the refusal is about one module.
    #[must_use]
    pub fn module(&self) -> Option<&ModuleId> {
        self.module.as_deref()
    }

    /// Returns the stable lifecycle condition.
    #[must_use]
    pub const fn code(&self) -> LifecycleCode {
        self.code
    }

    /// Returns the condition behind the code, when the code covers several.
    #[must_use]
    pub const fn cause(&self) -> Option<LifecycleCause> {
        self.cause
    }

    /// Returns the known durable phase when a later operation failed.
    #[must_use]
    pub const fn committed(&self) -> Option<&Publication> {
        self.committed.as_ref()
    }

    pub(super) fn after(mut self, committed: Publication) -> Self {
        if self.committed.is_none() {
            self.committed = Some(committed);
        }
        self
    }
}

pub(super) type Result<T> = std::result::Result<T, LifecycleError>;

pub(super) fn invalid() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::StateInvalid,
        "Module lifecycle state is invalid.",
    )
}

pub(super) fn storage() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::StorageUnavailable,
        "Module lifecycle storage is unavailable.",
    )
}

/// Names the storage condition behind a failed staging operation.
#[implements("FR-061-AC-7")]
#[allow(
    clippy::needless_pass_by_value,
    reason = "call sites pass this function to `map_err`"
)]
pub(super) fn storage_failure(error: io::Error) -> LifecycleError {
    let message = match error.kind() {
        io::ErrorKind::StorageFull => "Module lifecycle storage has no space left.",
        io::ErrorKind::QuotaExceeded => "The disk quota of module lifecycle storage is used up.",
        io::ErrorKind::ReadOnlyFilesystem => "Module lifecycle storage is read-only.",
        io::ErrorKind::PermissionDenied => "Access to module lifecycle storage is denied.",
        _ => return storage(),
    };
    LifecycleError::new(LifecycleCode::StorageUnavailable, message)
}

/// A scope-local, never-reused generation serial.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct GenerationId(pub(super) u64);

impl std::fmt::Display for GenerationId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

macro_rules! serial_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            pub(super) scope: [u8; 32],
            pub(super) generation: GenerationId,
            pub(super) index: u32,
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "{}-{}-{}", hex::encode(self.scope), self.generation, self.index)
            }
        }
    };
}

serial_id!(/// A receipt identity scoped by its enclosing state store.
    ReceiptId);
serial_id!(/// A module activation identity scoped by its enclosing state store.
    ActivationId);

impl std::str::FromStr for ReceiptId {
    type Err = LifecycleError;

    fn from_str(value: &str) -> Result<Self> {
        let malformed =
            || LifecycleError::new(LifecycleCode::ReceiptMissing, "Receipt ID is malformed.");
        let (scope, serial) = value.split_once('-').ok_or_else(malformed)?;
        let (generation, index) = serial.split_once('-').ok_or_else(malformed)?;
        let mut key = [0_u8; 32];
        hex::decode_to_slice(scope, &mut key).map_err(|_| malformed())?;
        let receipt = Self {
            scope: key,
            generation: GenerationId(generation.parse().map_err(|_| malformed())?),
            index: index.parse().map_err(|_| malformed())?,
        };
        if receipt.generation.0 == 0 || receipt.to_string() != value {
            return Err(malformed());
        }
        Ok(receipt)
    }
}

/// Operator-issued authorization serial.
///
/// A provider never issues a serial again that a retained activation references.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct TrustId(pub u64);

/// Scope and provenance bound to the exact artifact trust decision.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactOrigin {
    /// Published package from the locked catalog source.
    Catalog,
    /// Captured candidate from an explicitly selected canonical directory.
    Link {
        /// Canonical local directory, independent of the captured content address.
        directory: PathBuf,
    },
}

/// Input to trust and package providers.
#[derive(Clone, Copy, Debug)]
pub struct ArtifactRequest<'a> {
    /// Independently selected lifecycle scope.
    pub scope: &'a InstallScope,
    /// Exact catalog or local snapshot selection.
    pub identity: &'a ArtifactIdentity,
    /// Independent package or link provenance.
    pub origin: &'a ArtifactOrigin,
}

/// Remote I/O policy for a package provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtifactAccess {
    /// Read only local sources and eligible cached package objects.
    Offline,
    /// The configured source transport may be used.
    Online,
}

/// A source adapter providing inert exact package bytes and validated release metadata.
pub trait ArtifactProvider {
    /// Classifies the exact source presented for approval.
    fn module_origin(&self, request: ArtifactRequest<'_>) -> crate::ModuleOrigin {
        request.identity.origin()
    }

    /// Command assignments from validated registrations at approval time.
    ///
    /// # Errors
    /// Refuses inconsistent index snapshots.
    fn assignments(&self) -> Result<Vec<(crate::CatalogSourceId, crate::RootAssignment)>> {
        Ok(Vec::new())
    }

    /// Review bound to the exact selected catalog artifact, if any.
    #[must_use]
    fn review(&self, _request: ArtifactRequest<'_>) -> Option<crate::ReviewRecord> {
        None
    }

    /// Registration to bind to this catalog receipt, independent of later registry edits.
    #[must_use]
    fn registration(&self, request: ArtifactRequest<'_>) -> Option<[u8; 32]>;

    /// Whether the distribution itself carries the package of this exact artifact.
    #[must_use]
    fn is_bundled(&self, _request: ArtifactRequest<'_>) -> bool {
        false
    }

    /// Find the authoritative release declaration for the entire artifact identity.
    ///
    /// # Errors
    /// Returns a typed source or metadata failure.
    fn release(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogRelease>;

    /// Open the exact raw tar package as an inert byte stream.
    ///
    /// # Errors
    /// Returns a typed failure if no eligible package is available.
    fn open(&self, request: ArtifactRequest<'_>, access: ArtifactAccess) -> Result<Box<dyn Read>>;
}

/// Authority supplied by host composition for the whole trust domain.
pub trait Authority {
    /// Acquires a read guard ordered against provider-side revocation.
    ///
    /// # Errors
    /// Returns the typed condition when trusted state cannot be opened.
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>>;
}

/// Short-lived read lease over the current persisted trust and grant policy.
pub trait AuthorityRead {
    /// Confirm that this lease still guards the policy at the point of use.
    /// Providers whose read guard excludes every change for its entire lifetime
    /// have no additional work. Replaceable file guards must check their identity.
    ///
    /// # Errors
    /// Refuses an operation whose original guard or decision was displaced.
    fn confirm_current(&self) -> Result<()> {
        Ok(())
    }

    /// Selects the current authorization for the exact scope, identity and provenance.
    ///
    /// # Errors
    /// Denies untrusted or unavailable authority.
    fn authorization(&self, request: ArtifactRequest<'_>) -> Result<TrustId>;

    /// Selects current catalog authority for the exact approved registration.
    ///
    /// # Errors
    /// Refuses if the provider cannot prove that registration binding.
    fn registered_authorization(
        &self,
        _request: ArtifactRequest<'_>,
        _approval: &super::authority::RegisteredApproval,
    ) -> Result<TrustId> {
        Err(LifecycleError::new(
            LifecycleCode::TrustDenied,
            "The catalog registration has no matching authority.",
        ))
    }

    /// Finds the current grant for one operation on the exact command path.
    ///
    /// # Errors
    /// Denies a missing, stale or mismatched grant.
    fn grant(
        &self,
        binding: &ContributionBinding,
        command: &[String],
        operation: &Operation,
    ) -> Result<OperationGrant>;
}

/// Static host-owned inputs to canonical admission.
pub struct AdmissionContext<'a> {
    /// Classification fixed during the original installation.
    pub party: crate::ModuleOrigin,
    /// Candidate installation scope.
    pub scope: &'a InstallScope,
    /// Reserved host command roots.
    pub reserved_roots: &'a BTreeSet<String>,
}

/// Result returned by the host's canonical static admission adapter.
pub struct Admitted<M> {
    /// Shared canonical manifest representation supplied by the adapter.
    pub manifest: M,
    /// Canonical contribution projection for comparison with the resolver lock.
    pub contributions: Vec<ContributionDeclaration>,
}

/// Static canonical module validation supplied by the host.
pub trait Admission {
    /// Canonical manifest type used on both sides of persistence.
    type Manifest: Clone + DeserializeOwned + Eq + Serialize;

    /// Admit a sealed materialization against current host policy.
    ///
    /// # Errors
    /// Returns typed admission or compatibility failure.
    fn admit(
        &self,
        context: AdmissionContext<'_>,
        identity: &ArtifactIdentity,
        sealed: &Path,
    ) -> Result<Admitted<Self::Manifest>>;
}

/// One explicit contribution selection with its exact, scope-local activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContributionBinding {
    /// Scope in which the binding was selected.
    pub scope: InstallScope,
    /// Qualified installed owner.
    pub module: ModuleId,
    /// Exact receipt in the selected scope.
    pub receipt: ReceiptId,
    /// Exact active generation-independent ID for this module.
    pub activation: ActivationId,
    /// Typed contribution in the admitted manifest.
    pub contribution: ContributionKey,
}

/// Retained receipt history, independent of present execution authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptState {
    /// The receipt is known to have never been activated.
    Installed,
    /// The committed selection names this exact receipt, even if trust has lapsed.
    Active,
    /// A different activation is known to have displaced this receipt.
    Superseded,
    /// The stored generation cannot distinguish never-active from formerly active.
    Unknown,
}

/// Why a listing cannot establish an inactive receipt's earlier use.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryReason {
    /// The original generation schema never recorded replacement history.
    HistoryUnrecorded,
}

/// One row of a scoped lifecycle result.
#[derive(Clone, Debug, Serialize)]
pub struct ModuleListing {
    /// Publisher from the admitted module identity.
    pub publisher: String,
    /// Source classification at installation.
    pub party: crate::ModuleOrigin,
    /// Review retained from the approved catalog selection.
    pub review: Option<crate::ReviewRecord>,
    /// Exact artifact.
    pub artifact: ArtifactIdentity,
    /// Exact retained receipt.
    pub receipt: ReceiptId,
    /// State proven by this generation, independent of any refusal to execute.
    pub state: ReceiptState,
    /// Missing history behind an unknown state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<HistoryReason>,
    /// Environment grants pinned to each root in this receipt.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assignments: Vec<crate::RootAssignment>,
    /// The selecting activation, when active.
    pub activation: Option<ActivationId>,
    /// Current reason a selected activation cannot be used.
    pub ineligible: Option<LifecycleCode>,
    /// Modules that this receipt needs.
    #[serde(skip)]
    pub dependencies: Vec<ModuleId>,
}

/// Durable phase exposed on normal results and post-commit failures.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitPhase {
    /// The operation selected the existing state.
    Unchanged,
    /// Receipts are installed, with the previous active set.
    Installed,
    /// The proposed activation has committed.
    Active,
    /// Exact receipt removal has committed.
    Removed,
    /// Explicit repair made the observed reference authoritative.
    Repaired,
}

/// Result of a lifecycle publication or explicit repair.
#[derive(Clone, Debug, Serialize)]
pub struct Publication {
    /// Last known durable generation.
    pub generation: GenerationId,
    /// Whether the operation installed, activated, removed or repaired state.
    pub phase: CommitPhase,
    /// Exact receipt IDs affected by the operation.
    pub receipts: Vec<ReceiptId>,
}

/// Deterministic lifecycle transition boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailurePoint {
    /// An inert candidate is protected in private staging.
    Staged,
    /// Lifecycle directories are visible and their parents have yet to be synced.
    DirectorySync,
    /// Genesis reference is visible and its parent has yet to be synced.
    GenesisReferenceSync,
    /// Scope enrollment is visible and its parent has yet to be synced.
    EnrollmentSync,
    /// Verified content is visible and its parent has yet to be synced.
    ContentSync,
    /// The complete proposed generation is durable and no intent has been written.
    Prepared,
    /// A reference is visible and its directory has yet to be synced.
    ReferenceSync,
    /// An intent is ready to be removed.
    RetireRemove,
    /// An intent was unlinked and its parent has yet to be synced.
    RetireSync,
    /// The receipt transition is durable and the activation has not started.
    Installed,
    /// The activation is durable and the caller has yet to receive the result.
    Activated,
}

/// Injectable cancellation and I/O boundary for lifecycle operations.
pub trait LifecycleControl {
    /// Records evidence without performing any terminal or provider I/O under the writer lock.
    fn record(&self, _event: super::ModuleLifecycleEvent) {}

    /// Returns whether the caller requested cancellation.
    fn cancelled(&self) -> bool {
        false
    }

    /// Observes a boundary and optionally injects an I/O failure.
    ///
    /// # Errors
    /// Returns a synthetic error in a fault-injection caller.
    fn checkpoint(&self, _point: FailurePoint) -> io::Result<()> {
        Ok(())
    }
}

/// Normal operation without cancellation or failure injection.
pub struct Uninterrupted;

impl LifecycleControl for Uninterrupted {}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "super::receipt::StoredReceipt")]
pub(super) struct Receipt {
    pub(super) enriched: bool,
    pub(super) party: crate::ModuleOrigin,
    pub(super) review: Option<crate::ReviewRecord>,
    pub(super) assignments: Vec<crate::RootAssignment>,
    pub(super) registration: Option<[u8; 32]>,
    pub(super) id: ReceiptId,
    pub(super) artifact: ArtifactIdentity,
    pub(super) origin: ArtifactOrigin,
    pub(super) verification: TrustId,
    pub(super) seal: ArtifactDigest,
    pub(super) manifest: Box<serde_json::value::RawValue>,
    pub(super) lock: Box<serde_json::value::RawValue>,
    pub(super) dependencies: Vec<(ModuleId, ReceiptId)>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Activation {
    pub(super) module: ModuleId,
    pub(super) id: ActivationId,
    pub(super) receipt: ReceiptId,
    pub(super) trust: Vec<(ReceiptId, TrustId)>,
}

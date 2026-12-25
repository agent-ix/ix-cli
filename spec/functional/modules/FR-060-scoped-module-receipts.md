---
id: FR-060
title: "Scoped module receipts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: derives_from
---

# Scoped module receipts

## Description

When the marketplace records an installation, the marketplace shall bind the
selected scope, admitted module and exact dependency resolution to the verified
artifact in one immutable `InstallReceipt`. A receipt records verification
evidence from installation. Current authorization also requires the committed
activation and current trust policy.

## Behavior

### Install receipt

| Required field | Type | Invariant |
|---|---|---|
| `receipt_id` | `ReceiptId` | Identifies this receipt within its scope and is never reassigned. |
| `scope` | `InstallScope` | Bound to the canonical IX state root. |
| `artifact` | `ArtifactIdentity` | Identifies the exact verified artifact. |
| `trust_evidence` | `VerificationEvidence` | Bound to the receipt's artifact identity and the operator-controlled trust decision used to verify it. |
| `manifest` | `ModuleManifest` | Holds the canonical declarations accepted by admission from this artifact. Persisted entrypoint references remain artifact-relative. |
| `artifact_ref` | `ImmutableArtifactRef` | References IX-owned content sealed for publication. |
| `resolution_lock` | `ResolutionLock` | Binds the exact scoped resolution including pinned dependency and contribution references. |
| `dependencies` | `ReceiptDependencies` | Maps each direct dependency selected by the lock to one retained `ReceiptId` in the same scope. Following these edges yields the exact receipt closure. Two receipts for the same artifact remain distinct if their selected closures differ. |

### Domain boundaries

| Domain value | Authority and invariant |
|---|---|
| `CatalogSourceId`, `PublisherId`, `ModuleId` | The catalog source ID identifies a configured source. A qualified module ID contains the publisher ID and canonical module name from the module contract. The host binds that publisher to the source using operator trust policy. |
| `ArtifactIdentity` | Exact tuple of source ID, qualified module ID, version, platform and `ArtifactDigest`. Repository or archive locations are locators for bytes. A link path is a source locator with locally approved provenance. |
| `InstallScope` | Closed alternatives `User(root)` and `Project(root, project)` use the host's validated canonical config root and, for an approved project, its canonical project identity. Directory aliases resolve to the same identity. Different roots, projects and scope kinds have separate storage keys and writer locks. |
| `ResolutionLock` and `InstallApproval` | A lock names the exact same-scope artifact closure and pinned contributions in canonical order before receipt IDs are allocated. Approval is scoped host authority for that exact lock and requested action. A rollback approval also identifies the selected retained receipts. A lock or manifest read from project data conveys no approval. |
| `VerificationEvidence` | Records the source and publisher binding and applicable trust evidence for the exact artifact identity. The operator's trust store owns authority, including revocation. A cache entry, receipt or manifest assertion cannot create authority. |
| `ScopeGeneration` and `ModuleActivation` | A generation is the immutable committed snapshot of available receipts and active modules in one scope. A module activation identifies one module and one receipt, records the current trust authorizations for its exact receipt closure, and has one never-reused `ActivationId` shared by all of its contributions. The ID survives unrelated generation changes. |
| `RouteBinding` and `ReceiptLease` | A binding carries its scope, receipt, module activation ID and typed contribution reference. A receipt lease pairs the short authorization lease for operation start with the pin that retains the immutable artifact or contribution input for use. Path strings, receipt IDs and cached bindings alone convey no lease. Only the marketplace issues the lease. |
| `TrustPolicy` and `OperationGrant` | Trust policy records scoped or shared operator approvals. A `TrustAuthorizationId` identifies one grant of artifact trust and is never reused after revocation. An operation grant binds one exact module activation, command and operation under the host broker contract. Artifact trust and mediated operation grants have separate revocation effects. |

When installing the resolved set, the marketplace shall assign or select the
receipt IDs for all lock nodes and verify that every receipt edge agrees with
the node's exact artifact and dependency closure before publishing receipts.
When publishing a module activation, the marketplace shall require each
receipt in its dependency closure to be selected by an activation in the
same proposed generation. Dependency edges pin receipt IDs. Each dependency
activation retains its own activation ID.

The marketplace shall reuse the current module contract's manifest, module
identity and admission types. The in-memory `AdmittedModule` is a result of
admission against a verified artifact and the current host context. It owns
resolved entrypoints for that context. The marketplace owns the lifecycle records and uses their
shared types on both sides of persistence and internal ports. If a persisted
record has an unsupported format, unknown fields or variants, or a malformed
value, then the marketplace shall return `state_invalid` for that record. The
host derives module storage namespaces under
[ADR-001](../../architecture/ADR-001-rust-ix-host.md). Lifecycle records carry
credential references or grant identifiers where needed. They carry no
credential values.

While a previous Rust release is a supported rollback target, the
marketplace shall publish only state formats that release can reopen while
enforcing the current approvals, activation and revocation rules.
[Native distribution rollback](../host/FR-057-distribution-update-and-parity.md)
owns the compatibility window and incompatible-format refusal.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-060-AC-1 | The receipt contract includes typed fields for scope, exact artifact, verification evidence, admitted manifest, immutable reference, exact lock and direct dependency receipt IDs. A module activation binds an exact receipt and its closure's trust authorizations, and every contribution references that module's activation ID. | Inspection |
| FR-060-AC-2 | The scope contract distinguishes user versus project and separates roots and project identities. Host-managed storage names derive from qualified module IDs under ADR-001. | Inspection |
| FR-060-AC-3 | Each versioned lifecycle record has one type shared by reader and writer. Its schema admits neither undeclared data nor credential values. | Inspection |
| FR-060-AC-4 | Reopening a record with an unknown field, a scope different from the containing store, a malformed identity or an unsupported format produces `state_invalid`. None yields an authorized binding. | Test |

## Dependencies

- [Rust IX host contract](../host/FR-047-rust-host-contract.md)
- [Module installation and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Module conformance and recovery verification](https://linear.app/agent-ix/issue/AGE-2359)

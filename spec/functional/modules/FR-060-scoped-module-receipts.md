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

The formats move forward only. An earlier `ix` need not read the state that a
later one wrote. [Native distribution](../host/FR-057-distribution-update-and-parity.md)
refuses to switch to a binary that does not read the formats of the active one.

### Persisted lifecycle records

The marketplace shall interpret the following JSON records together, including
inactive receipts, retained generations used for recovery or ID allocation,
and every enrolled user and project scope of the root. A successful decode
alone grants no authority.

| Record | Binding the reader and writer shall preserve |
|---|---|
| Module generation, version 1 or 2 | `version`, canonical `scope` (root and optional project), generation `id`, `receipts` and `active`. Each activation binds `module`, activation `id`, `receipt` and the exact `trust` pairs of receipt and trust ID for its closure. Version 2 also binds `history` under [FR-208](./FR-208-report-module-state.md). |
| Publication v1 | Enrollment binds scope to store. Current and serial records bind version and generation ID. Intent binds version, scope, predecessor, successor, phase and affected receipts. [FR-063](./FR-063-recover-module-publication.md) governs recovery. Reading for compatibility never commits or retires an intent. |
| Module authority, version 1 or 2 | [FR-130](./FR-130-persist-operator-authority.md) binds `version`, `root`, high-water `serial`, `trust` and `grants`. Keep exact trust IDs, artifacts and origins, activation-specific operation bindings and revocations. Version 2 also binds `registrations`. Neither receipt verification nor an old generation restores a revoked ID. |
| Withdrawal decisions | The existing unversioned array per registration retains each module, version, digests, status, reason, optional replacement and revision under [FR-203](../catalog/FR-203-withdrawn-releases.md). Check it offline, even after source removal. Reusing a source ID at another location never transfers or lifts a decision. |

The trust record shall retain each scope, artifact, origin and trust ID.
Each grant retains its ID, project, module, receipt, activation, command,
operation, audience and optional secret name. [FR-064](./FR-064-authorize-module-use.md)
governs live use. Withdrawal decisions use the
exact 32-byte registration key, the SHA-256 of the bound source record,
including the endpoint digest for a private source. An absent ledger means
no recorded decisions for that registration. An unreadable ledger never
counts as an empty one.

### Receipts already stored in generation version 1

Every receipt has exactly the base members `id`, `artifact`, `origin`,
`verification`, `seal`, `manifest`, `lock` and `dependencies` plus the
additions for one row below. The artifact binds the source, qualified module,
version, platform and digest. Origin is `catalog` or `link` with a canonical
directory. The reader shall validate the seal and the exact manifest, lock,
same-scope dependency edges and activation bindings before authorizing use.

| Input under version 1 | Additional receipt members |
|---|---|
| Original (`rust-v0.1.0`) | None. |
| Catalog review and withdrawals (`a3650f6`) | `review` (reviewer and date, or null) and `registration` (the 32-byte source binding, null for a link). |
| Enriched (`83bf2a1`) | Both preceding members plus `party` (`linked`, `first_party` or `community`). Optional `assignments` holds approved root, module and environment patterns per assignment. Omission means an empty list. |

The candidate shall recognize each complete historical shape without rewriting
it. Read each receipt independently, preserving the original bytes of the
manifest and lock. A missing optional value carries no evidence. The reader
shall reject a broken extension before considering the original shape.
Duplicate or unknown members, partial
extensions, invalid types, inconsistent scope or references, contradictory
origins and unsupported versions yield `state_invalid` without publication.
The same rules apply when scanning retained generations. Existing authority
and catalog errors retain their own refusals.

The candidate shall recover only facts verified for that exact installation.
A validated linked origin and its matching trust decision establish the local
binding. A linked receipt has no catalog review, registration or assignments.
A catalog receipt needs evidence binding the artifact to its original
registration. Validate the recorded party and grants against that binding
and the exact approved module, root and variable list. A missing party never
implies first-party approval. A name, today's source list or a newly fetched index cannot
supply that evidence. The host shall preserve recorded review and assignment
decisions under [FR-202](../catalog/FR-202-listing-provenance.md) and
[FR-200](../optional/FR-200-reserve-tool-roots.md). Missing evidence never
confers review, first-party rights, reserved commands or extra variables.
If required authority is unproven, the host shall allow read-only inventory
with the uncertainty identified, deny use with `trust_denied` before spawn
and require fresh verified approval before use. No approval clears a withdrawal.
The host shall continue to enforce [FR-201](../optional/FR-201-tool-module-environment.md)
and require a current authorization for each dependency before dispatch.

### Catalog receipts and their registration

The marketplace shall install catalog releases in every build. Every publication
writes a generation of version 2, in which a catalog receipt needs a trust
decision that binds its registration. The receipt records the exact registration,
provenance classification, review and approved root assignments. Publication
pointers, intents, allocator serials and scope enrollment retain their version 1
wire forms.

Approving a catalog plan persists an authority record of version 2. Its
`registrations` map keys exact trust IDs to registration, party, review and
assignments. A later receipt can use an ID only for the matching scope,
artifact and recorded approvals. A different registration or assigned
environment requires a new decision. Revocation removes the grant and its
binding and keeps the authority record at version 2. The marketplace shall
refuse a trust decision for a catalog artifact without this binding with
`approval_required`.
Approval must cover the exact scoped selection, lock, digests and provenance
presented. An approval in advance names only a root version, so it authorizes no
catalog plan by itself. It authorizes a plan only when the distribution fixes
everything else, which requires all of these:

- The plan has one root, and its module and version are the approved ones.
- Every artifact of the plan, dependencies included, has the source `official`. The
  [bundled catalog](../catalog/FR-186-official-catalog.md) lists it with the same
  module, version, platform and digest, and holds its package file.
- The plan contains no linked content and no root assignment.
- The plan is a first installation, or every module of it is already active exactly as
  planned. It is a first installation if all of these hold:
  - The current generation of the scope holds no receipt of a planned module, active or
    not. After the whole set is removed, an install is therefore a first installation
    again.
  - No generation of any scope of the root, current or earlier, recorded a receipt of a
    planned module whose trust is now withdrawn.
  - No other active module owns a planned command.
- For a first installation, every carried package has the planned digest and passes
  admission, and the lock agrees with each release and manifest.

The operator chose the distribution, and its index names the exact digests. An approval
in advance therefore never updates, downgrades or completes an installed set, and never
trusts a module again whose recorded receipt lost its trust. A revocation leaves no other
trace: if a module was trusted and revoked but never installed, then an approval in
advance can trust it. The host shall verify all conditions
before it records trust, and shall still present the full plan. If one condition fails, then the host shall ask for approval as if nothing
was approved in advance.

The approval prompt shows the source ID and the full registration fingerprint,
including when the same ID is registered at a different location. It does not
print the private endpoint or credential reference.

If the registration of a planned catalog artifact is unavailable, then the
marketplace shall refuse the plan with `release_metadata_unavailable` before the
first persistent effect.

### Changes to a scope with version 1 receipts

Every lifecycle change shall work in a scope that retains receipts of an earlier
`ix`. This includes install, link, activation, update, module rollback, removal,
repair, reclaim, source registration and index refresh. The marketplace shall
carry each retained receipt into the next generation with its members unchanged.
It shall neither add evidence to a receipt nor drop recorded evidence.

An original catalog receipt has no registration. Its unproven authority denies
its use with `trust_denied`, and blocks no other module. An enriched catalog
receipt remains usable until the next publication in its scope. After that, use
needs a trust decision that binds the registration.
A fresh approved install of the same release supplies that decision. The operator
can then uninstall the unproven receipt.

### Withdrawal decisions

The marketplace shall write new withdrawal decisions to the ledger of the exact
registration before it publishes the catalog snapshot, so the ledger is never
older than the published snapshot. An interrupted refresh can therefore apply a
decision early, including a `lifted` one, but cannot lose one. Recovery from a
mistaken decision is a `lifted` record with a higher revision under
[FR-203](../catalog/FR-203-withdrawn-releases.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-060-AC-1 | The receipt contract includes typed fields for scope, exact artifact, verification evidence, admitted manifest, immutable reference, exact lock and direct dependency receipt IDs. A module activation binds an exact receipt and its closure's trust authorizations, and every contribution references that module's activation ID. | Inspection |
| FR-060-AC-2 | The scope contract distinguishes user versus project and separates roots and project identities. Host-managed storage names derive from qualified module IDs under ADR-001. | Inspection |
| FR-060-AC-3 | Each versioned lifecycle record has one type shared by reader and writer. Its schema admits neither undeclared data nor credential values. | Inspection |
| FR-060-AC-4 | Reopening a record with an unknown field, a scope different from the containing store, a malformed identity or an unsupported format produces `state_invalid`. None yields an authorized binding. | Test |
| FR-060-AC-5 | Original linked, original catalog, review and registration, enriched and assigned receipts in user and project scopes reopen without writes. Exact receipt, activation, closure, trust and grant IDs survive. Missing evidence yields no privileged variables or reserved routes. An unbound catalog artifact cannot start, even after source ID reuse. | Test |
| FR-060-AC-6 | A blocked release remains blocked offline after source removal. A higher lifted revision permits use only with valid authority. Restoring a retained activation after trust or grant revocation never restores the revoked rights. | Test |
| FR-060-AC-7 | Approve and install a catalog release. The generation and the authority record have version 2, and both hold the same registration, party, review and assignments. A link, a rollback and a removal write version 2 too. A changed registration or review needs a new approval. A direct trust request for a catalog artifact returns `approval_required`, and a plan without a registration returns `release_metadata_unavailable`. Both change no byte. | Test |
| FR-060-AC-8 | In a retained generation, a duplicate field, a partial extension, a mismatched link and party, a wrong-length registration or a broken dependency binding produces `state_invalid`. No operation uses that generation or changes the state to repair it. | Test |
| FR-060-AC-9 | Start from a version 1 scope with an original catalog receipt and its version 1 authority. The receipt is listed as `trust_denied` and cannot start. Repair and reclaim succeed, and so do an install of another catalog module, a link and a removal. The original receipt keeps its members in each new generation. A fresh approved install of the same release makes the module start, and the original receipt can then be uninstalled. | Test |
| FR-060-AC-10 | Refresh a catalog that withdraws an installed release. The ledger of that registration holds the decision and the release is blocked offline, before and after the source is removed. A higher `lifted` revision permits its use again. An index that conflicts with a recorded revision changes neither the ledger nor the snapshot. | Test |
| FR-060-AC-11 | An approval in advance of a bundled release installs it without a terminal. The authority record equals the one after an approval at a terminal, with the same registration, party and exact digest of each artifact. The approval authorizes no plan with another root version, a second root, linked content, or an artifact or dependency that the bundled catalog does not list with the planned digest or whose package it lacks. A refused plan returns `approval_required` and changes no state. | Test |
| FR-060-AC-12 | An approval in advance of the active release, in its exact state, succeeds and changes no generation and no trust decision. It is refused for a newer and an older version of the set, for a set of which a member was removed, for an installed module whose trust was revoked, also after its removal, and for a command that another active module owns. Each refusal returns `approval_required` and keeps all modules and trust decisions. | Test |
| FR-060-AC-13 | An approval in advance is refused with `approval_required` when a carried package has other bytes than its digest, when the lock names a dependency or contribution that the release does not, and when a manifest disagrees with the index. No receipt and no trust decision is recorded. | Test |

## Dependencies

- [Rust IX host contract](../host/FR-047-rust-host-contract.md)
- [Module installation and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Module conformance and recovery verification](https://linear.app/agent-ix/issue/AGE-2359)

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

### Persisted lifecycle records

The marketplace shall interpret the following JSON records together, including
inactive receipts, retained generations used for recovery or ID allocation,
and every enrolled user and project scope of the root. A successful decode
alone grants no authority.

| Record | Binding the reader and writer shall preserve |
|---|---|
| Module generation v1 | `version`, canonical `scope` (root and optional project), generation `id`, `receipts` and `active`. Each activation binds `module`, activation `id`, `receipt` and the exact `trust` pairs of receipt and trust ID for its closure. |
| Publication v1 | Enrollment binds scope to store. Current and serial records bind version and generation ID. Intent binds version, scope, predecessor, successor, phase and affected receipts. [FR-063](./FR-063-recover-module-publication.md) governs recovery. Reading for compatibility never commits or retires an intent. |
| Module authority v1 | [FR-130](./FR-130-persist-operator-authority.md) binds `version`, `root`, high-water `serial`, `trust` and `grants`. Keep exact trust IDs, artifacts and origins, activation-specific operation bindings and revocations. Neither receipt verification nor an old generation restores a revoked ID. |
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

### Writes during the supported rollback window

Before any durable change the marketplace shall determine whether the pinned
reader can enforce the whole resulting state under the same approvals.
This includes trust and grant changes, install, link, activation, update,
module rollback, removal, recovery, source registration and index refresh.
The decision covers every affected scope and dependency under the same
publication and authority guards as the change.

With `rust-v0.1.0` pinned, the candidate shall write the original receipt
shape for representable changes, including installation and activation of a
trusted local link with an ordinary route, replacement of that link and
revocation of its trust or operation grant. The previous host must enforce
the same allow and deny decisions. Mandatory authority that it cannot enforce
makes the change unrepresentable, even if it can parse every file. Examples
include a new approval that requires a registration binding or a review,
an assignment that authorizes additional variables, and a decision that
depends on a withdrawal unknown to that reader.

For such a change the candidate shall return `rollback_incompatible` (Refused)
with the affected record kind and pinned reader before the first persistent
effect. This includes accepting an index that needs a new durable withdrawal
decision. Refuse the whole refresh before publishing a snapshot or changing
the decision ledger. Keep prior blocks effective. Refusal leaves enrollment,
serials, content, intents, pointers, generations, authority, caches and decisions
unchanged. The host shall neither discard richer fields nor move decisions
into a file the pinned reader ignores to permit a write or switch.
It shall never authorize installation or execution from an index it refused.
A successful read of richer state does not authorize changing it in this
window. Recovery requiring an incompatible write stays blocked pending a
separately approved recovery plan.

Any future writer of additional authority shall use an explicit new format
under a separately approved window and recovery plan. This contract permits
no automatic migration or change of rollback target.

### Draft registered catalog writer

The private `catalog-writer-draft` build is for qualification in a
disposable root. The default build retains the supported window above.
Neither the draft capability nor a successful test authorizes distribution,
conversion of a live root, or any change to the supported rollback reader.

The draft creates a generation v2 when publishing a registered catalog
receipt. Its envelope remains scoped and its receipt records the exact
registration, provenance classification, review and approved root assignments.
It preserves typed receipt IDs, closure edges and active bindings. The scope
continues to write v2 after removal of the last registered receipt. Publication
pointers, intents, allocator serials and scope enrollment retain their v1
wire forms. Standalone local links continue to use v1 when the scope has never
published v2. Original and enriched v1 inputs remain readable without a
rewrite, and the draft does not automatically rewrite historic enriched v1
generations to v2.

Approving a catalog plan persists a v2 authority record. Its
`registrations` map keys exact trust IDs to registration, party, review and
assignments. A later receipt can use an ID only for the matching scope,
artifact and recorded approvals. A different registration or assigned
environment requires a new decision. Revocation removes the grant and its
binding and keeps the authority record at v2. Ordinary isolated v1 roots
continue to accept explicit link, operation-grant and revocation writes.
No root-version-only preapproval may authorize a catalog plan. Approval must
cover the exact scoped selection, lock, digests and provenance presented.
The approval prompt shows the source ID and the full registration fingerprint,
including when the same ID is registered at a different location. It does not
print the private endpoint or credential reference.

The draft also publishes new withdrawal decisions. It writes them to the existing
decision ledger of the exact registration before it publishes the catalog
snapshot, so the ledger is never older than the published snapshot. An
interrupted refresh can therefore apply a decision early, including a `lifted`
one, but cannot lose one. The pinned reader ignores the ledger. A root with a
recorded decision is therefore ineligible for a switch back to `rust-v0.1.0`,
including after the decision is lifted. Recovery from a mistaken decision is a `lifted` record with a higher
revision under [FR-203](../catalog/FR-203-withdrawn-releases.md). The default
build continues to refuse the whole refresh.

Generation v2 is a known format in every build. The default build does not
support it. It shall refuse to list, use, repair or change a scope whose
selected generation is a valid v2 with `rollback_incompatible`, and shall
leave the stored bytes unchanged. An invalid v2 generation and every other
version yield `state_invalid`.
Damage elsewhere shall not hide this refusal. Repair of a lost authority lock
shall examine every retained generation of every scope, and shall restore
nothing while one of them is a valid v2.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-060-AC-1 | The receipt contract includes typed fields for scope, exact artifact, verification evidence, admitted manifest, immutable reference, exact lock and direct dependency receipt IDs. A module activation binds an exact receipt and its closure's trust authorizations, and every contribution references that module's activation ID. | Inspection |
| FR-060-AC-2 | The scope contract distinguishes user versus project and separates roots and project identities. Host-managed storage names derive from qualified module IDs under ADR-001. | Inspection |
| FR-060-AC-3 | Each versioned lifecycle record has one type shared by reader and writer. Its schema admits neither undeclared data nor credential values. | Inspection |
| FR-060-AC-4 | Reopening a record with an unknown field, a scope different from the containing store, a malformed identity or an unsupported format produces `state_invalid`. None yields an authorized binding. | Test |
| FR-060-AC-5 | Original linked, original catalog, review and registration, enriched and assigned receipts in user and project scopes reopen without writes. Exact receipt, activation, closure, trust and grant IDs survive. Missing evidence yields no privileged variables or reserved routes. An unbound catalog artifact cannot start, even after source ID reuse. | Test |
| FR-060-AC-6 | A blocked release remains blocked offline after source removal. A higher lifted revision permits use only with valid authority. Restoring a retained activation after trust or grant revocation never restores the revoked rights. | Test |
| FR-060-AC-7 | Each incompatible install, update, grant expansion or withdrawal refresh returns `rollback_incompatible` with zero persisted changes. Repeat with a retained receipt that would lose an assignment, an environment grant or a registration. The refusal precedes publication in every scope. | Test |
| FR-060-AC-8 | In a retained generation, a duplicate field, a partial extension, a mismatched link and party, a wrong-length registration or a broken dependency binding produces `state_invalid`. No operation uses that generation or changes the state to repair it. | Test |
| FR-060-AC-9 | Read, repair and change a scope whose selected generation is a valid v2 with the default build. Each operation returns `rollback_incompatible` and changes no byte. A v2 generation with an undeclared field and a generation of version 3 return `state_invalid`. Remove the authority lock, keep a valid v2 in one scope, and damage another scope, an enrollment or the pointer of the same scope. Repair of the lock returns `rollback_incompatible` and creates no lock. | Test |
| FR-060-AC-10 | With the draft writer, refresh a catalog that withdraws an installed release. The ledger of that registration holds the decision, the release is blocked offline, and the native switch guard returns `rollback_incompatible`. It still does after a higher `lifted` revision. The default build refuses the same refresh and writes no ledger or snapshot. | Test |

## Dependencies

- [Rust IX host contract](../host/FR-047-rust-host-contract.md)
- [Module installation and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Module conformance and recovery verification](https://linear.app/agent-ix/issue/AGE-2359)

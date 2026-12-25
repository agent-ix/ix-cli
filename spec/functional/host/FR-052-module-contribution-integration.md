---
id: FR-052
title: "Module discovery and host integration"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-063"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
---

## Description

IX shall accept one verified module identity across resolution, admission, installation and use. The [module lifecycle requirements](../modules/index.md) define the installer and activation transitions. This requirement defines what each consuming surface receives.

## Behavior

Search presents source, publisher, module, version, contribution kind and cache provenance. A scoped resolution binds concrete versions, platforms, dependencies and digests. An ambiguous unqualified request, incompatible constraint, missing offline artifact or dependency cycle produces a typed refusal with no execution. A staged artifact is immutable across verification and admission. Admission receives a host-supplied scope snapshot for protected routes, module IDs and storage namespaces.

Activation publishes one consistent registry generation under the [durable publication rules](../modules/FR-063-recover-module-publication.md). Before activation publication, the old active set remains authoritative even if a new receipt was committed as installed and inactive. After durable activation, the new complete set remains authoritative even if the caller received no result. When a publication intent remains, affected operations fail until explicit recovery validates the authoritative reference, establishes its durability and retires the intent.

For an explicit action, hand the consumer the canonical typed contribution reference and matching [receipt lease](../modules/FR-060-scoped-module-receipts.md). A receipt or cached reference alone supplies no authority. The handoff binds the contribution, install scope, receipt, current activation and immutable artifact. Local development link captures an operator-approved immutable snapshot and activates that verified snapshot through the normal admission and receipt path. Source edits take effect only after an explicit re-link, approval and verification. Author commands create, validate, fixture-test and package without activating a module. Catalog generation may emit an IX-specific index beside existing catalogs.

In passthrough mode the host supervises a verified executable, preserves native arguments and uses its scoped environment policy. SDK mode uses closed typed frames, bounded negotiation, progress and cancellation. Static metadata is sufficient for help and completion. Pinning an artifact until child exit retains bytes without blocking activation or revocation. For each broker request, acquire a short authorization lease, recheck current activation and the exact grant, validate operation, destination, audience and result shape, then proceed to secret lookup and dispatch under that lease. Release the authority lease at operation start, without waiting for child exit or operation completion. A dispatch already started follows its operation lifetime. A later request needs a new authorization.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-052-AC-1 | Two equivalent inputs produce the same scoped lock under reordered catalog results. Conflicting sources or cyclic dependencies refuse without writing an activation record. | property-based-testing |
| FR-052-AC-2 | Offline search labels cache provenance. Missing verified bytes fail preflight, including when the cached catalog lists a compatible version. | bdd-spec-by-example |
| FR-052-AC-3 | An interruption before activation publication preserves the prior active set. After durable activation the new complete generation survives interrupted result delivery. A persisted publication intent blocks affected operations until recovery confirms the authoritative reference is durable. Recovery neither replays nor rolls back the write. | fault-injection |
| FR-052-AC-4 | Help and completion use admitted static metadata. Passthrough and structured fixtures verify argv, frame identity, scoped environment, progress, valid outcome and process cleanup after cancellation. | contract-testing |
| FR-052-AC-5 | Authoring, catalog publication, installation and listing create zero cluster, profile-apply or scaffold operations. Editing a linked source leaves the approved snapshot active. New bytes launch only after explicit re-link, approval and verification. | bdd-spec-by-example |
| FR-052-AC-6 | Revocation commits while a structured child remains alive. The child's next broker request fails before secret lookup. An already-started operation may finish under its existing lifetime, and a rollback or fresh activation cannot reuse the old grant. | bdd-spec-by-example |

## Dependencies

- [Module state transitions and recovery](../modules/index.md)
- [Receipt leases and revocation](../modules/FR-064-authorize-module-use.md)
- [Host trust and executable policy](./FR-047-rust-host-contract.md)

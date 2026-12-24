---
id: FR-052
title: "Module discovery and host integration"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
---

## Description

IX shall accept one verified module identity across resolution, admission, installation and use. AGE-2363 owns installer and activation transition details. This requirement defines what each consuming surface receives.

## Behavior

Search presents source, publisher, module, version, contribution kind and cache provenance. A scoped resolution binds concrete versions, platforms, dependencies and digests. An ambiguous unqualified request, incompatible constraint, missing offline artifact or dependency cycle produces a typed refusal with no execution. A staged artifact is immutable across verification and admission. Admission receives a host-supplied scope snapshot for protected routes, module IDs and storage namespaces.

Activation publishes one consistent registry generation. A route binding, server declaration, profile reference and template reference carry the owning receipt and scope. Local development link captures an operator-approved immutable snapshot and activates that verified snapshot through the normal admission and receipt path. Source edits take effect only after an explicit re-link, approval and verification. Author commands create, validate, fixture-test and package without activating a module. Catalog generation may emit an IX-specific index beside existing catalogs.

In passthrough mode the host supervises a verified executable, preserves native arguments and uses its scoped environment policy. SDK mode uses closed typed frames, bounded negotiation, progress and cancellation. Static metadata is sufficient for help and completion. The broker binds grants to active receipt, operation, destination, audience and result shape. Lifecycle and rollback honor the current trust policy.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-052-AC-1 | Two equivalent inputs produce the same scoped lock under reordered catalog results. Conflicting sources or cyclic dependencies refuse without writing an activation record. | property-based-testing |
| FR-052-AC-2 | Offline search labels cache provenance. Missing verified bytes fail preflight, including when the cached catalog lists a compatible version. | bdd-spec-by-example |
| FR-052-AC-3 | Interrupting installation leaves the previous active contribution set executable. A complete generation exposes matching routes and data contributions together. Rollback or revocation rejects prior grants before credential lookup. | fault-injection |
| FR-052-AC-4 | Help and completion use admitted static metadata. Passthrough and structured fixtures verify argv, frame identity, scoped environment, progress, valid outcome and process cleanup after cancellation. | contract-testing |
| FR-052-AC-5 | Authoring, catalog publication, installation and listing create zero cluster, profile-apply or scaffold operations. Editing a linked source leaves the approved snapshot active. New bytes launch only after explicit re-link, approval and verification. | bdd-spec-by-example |

## Dependencies

- [Module state transitions and recovery](https://linear.app/agent-ix/issue/AGE-2363)
- [Host trust and executable policy](./FR-047-rust-host-contract.md)

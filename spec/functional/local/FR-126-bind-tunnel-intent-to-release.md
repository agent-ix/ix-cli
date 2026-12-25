---
id: FR-126
title: "Bind tunnel intent to one exact release"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
---
# FR-126: Bind tunnel intent to one exact release

## Description

When an operation requests applying or removing a tunnel overlay, the controller SHALL resolve a verified cluster identity, exact namespace and exact Helm release name before making the change.

## Behavior

A `ReleaseKey` consists of these three parts. Context aliases for the same live cluster resolve to one key. Replacement clusters receive a distinct key even if the kind name and route names are reused. Store typed versioned intent and operation states under the selected IX root using owner-only atomic writes. `DesiredHost` records whether the request derives from the selected domain or uses a validated explicit hostname. Record the previously applied owned projection and chart revision separately.

Find the release by its exact name among the Helm releases of the verified cluster. Accept `--namespace <namespace>` on expose and unexpose to select one of several releases with the same name. Without it, more than one match refuses. A recorded key remains selectable after its release is gone.

The cluster identity consists of the Docker daemon, the kind name and the member container identities. Stopping and starting the nodes preserves it. Recreating the cluster changes it. An instance replaces another one when the daemon and the kind name are equal and the members differ. The records of a replaced instance authorize nothing, and they do not bind a legacy entry. Unexpose of the same namespace and release name on the new instance deletes them. Start reports them as skipped until then.

A legacy name-only entry supplies observation or import data. It grants no automated routing authority. Accept explicit `--resolve-legacy <cluster>/<namespace>` on expose and unexpose to bind that entry only to the verified cluster and namespace. Compare the exact current legacy entry under the compatible settings lock before adopting or deleting it. Mismatch or ambiguous release selection refuses before a Helm mutation. A bound entry stays in the shared settings with its exact value recorded in the native record, and is removed by unexpose. A legacy entry supplied by the project layer cannot be bound or cleared.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-126-AC-1 | Aliases of the same cluster resolve to one key. Two clusters, a recreated cluster and two namespaces with the same name use distinct records. | Test |
| FR-126-AC-2 | Automatic reconciliation does not apply a name-only entry. Valid explicit resolution binds only the intended release. A different cluster, namespace or changed legacy value is refused before Helm. | Test |
| FR-126-AC-3 | A malformed state record or failed atomic publication yields an explicit failure. Read-only status does not rewrite the state or store credentials. | Test |
| FR-126-AC-4 | After the cluster is recreated under the same name, a legacy entry bound on the replaced instance is reported as unresolved and can be bound again. Unexpose clears the entry and deletes the records of the replaced instance. A record of another cluster still blocks the binding. | Test |

## Dependencies

- [FR-055](./FR-055-identity-and-tunnel-reconciliation.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.

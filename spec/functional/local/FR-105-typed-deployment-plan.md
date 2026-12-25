---
id: FR-105
title: "Bind a typed local deployment plan"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-092"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-001"
    type: satisfies
---

# Bind a typed local deployment plan

## Description

When IX plans a local deployment, IX shall bind every action to an exact
origin, target and validated input snapshot.

## Behavior

The internal plan carries a verified local cluster instance, releases keyed by
cluster instance, namespace and Helm release name, each action's immutable
artifact or admitted source input, effective values with provenance, dependency
edges, permitted workload bindings and credential references. An umbrella child
is a workload binding on its parent release, with its own typed namespace and
selector. An interactive or machine-readable plan report conveys intent. Apply
is available only from a current in-process plan prepared by the controller.

Consume the [discovery handoff](./FR-092-select-discovered-servers.md) directly
for image inputs. For a marketplace action, keep the exact active contribution,
artifact, install scope and host receipt lease together. When selecting a chart
for an admitted server, require an exact chart definition from its admitted
artifact. Reuse the discovered namespace type for source charts too. An
annotation carrying a source URL is descriptive and grants no source access.
The admitted chart definition names the artifact and contribution that supplied
it and the digest of its chart archive. Refuse a definition that names another
artifact or contribution, and archive bytes that do not match its digest.

Compile a stable action order with every dependency before its dependents and
preserve selection and declaration order for independent ties. Helm package
dependencies remain inside their owning chart. A cross-release prerequisite
must have a declared contract, such as a `valueFrom` reference to a Secret
owned by another planned release. Reject cycles and conflicting inputs for one
release key. Equivalent repeated selections may share one release action.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-105-AC-1 | Source, GHCR and active marketplace fixtures produce typed plans with exact origin, target and provenance. The marketplace handoff retains its exact lease. An offer without an active lease or an admitted chart definition cannot produce an apply action. | Test |
| FR-105-AC-2 | A fixture with two dependent releases, one independent release and an umbrella emits a stable prerequisite-first order, with one Helm action for the umbrella. A dependency cycle or two inequivalent inputs for the same release key fails before deployment credential or mutating calls. | Test |
| FR-105-AC-3 | Same-named releases in distinct namespaces have distinct keys. Replaying a serialized report as an apply input cannot dispatch an action. | Test |

## Dependencies

- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)
- [Qualified discovery and activation handoff](./FR-092-select-discovered-servers.md)
- [Local app developer story](../../usecase/US-001-deploy-app-to-local-cluster.md)

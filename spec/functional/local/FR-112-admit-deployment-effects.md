---
id: FR-112
title: "Admit Helm deployment effects before mutation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-109"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-031"
    type: derives_from
---

# Admit Helm deployment effects before mutation

## Description

When IX evaluates a deployment for apply, IX shall validate the selected chart,
rendered scope and known ownership for the complete plan before effects start.

## Behavior

Perform bounded chart and schema checks and render the exact chart with its
validated values. Resolve each namespaced effect, including rendered resources,
workload observations, hooks and credential destinations. Where a chart's
scope or required inputs cannot be validated, return a typed refusal before
mutations. A cluster-scoped object or an additional namespace requires a
specific admitted local deployment capability. An ordinary local app selection
grants only its validated release and workload scope.

Apply the staged chart with a scoped `helm upgrade --install`. Keep explicit
rollout observation outside Helm. An ordinary install cannot take ownership
of a foreign or unclassified resource. Preserve intended adoption only for
resources with verified migration ownership and an explicit applicable policy
covering those objects. Retry cleanup may delete failed Helm hook Jobs only
with a verified binding to the selected release and a fresh match for the job's
identity and failed state. Lookup and deletion use the same bound target. Peer
releases and running and successful hook Jobs remain intact. Refuse a provider
that cannot enforce the guarded effect boundary.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-112-AC-1 | A chart whose rendered workload targets an unadmitted namespace or requests an unauthorized cluster-scoped object fails the whole apply before any namespace, Secret, build, hook or Helm mutation. A render whose scope cannot be established returns a typed refusal. | Test |
| FR-112-AC-2 | An absent eligible release or compatible upgrade invokes the staged chart with exact context and namespace and external rollout observation. A preexisting foreign object or unverifiable adoption results in no Helm mutation. An explicitly admitted migration case preserves its authorized effects only. | Test |
| FR-112-AC-3 | In a fixture with a failed hook Job for the release, a similarly named foreign Job, a running Job and a successful Job, cleanup affects only the failed owned Job. Replacing that Job after observation causes the conditional deletion to refuse. | Test |

## Dependencies

- [Target guard and re-observation](./FR-109-serialize-deployment-apply.md)
- [Helm umbrella release and external readiness](./FR-031-umbrella-install.md)

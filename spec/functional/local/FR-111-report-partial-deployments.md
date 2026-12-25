---
id: FR-111
title: "Report partial deployment outcomes"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-001"
    type: satisfies
---

# Report partial deployment outcomes

## Description

When a deployment finishes or stops after partial effects, IX shall report
every planned release and relevant workload with its observed outcome.

## Behavior

Report verified changes, already converged releases, failures, blocked or
unstarted dependents, interrupted actions and indeterminate effects. Carry the
exact release key, stage and sanitized diagnostic. For an interrupted source
load, report verified, missing or indeterminate node outcomes separately from
the unstarted Helm action. Count a Helm revision as committed only when
verified. When a dispatch reply is lost or canceled, an absent or failed Helm
revision does not prove that no hook or object write ran. Keep that release
indeterminate with the provider's diagnostic code. Fail-fast stops scheduling new release actions
after a failure. Continue-on-error may schedule independent eligible releases
after a failure. A dependency failure blocks its downstream release. An
umbrella dispatch failure applies to its shared Helm action. A child readiness
failure keeps sibling observations active and leaves the installed umbrella
revision available for recovery. Wait for active observations or record their
cancellation before emitting the terminal report.

Planning refusals stop the entire plan before effects. Apply failures preserve
previously committed resources. Cleanup covers operation-owned staging and
supervised processes. The terminal and structured reports are two renderings of
the same outcome record. A partial outcome provides recovery information and an
unsuccessful command outcome. Helm rollback, uninstall and release-wide
resource cleanup require a separate explicitly authorized operation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-111-AC-1 | A fixture with one committed release, one failing release, one dependent and one remaining independent release reports all four. Fail-fast leaves the independent release unstarted. Continue-on-error attempts it and leaves the dependent blocked. Neither mode rolls back the committed release. | Test |
| FR-111-AC-2 | An umbrella child readiness failure reports the failed child and the healthy sibling under one committed release. A failed umbrella Helm call reports its shared failure and starts no readiness watchers. | Test |
| FR-111-AC-3 | Cancellation after a write whose result cannot be observed reports its stage as indeterminate and preserves verified earlier results, with no automatic rollback or uninstall. The terminal report and structured output agree on every release outcome. | Test |
| FR-111-AC-4 | An interrupted source load with one verified node and one unreadable runtime reports each node's outcome, marks Helm unstarted, and retains an earlier release's verified result. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)
- [Per-service deployment status](../../usecase/US-001-deploy-app-to-local-cluster.md)

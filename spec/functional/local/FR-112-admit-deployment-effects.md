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
mutations. Render an install and an upgrade in their own Helm release context.
Classify every hook phase and deletion policy, exclude hooks that the selected
operation does not run, and refuse an unknown phase or policy. A cluster-scoped object or an additional namespace requires a
specific admitted local deployment capability. An ordinary local app selection
grants only its validated release and workload scope. The only such capabilities are
the scoped operator profile of [FR-215](./FR-215-admit-scoped-operator-chart-objects.md)
and the shared objects of the default charts of
[FR-217](./FR-217-admit-shared-objects-of-default-charts.md).

Enumerate the full write set before starting effects. Include namespace and
release storage writes, rendered resource creates and updates, hook resources
and deletion policies, chart CRDs, removal of previous-revision objects, and
any cleanup or adoption implied by the selected provider mode. Derive prune
targets by comparing the observed deployed revision and proposed revision.
Ordinary install excludes automatic CRD installation. A chart that needs a new
CRD, including a templated CRD, requires an admitted cluster capability. An
ordinary install cannot adopt a foreign or unclassified resource. Admit an
ownership transfer only for verified migration objects under an applicable
policy. Refuse the complete plan before its first write when any effect lacks
admission or the provider cannot enforce its admission at dispatch.

Apply the staged chart through one guarded Helm upgrade or install. Each live
write must match its admitted operation, target, content constraints and
preconditions, including writes issued implicitly by Helm. Create only an
absent name. Update and delete only with server-enforced preconditions for
the observed identity and revision. A changed target, unlisted endpoint,
unadmitted payload or unsupported precondition stops the affected operation.
Guard release storage and implicit prune requests the same way. Characterize
hook execution and any delegated effects as part of the chart capability.
Keep rollout observation outside Helm.

Admit deletion of a preexisting hook Job only for verified release ownership,
failed state and its observed identity and revision. This rule also covers
Helm's implicit `before-hook-creation` behavior. Refuse a conflicting hook
name when an admitted deletion cannot clear it. If a name was absent, a
later replacement must survive all cleanup, and a competing create must
conflict. A hook policy may clean up the exact Job it created during this
invocation when the policy and observed terminal state authorize that effect.

Read-only render and preflight cannot authorize a later unguarded write. A
change that arrives after earlier admitted effects produces the corresponding
partial outcome. A failure does not escalate authority to force replacement,
automatic rollback or broader cleanup.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-112-AC-1 | A chart whose rendered workload targets an unadmitted namespace or requests an unauthorized cluster-scoped object fails the whole apply before any namespace, Secret, build, hook or Helm mutation. A render whose scope cannot be established returns a typed refusal. | Test |
| FR-112-AC-2 | An absent eligible release or compatible upgrade invokes the staged chart with exact context and namespace and external rollout observation. A preexisting foreign object or unverifiable adoption results in no Helm mutation. An explicitly admitted migration case preserves its authorized effects only. | Test |
| FR-112-AC-3 | Run the whole Helm path for hooks with the default deletion policy. A same-name foreign, running or successful preexisting Job survives and its conflict prevents all plan writes. A confirmed failed owned Job may be deleted. Replacing it after observation causes the guarded delete to fail while the replacement survives. | Test |
| FR-112-AC-4 | A chart requesting an unadmitted CRD or an upgrade pruning an unadmitted prior object refuses before any plan write, including storage writes. An admitted prune of an unchanged owned object succeeds. Replacing that object after observation rejects Helm's delete without removing the replacement. | Test |
| FR-112-AC-5 | An otherwise valid plan with a provider that can only issue unguarded writes makes zero plan writes. A guarded Helm execution fixture that attempts a write outside the admitted verbs, targets or payload constraints records a refusal and zero writes to that object. | Test |

## Dependencies

- [Target guard and re-observation](./FR-109-serialize-deployment-apply.md)
- [Helm umbrella release and external readiness](./FR-031-umbrella-install.md)

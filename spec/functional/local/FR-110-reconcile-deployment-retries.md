---
id: FR-110
title: "Reconcile deployment retries from observed state"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-109"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
---

# Reconcile deployment retries from observed state

## Description

When IX retries a local deployment, IX shall skip effects already verified for
the selected desired state and resume the remaining authorized work.

## Behavior

Resolve the current chart or source input, effective values, target and
dependent resources before comparing releases. Classify an absent eligible
release as an install, an eligible release with changed desired inputs as an
upgrade, and a matching deployed release as verified or observation-only
depending on the required post-install effects. A failed eligible release may
be retried when ownership and safe upgrade preconditions are verified. A
pending release or an outcome of unknown provenance requires fresh evidence.
When observation cannot resolve it, report an indeterminate result and stop
effects for that release. Helm revision, deployed status and matching observed
intent are all needed to treat an interrupted Helm write as complete.

Use workload observations to distinguish a healthy release, a pending rollout
and restart work that remains after a confirmed source upgrade. Match the
observed applied revision and the exact supported workload before skipping its
restart. Reobserve namespace, managed Secret and hook state before replaying
their effects. Retain previously generated Kubernetes Secret values where their
keys already exist and preserve effects confirmed for successful siblings. A
newly selected artifact or changed values require a new comparison. A chart
diff compares selected intent and live release state. A chart version string,
healthy old pods or a prior progress report alone is insufficient evidence.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-110-AC-1 | Repeating a verified matching deployment adds zero Helm revisions and zero workload restarts. An interrupted rollout on a matching deployed revision resumes observation with zero Helm invocations that mutate the release. | Test |
| FR-110-AC-2 | When a lost Helm reply follows a committed matching revision, retry observes it and continues without a second upgrade. A foreign or still-pending release produces a typed refusal. A matching-version chart with changed pinned bytes or changed effective values is not misclassified as equal. | Test |
| FR-110-AC-3 | After a source upgrade and a partial restart, retry keeps completed restarts and applies only independently verified missing restarts. A preexisting generated Secret key keeps its original value. Ambiguous restart evidence produces an indeterminate outcome rather than a duplicate restart. | Test |

## Dependencies

- [Target guard and re-observation](./FR-109-serialize-deployment-apply.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)

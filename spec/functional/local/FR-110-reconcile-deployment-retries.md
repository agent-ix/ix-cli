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

IX records the intent as an opaque label on the revision Secret that Helm writes.
The label holds a digest and no input value. A deployed revision without this
label is eligible for an upgrade when its recorded chart has the name of the
selected chart. Its recorded intent never equals a selected intent. Another
chart name is a foreign release and is refused.

Use workload observations to distinguish a healthy release, a pending rollout
and restart work that remains after a confirmed source upgrade. Match the
observed applied revision, exact supported workload and intended local image
identity, where applicable, before skipping its restart. A changed local image
requires appropriate rollout effects even when the chart, tag and Helm values
match. An unchanged Helm intent does not require another Helm revision for a
verified image-only change. Reobserve namespace, managed Secret and hook state
before replaying their effects. Retain previously generated Kubernetes Secret
values for existing keys and preserve effects confirmed for successful siblings. A
newly selected artifact or changed values require a new comparison. A chart
diff compares selected intent and live release state. A chart version string,
healthy old pods or a prior progress report alone is insufficient evidence.

IX records a restart as an annotation on the pod template. It names the Helm
revision and the loaded image identity that required the restart. The exact value
is evidence of a completed restart. No annotation, or one that names an earlier
revision or another image, is evidence of a missing restart. A later revision or
an unreadable value is ambiguous. Restart with the observed UID and resource
version. A first install needs no restart, because its pods start with the loaded
image. IX records the image identity of an apply as a second opaque label on the
revision Secret. A first revision with the present identity and no annotation is
evidence of a completed restart.

For a source build, associate the exact verified output image identities with
the captured build inputs and invocation. Reuse the associated artifact only
while its exact bytes remain verifiable. A local tag or a successful make
status alone does not establish which bytes the build produced. For each
relevant image, observe the exact identity reachable by the effective workload
reference on every bound kind node that can run the workload. Include every
bound node if the placement cannot be narrowed safely. Bind observations to
immutable node membership and record present, absent, different or unknown.

When a load is interrupted, observe each required node again. Verify the
bound membership and classify each node before reloading any node. Reuse a
verified build and import its exact bytes only on nodes where the image is
missing or different. Verify the full required node set again before Helm
apply or a source restart. Refuse further effects for the release if the build
output, node identity, effective image selection or post-load state cannot
be verified.
A provider must be able to target one bound node without altering the others.
Readiness for a local image checks the effective image of the resulting
workload as well as normal rollout state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-110-AC-1 | Repeating a verified matching deployment adds zero Helm revisions and zero workload restarts. An interrupted rollout on a matching deployed revision resumes observation with zero Helm invocations that mutate the release. | Test |
| FR-110-AC-2 | When a lost Helm reply follows a committed matching revision, retry observes it and continues without a second upgrade. A foreign or still-pending release produces a typed refusal. A matching-version chart with changed pinned bytes or changed effective values is not misclassified as equal. | Test |
| FR-110-AC-3 | After a source upgrade and a partial restart, retry keeps completed restarts and applies only independently verified missing restarts. A preexisting generated Secret key keeps its original value. Ambiguous restart evidence produces an indeterminate outcome rather than a duplicate restart. | Test |
| FR-110-AC-4 | A load imports the exact output to only one of two bound nodes before its response is lost. Retry verifies and reuses the build, loads only the second node, and starts Helm only after both nodes verify. An unreadable runtime, replaced node or ambiguous output yields an indeterminate result and no Helm or restart call. | Test |
| FR-110-AC-5 | Two builds produce different exact image identities for the same tag while the chart and Helm values stay equal. After per-node verification the second image triggers the required exact workload restart without a new Helm revision. Retry of that verified image and rollout adds no restart. A same-name replacement after the workload is observed as needing a restart receives no restart patch, even if it carries copied release labels. A same-UID, same-owner workload whose init or regular container image references differ from the selected admitted render is refused without a restart marker. | Test |
| FR-110-AC-6 | A deployed release without a recorded intent and with the selected chart name is upgraded once and then matches. The same release with another chart name is refused without a write. The recorded label contains no input value. | Test |

## Dependencies

- [Target guard and re-observation](./FR-109-serialize-deployment-apply.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)

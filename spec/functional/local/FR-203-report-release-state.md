---
id: FR-203
title: "Report the state of each local release"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-110"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-111"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Report the state of each local release

## Description

When a deployment operation observes a release, the deployment owner shall classify it as one release state from AD-004 with a closed reason.

## Behavior

The owner shall derive the state from revision records, owned objects, credentials and workload status. It shall not derive a state from the exit of Helm alone.

If a revision is pending, then the state shall be `unknown` with the reason `operation_pending`. The report shall name the halt command for this release. If a revision belongs to another chart, then the reason shall be `foreign_owner`. If a revision list cannot be read completely, then the reason shall be `unreadable`.

While the state is `unknown`, the owner shall refuse to apply the release. The operator can halt a release whose reason is `operation_pending`.

Apply, halt and progress shall use the same state type. The presentation shall not calculate a release state from workload rows.

The outcome of an attempt shall stay a separate value. A blocked or unstarted release shall keep its observed state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-203-AC-1 | Fixtures for no revision, a matching ready revision, a failed revision, a failed workload, a pending workload and another intent report the exact state and reason of AD-004. | Test |
| FR-203-AC-2 | Fixtures for a pending revision, another chart, an unreadable list and an unrecorded intent report `unknown` with four distinct reasons and dispatch no Helm command. | Test |
| FR-203-AC-3 | The report for a pending revision names the exact halt command. That halt removes the release, and a later read reports `absent`. | Test |
| FR-203-AC-4 | Interrupt Helm after dispatch. The final state comes from the next observation. If that observation fails, the state is `unknown`. | Test |

## Dependencies

- [FR-161](./FR-161-halt-local-releases.md) owns the halt.

---
id: FR-210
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

The first condition that holds decides the state of a release with a revision:

1. The state is not known, with one of the reasons above.
2. The last revision failed: `helm_failed`.
3. An operation selected an intent, and the revision records another one or none: `intent_differs`.
4. The worst workload of the release: `workload_failed`, then an unreadable workload as `unreadable`, then `workload_pending`, then `ready`. `scaled_to_zero` applies only when no workload wants a replica. A missing workload is failed. A workload that still needs its restart is pending. A release without workloads is `ready`.
5. The managed credentials differ from their sources: `intent_differs`. The next apply writes them without a Helm upgrade.

If a deployed revision of the selected chart has no recorded intent, then the state shall be `degraded` with the reason `intent_differs`. The release stays eligible for the one upgrade that [FR-110](./FR-110-reconcile-deployment-retries.md) requires.

A status read selects no intent and reads no Secret. For each app it shall report `ready`, `degraded` with `workload_failed`, `workload_pending` or `scaled_to_zero`, or `unknown` with `unreadable`. `LocalReport` shall use this type for the state of an app and define no other health value.

When apply starts, the owner shall observe every planned release and look up no credential yet. This first observation compares no credential. If a state is `unknown`, then the owner shall change nothing and report one row for each planned release: the unknown release with its reason and an explanation, and the others as unstarted. The operator can halt a release whose reason is `operation_pending`.

Apply, halt and progress shall use the same state type. Each apply and halt row carries the state that was observed last, and the printed row shows it beside the outcome. A halt that removed the release reports `halted`, and a halt that found none reports `absent`. When a halt fails, the owner shall observe the release again. The presentation shall not calculate a release state from workload rows.

The outcome of an attempt shall stay a separate value. A blocked or unstarted release shall keep its observed state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-210-AC-1 | Fixtures for no revision, a matching ready revision, a failed revision, a failed workload, a pending workload and another intent report the exact state and reason of AD-004. | Test |
| FR-210-AC-2 | Fixtures for a pending revision, another chart and an unreadable list report `unknown` with three distinct reasons, look up no credential and dispatch no Helm command. Another planned release is reported as unstarted with its own state. | Test |
| FR-210-AC-3 | The report for a pending revision names the exact halt command. That halt removes the release, and a later read reports `absent`. A halt that fails after its uninstall started prints `unknown (operation_pending)` in its row, and the next halt prints `halted`. | Test |
| FR-210-AC-4 | Interrupt Helm after dispatch. The final state comes from the next observation. If that observation fails, the state is `unknown`. | Test |
| FR-210-AC-5 | A deployed release of the selected chart without a recorded intent reports `degraded` with `intent_differs`. One apply upgrades it, and the next apply changes nothing. | Test |
| FR-210-AC-6 | Status fixtures with ready, failed, pending and zero wanted replicas and an unreadable workload report the exact state and reason in `LocalReport` and request no Secret. | Test |

## Dependencies

- [FR-161](./FR-161-halt-local-releases.md) owns the halt.

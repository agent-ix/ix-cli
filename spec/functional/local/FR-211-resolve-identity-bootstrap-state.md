---
id: FR-211
title: "Resolve the identity bootstrap state before a write"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-096"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-097"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Resolve the identity bootstrap state before a write

## Description

When the operator requests identity bootstrap or recovery, the identity owner shall resolve the bootstrap state of AD-004. It permits only the transitions of that lifecycle.

## Behavior

The owner shall check every right that the command and the publication need before it sends a seed or recovery command.

The seed command creates an administrator only when none exists. Its reply is the evidence for `unproven`, so the owner needs no separate query. One invocation shall send the seed command at most once.

When the seed command returns a credential, the owner shall report `published` only after the credential Secret was confirmed for the same generation. If the publication is not confirmed or the reply is lost, then the state shall be `unresolved`.

When the seed command answers that an administrator exists, the owner shall ask the provider for the credential generation and compare it with the Secret. For a match, the state is `published` or `operational`, and bootstrap succeeds without a write. If the provider cannot report a generation, then the state shall be `unresolved` with the reason `generation_unreported`.

From `unresolved` only an explicit recovery changes the state. When a recovery without a named user receives the definitive answer that no administrator exists, the owner shall send the seed command once, as [FR-097](./FR-097-recover-the-local-administrator.md) requires. If that command answers that an administrator exists, then the state shall be `unresolved` with a conflict.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-211-AC-1 | Lose the reply of the seed command and, separately, of the Secret write. Both report `unresolved` and name recovery, and the invocation sends no second command. A new bootstrap receives `admin_exists`, writes nothing and stays `unresolved`. | Test |
| FR-211-AC-2 | A provider that reports the published generation and one that reports the consumed generation let a repeated bootstrap succeed with no write. | Test |
| FR-211-AC-3 | A provider without generation evidence gives `unresolved` with `generation_unreported`. | Test |
| FR-211-AC-4 | Deny each needed right in turn. No seed or recovery command starts and the former state is kept. | Test |
| FR-211-AC-5 | An unnamed recovery that finds no administrator sends one seed command and reports `published`. If an administrator appears in between, the result is `unresolved` and no Secret is written. A named recovery sends no seed command. | Test |

## Dependencies

- The provider half needs a credential generation in the `ix-operator/1` contract of [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md).

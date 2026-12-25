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

The owner shall run the seed command only from `unseeded`. It shall check every right that the seed and the publication need before that command.

When the seed is confirmed, the owner shall report `published` only when the credential Secret was confirmed for the same generation. If the publication is not confirmed, then the state shall be `unresolved`. The owner shall not repeat the seed.

When an administrator exists, the owner shall ask the provider for the credential generation and compare it with the Secret. For a match, the state is `published` or `operational`, and bootstrap succeeds without a write. If the provider cannot report a generation, then the state shall be `unresolved` with the reason `generation_unreported`.

From `unresolved` only an explicit recovery shall change the state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-211-AC-1 | Lose the reply of the seed command and, separately, of the Secret write. Both report `unresolved`. A repeated bootstrap sends no seed command that can create a second administrator and names recovery. | Test |
| FR-211-AC-2 | A provider that reports the published generation and one that reports the consumed generation let a repeated bootstrap succeed with no write. | Test |
| FR-211-AC-3 | A provider without generation evidence gives `unresolved` with `generation_unreported`. | Test |
| FR-211-AC-4 | Deny each needed right in turn. No seed or recovery command starts and the former state is kept. | Test |

## Dependencies

- The provider half needs a credential generation in the `ix-operator/1` contract of [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md).

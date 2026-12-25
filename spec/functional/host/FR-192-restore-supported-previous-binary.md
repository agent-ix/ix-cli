---
id: FR-192
title: "Restore the supported previous binary over a candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Restore the supported previous binary over a candidate

## Description

When the operator rolls back an installed candidate, the candidate tool shall replace it with the supported previous binary only after that binary has read the operator's current state.

## Behavior

- The tool shall refuse an installed file whose digest is not the candidate record's binary digest. A legacy or unrelated executable is therefore never replaced.
- The tool shall refuse a previous binary whose digest is not the recorded previous digest, before it runs that binary.
- The tool shall refuse a configuration root that is not an existing directory.
- The tool shall run the previous binary's read-only commands against the configuration root: the configuration check, the module, authority, marketplace source and element tap listings and, when tunnel records exist, the tunnel status. It shall pass the operator's environment. The candidate record shall name the formats that these commands read.
- The tunnel status also observes the cluster. With tunnel records and no reachable cluster the rollback is therefore refused.
- The secret store has no IX record version and checking it would open the operator's credential store, so it is not read. Caches and the write-only telemetry record are not state that the previous binary depends on.
- If any of those commands fails, then the tool shall report the failing command and leave the installed candidate and the state unchanged.
- Otherwise it shall replace the installed binary atomically, resolving a link to the file it names.
- The check covers user scope. Project-scope state is read by the previous binary only when the operator runs the rollback in that project.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-192-AC-1 | A supported previous binary that reads the state replaces the candidate, and the installed bytes are the previous binary's. | Test |
| FR-192-AC-2 | An unreadable configuration, module state, marketplace source registry, tap list or tunnel record each refuses the rollback with the failing command, and the candidate and state are byte-for-byte unchanged. | Test |
| FR-192-AC-3 | An installed file that is not the candidate, any other previous binary and an absent configuration root are each refused without a write. | Test |

## Dependencies

- [Native candidates, update ownership and parity evidence](./FR-057-distribution-update-and-parity.md)
- [Persisted module state](../modules/FR-060-scoped-module-receipts.md)

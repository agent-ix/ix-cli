---
type: index
title: "Module lifecycle"
description: "Requirements and verification scope for module installation, activation and recovery."
---

# Module lifecycle

[AGE-2363](https://linear.app/agent-ix/issue/AGE-2363) refines the
[host contract](../host/FR-047-rust-host-contract.md) and
[ADR-001](../../architecture/ADR-001-rust-ix-host.md). The scope runs
from static discovery to receipt verification, activation, recovery and use.

## Contents

- [FR-060 Scoped module receipts](./FR-060-scoped-module-receipts.md)
- [FR-061 Verify and admit module candidates](./FR-061-verify-and-admit-module-candidates.md)
- [FR-062 Publish module activations](./FR-062-publish-module-activations.md)
- [FR-063 Recover module publication](./FR-063-recover-module-publication.md)
- [FR-064 Authorize module use](./FR-064-authorize-module-use.md)

## Verification

| Owner | Evidence |
|---|---|
| [AGE-2346 Installer and rollback](https://linear.app/agent-ix/issue/AGE-2346) | Use local catalog and archive fixtures, real temporary scope roots and recording process, credential and contribution adapters. Trace install, link, uninstall, rollback and rejection tests to the asserted criteria in FR-061 through FR-064. Include a child fixture through the production host boundary for lease checks. |
| [AGE-2359 Module conformance](https://linear.app/agent-ix/issue/AGE-2359) | Use fixed fixture sets and generated permutations for FR-061-AC-1. Use synchronization barriers for FR-062-AC-3 and FR-064-AC-2 through FR-064-AC-4. For FR-063-AC-1 through FR-063-AC-4, inject faults or interruption at the stated boundaries and reopen from persisted state. Model bounded interleavings of two writers, one reader and a revocation. Assert that every active binding references a complete compatible receipt and closure, that pre-commit interruption preserves the previous activation, and that no stale or revoked binding starts new work. Record model bounds, durability assumptions and uncovered cases. |

Use trace tags with criterion IDs and deterministic hooks at the transition
under test. Assert the typed result, committed snapshot and relevant
call logs. Use isolated roots and positive synchronization events instead
of ambient installations or timing-based race assertions.

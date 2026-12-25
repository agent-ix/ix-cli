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
- [FR-115 Request module lifecycle changes](./FR-115-module-lifecycle-commands.md)
- [FR-117 Bind admitted contributions to the exact lock](./FR-117-admit-locked-contributions.md)
- [FR-118 Freeze local module links before approval](./FR-118-freeze-linked-artifacts.md)
- [FR-119 List scoped module receipts](./FR-119-list-scoped-module-receipts.md)
- [FR-130 Persist operator trust and operation grants](./FR-130-persist-operator-authority.md)
- [FR-131 Dispatch commands from installed receipts](./FR-131-dispatch-installed-modules.md)
- [FR-132 Require declared module configuration and secrets](./FR-132-require-declared-module-inputs.md)
- [FR-133 Manage module trust and operation grants](./FR-133-manage-operator-authority.md)
- [FR-180 Admit a module's deployment definition](./FR-180-module-deployment-definitions.md)
- [FR-208 Report the lifecycle state of each module receipt](./FR-208-report-module-state.md)
- [FR-184 Update installed modules](./FR-184-update-installed-modules.md)

## Verification

| Owner | Evidence |
|---|---|
| [AGE-2346 Installer and rollback](https://linear.app/agent-ix/issue/AGE-2346) | Use local catalog and archive fixtures, real temporary scope roots and recording process, credential and contribution adapters. Trace install, link, uninstall, rollback and rejection tests to the asserted criteria in FR-061 through FR-064. Include a child fixture through the production host boundary for lease checks. |
| [AGE-2359 Module conformance](https://linear.app/agent-ix/issue/AGE-2359) | Use fixed fixture sets and generated permutations for FR-061-AC-1. Use synchronization barriers for FR-062-AC-3 and FR-062-AC-8 and for FR-064-AC-2, FR-064-AC-3 and FR-064-AC-6. For FR-063-AC-1 through FR-063-AC-5 and FR-064-AC-4, reopen persisted state in a new process after the specified boundary. Model bounded interleavings of two writers, one reader and a revocation. Assert that every eligible activation references the complete exact receipt closure, that pending publication prevents use, and that no stale or revoked binding starts work. [IT-006](../../integration/IT-006-module-invariants-and-failure-recovery.md) records the model bounds, durability assumptions, counterexamples and uncovered cases. |

Use trace tags with criterion IDs and deterministic hooks at the transition
under test. Assert the typed result, committed snapshot and relevant
call logs. Use isolated roots and positive synchronization events instead
of ambient installations or timing-based race assertions.

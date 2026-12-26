---
id: FR-057
title: "Native candidates, update ownership and parity evidence"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-050"
    type: requires
---

## Description

IX shall produce verifiable native preview candidates and update only through the running binary's supported, proven installation owner.

## Behavior

Classify install ownership using the canonical executable, package evidence and the root where its manager will install the update. `update --check` is nonmutating. A supported Cargo path delegates to kit self-update for the same owner. For an unsupported or unowned installation return manual instructions. For the first Rust distribution reject a supplied npm registry flag before I/O. An explicit update may install only through its owner. Enabled automatic checks honor the configured cache interval and do not run on help, version, completion, offline or CI invocations. Automatic installation requires a separate operator opt-in, a supported install owner and a candidate permitted by pins. It is inactive offline and in CI. The update check cache is advisory and cannot authorize a package transition. Doctor reports actionable dependency and compatibility details for the selected command surface without installing or deploying.

The release candidate records source revision, Cargo lock and platform artifact digest. The native archive and npm candidate package the same binary per target. Stage on separate install paths, verify provenance and rollback, and record the base and activated optional command inventories. The release owner records the source-availability and license decision before public publication. Public channels, the default TypeScript entrypoint and downstream installs change only under separate authorization.

The candidate records a supported previous Rust version and persistence formats. Within that rollback window, the candidate writes config, module receipts, active generations and trust state in forms the supported reader can reopen safely, including states committed after the upgrade. The restored tool honors current approvals, activation and revocation. Candidate-only features that require an unreadable format must refuse their writes while rollback is supported, or wait for a separately approved migration with an explicit, validated recovery path. If the persisted format and selected rollback binary are incompatible, report that before replacing the binary and preserve both state and the installed candidate. The legacy npm reference continues to read its existing shared files. It has no requirement to read Rust marketplace state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-057-AC-1 | Cargo, standalone, offline and legacy sibling fixtures show the correct update or manual action. `--check`, unsupported registry override and environment doctor perform zero installs or deployments. | bdd-spec-by-example |
| FR-057-AC-2 | For each candidate target, installed binaries extracted from the native archive and npm candidate have the recorded digest and agree on version and provenance. After the candidate commits a config edit and an allowed receipt or trust change, the supported previous Rust binary restores and reads the new values and current activation and trust state. An incompatible rollback target is refused before replacing the candidate. | bdd-spec-by-example |
| FR-057-AC-3 | The parity report identifies every baseline mismatch by route and criterion, records startup measurements and includes isolated cluster, PTY, migration, offline and synthetic executable results. | inspection |
| FR-057-AC-4 | Candidate metadata shows AGPL-3.0-or-later, the exact input revisions, the separate staging location and the approved source-availability decision before any public artifact is released. | inspection |

## Dependencies

- [Candidate staging](./FR-214-stage-native-candidate.md)
- [Update owner](./FR-139-prove-update-owner.md), [explicit update](./FR-140-update-through-owner.md), [restore](./FR-141-restore-previous-binary.md), [automatic policy](./FR-142-cached-update-notices.md) and [environment doctor](./FR-143-environment-doctor.md)
- [Release governance and ownership](../../assurance/AD-001-ix-application.md)
- [Compatibility baseline](../../../docs/compatibility.md)

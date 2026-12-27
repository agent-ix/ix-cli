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

The [parity report](../../../docs/parity-report.md) is committed with the source.
It names the Rust revision and the pinned npm revision that were compared and
has one row for each route of the
[argv fixture](../../../tests/compatibility/argv.tsv). A row states whether the
route matches, differs or is unavailable, and each difference names the criterion
that decides it. A result that was not obtained is reported as open.

### Reader and writer boundary

The release owner shall pin the rollback reader by version **and revision**.
[Lifecycle records](../modules/FR-060-scoped-module-receipts.md) define the
receipt shapes, the decisions they carry and the write limit for that reader.
The window covers the entire period the candidate can publish state. Going
offline, switching project, restarting or losing a candidate record cannot
remove that limit. If the host cannot establish the applicable write boundary,
it shall refuse the affected change with `rollback_incompatible`.

In this window the candidate shall report its committed write formats in
`version --json` under `state_formats`. The archive record and manifest shall
agree. With the original reader pinned, `module-generations` and
`module-authority` each report 1 and new records use the original version 1
schemas. `catalog-sources` covers the registration registry only. A binary that
predates the map supplies no version evidence. The candidate's ability to
inspect historical extensions confers no permission to write them. Any change
to the authority a writer needs to express requires a separately versioned
format before that writer can use it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-057-AC-1 | Cargo, standalone, offline and legacy sibling fixtures show the correct update or manual action. `--check`, unsupported registry override and environment doctor perform zero installs or deployments. | bdd-spec-by-example |
| FR-057-AC-2 | For each candidate target, installed binaries extracted from the native archive and npm candidate have the recorded digest and agree on version and provenance. After the candidate commits a config edit and an allowed receipt or trust change, the supported previous Rust binary restores and reads the new values and current activation and trust state. The restored binary applies revocations to the exact activation and its dependencies. [The native switch cases](./FR-214-stage-native-candidate.md) exercise both directions with the pinned executables and require refusal before replacement for incompatible state. | bdd-spec-by-example |
| FR-057-AC-3 | The parity report identifies every baseline mismatch by route and criterion, records startup measurements and includes isolated cluster, PTY, migration, offline and synthetic executable results. A test fails if a baseline route has no row or two rows, if a row differs from what the built host offers, or if a cited criterion does not exist. A replayed record has the exit status and output streams of both hosts for each baseline route and names the criterion that decides each difference. | Test, inspection |
| FR-057-AC-4 | Candidate metadata shows AGPL-3.0-or-later, the exact input revisions, the separate staging location and the approved source-availability decision before any public artifact is released. | inspection |

## Dependencies

- [Candidate staging](./FR-214-stage-native-candidate.md)
- [Update owner](./FR-139-prove-update-owner.md), [explicit update](./FR-140-update-through-owner.md), [restore](./FR-141-restore-previous-binary.md), [automatic policy](./FR-142-cached-update-notices.md) and [environment doctor](./FR-143-environment-doctor.md)
- [Release governance and ownership](../../assurance/AD-001-ix-application.md)
- [Compatibility baseline](../../../docs/compatibility.md)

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

The release candidate records source revision, Cargo lock and platform artifact digest. The native archive and npm candidate package the same binary per target. Stage on separate install paths, verify provenance and the switch, and record the base and activated optional command inventories. The release owner records the source-availability and license decision before public publication. Public channels, the default TypeScript entrypoint and downstream installs change only under separate authorization.

The candidate records the release before it and its own persistence formats. State formats move forward only: a candidate reads the config, module receipts, active generations and trust state of every earlier Rust release, and need not keep them readable for one. A defect in a release is corrected by a later release. If the binary selected for a switch does not read the formats of the active one, report that before replacing the binary and preserve both state and the active binary. The legacy npm reference continues to read its existing shared files. It has no requirement to read Rust marketplace state.

The [parity report](../../../docs/parity-report.md) is committed with the source.
It names the Rust revision and the pinned npm revision that were compared and
has one row for each route of the
[argv fixture](../../../tests/compatibility/argv.tsv). A row states whether the
route matches, differs or is unavailable, and each difference names the criterion
that decides it. A result that was not obtained is reported as open.

### Declared state formats

The candidate shall report the newest state format that it writes in
`version --json` under `state_formats`. It reads that format and every earlier
one. The archive record and manifest shall agree. `module-generations` and
`module-authority` report the formats of the
[lifecycle records](../modules/FR-060-scoped-module-receipts.md).
`catalog-sources` covers the registration registry only. A binary that predates
the map supplies no evidence of the formats that it reads. Any change to the
authority that a writer needs to express requires a new format before that writer
can use it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-057-AC-1 | Cargo, standalone, offline and legacy sibling fixtures show the correct update or manual action. `--check`, unsupported registry override and environment doctor perform zero installs or deployments. | bdd-spec-by-example |
| FR-057-AC-2 | For each candidate target, installed binaries extracted from the native archive and npm candidate have the recorded digest and agree on version and provenance. The candidate reads the config, receipts, activations and trust that an earlier release wrote and applies its revocations. [The native switch cases](./FR-214-stage-native-candidate.md) require refusal before replacement for a target that does not read the formats of the active binary. | bdd-spec-by-example |
| FR-057-AC-3 | The parity report identifies every baseline mismatch by route and criterion, records startup measurements and includes isolated cluster, PTY, migration, offline and synthetic executable results. A test fails if a baseline route has no row or two rows, if a row differs from what the built host offers, or if a cited criterion does not exist. A replayed record has the exit status and output streams of both hosts for each baseline route and names the criterion that decides each difference. | Test, inspection |
| FR-057-AC-4 | Candidate metadata shows AGPL-3.0-or-later, the exact input revisions, the separate staging location and the approved source-availability decision before any public artifact is released. | inspection |

## Dependencies

- [Candidate staging](./FR-214-stage-native-candidate.md)
- [Update owner](./FR-139-prove-update-owner.md), [explicit update](./FR-140-update-through-owner.md), [restore](./FR-141-restore-previous-binary.md), [automatic policy](./FR-142-cached-update-notices.md) and [environment doctor](./FR-143-environment-doctor.md)
- [Release governance and ownership](../../assurance/AD-001-ix-application.md)
- [Compatibility baseline](../../../docs/compatibility.md)

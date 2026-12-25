---
id: IT-004
title: "Native candidate integrity and update ownership"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-050"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: verifies
---

# Native candidate integrity and update ownership

## Objective

Verify that native distribution shapes install the same locked artifact, with safe update and rollback beside the npm reference.

## Target Integration

Public build and conformance targets using the locked `ix-module` contract, candidate manifest, native archive, npm pack output, fake manager binaries and dedicated test install prefixes.

## Preconditions

Use a clean public checkout without private credentials or SDK-only packages. Use the approved public `ix-module` revision recorded in the lockfile. Stage all candidates privately until source availability and release approval are recorded. Prepare a supported previous Rust candidate, a deliberately incompatible rollback target and a pinned legacy npm install.

## Inputs

Candidate package manifests, expected artifact digests, update ownership fixtures, operator state snapshot, standard/optional route inventories and public manifest and wire fixtures from the locked provider revision.

## Test Procedure

1. Build the standard binary and conformance target with Cargo's `--locked` option in the same clean checkout. Compare `Cargo.lock` with its committed contents after each build. Inspect the contract source, dependency declarations, resolved graph and lockfile.
   - IT-004-SC-01: Both locked builds succeed without private credentials and use the same `ix-module` revision from the committed `Cargo.lock`. The lockfile is byte-for-byte identical to the committed file after each build. The declarations, graph and lockfile contain zero private sources. The locked revision owns the v1 types, schema and canonical fixtures. The host imports those types and the contract has no host or SDK-only dependencies.
2. Extract the binary from each candidate package for the same platform. Install it beside the npm reference.
   - IT-004-SC-02: Binary digest, version and provenance agree. The legacy executable and global package state remain unchanged.
3. Exercise manual, Cargo-owned, checks-only and npm-registry override paths.
   - IT-004-SC-03: Manager calls occur only for a verified supported owner and either an explicit mutation request or the operator's [installation opt-in](../functional/host/FR-142-cached-update-notices.md). The sibling npm prefix and files are unchanged.
4. With the new candidate, perform an ordinary config edit and an approved module activation or trust change in the test scope. Attempt an incompatible rollback, then restore the supported previous Rust binary and read the resulting state. Inspect release metadata.
   - IT-004-SC-04: The incompatible target is rejected before binary replacement. The supported previous binary reads the committed setting and the current receipt, activation and trust state, including the effect of any revocation. The candidate records source availability and exact inputs before any publication.
5. Exercise manifest admission and structured executable dispatch through the standard host entrypoint with the public conformance fixtures.
   - IT-004-SC-05: A valid manifest and executable complete a structured command. An invalid manifest starts no executable. An invalid protocol frame produces a protocol error with no final payload.

## Expected Results

A single candidate artifact per platform underlies both packaging formats. Update uses its proven owner. Supported rollback leaves state written by the candidate usable. Default and downstream installs are outside candidate staging.

## Candidate Tool

[Candidate packaging](../functional/host/FR-190-package-native-candidate.md), [verification](../functional/host/FR-191-verify-staged-candidate.md) and [rollback](../functional/host/FR-192-restore-supported-previous-binary.md) cover steps 2 and 4 for one target per run. The [release candidate procedure](../../docs/release-candidate.md) runs them.

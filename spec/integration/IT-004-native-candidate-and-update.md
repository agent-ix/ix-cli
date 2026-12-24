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

Public build job, authenticated conformance job during the ownership transition, candidate manifest, native archive, npm pack output, fake manager binaries and dedicated test install prefixes.

## Preconditions

Use a clean build environment without private credentials for the public target. Stage all candidates privately until source availability and release approval are recorded. Prepare an old candidate and a pinned legacy npm install.

## Inputs

Candidate package manifests, expected artifact digests, update ownership fixtures, operator state snapshot and standard/optional route inventories.

## Test Procedure

1. Resolve the public lockfile and build the standard binary in the clean environment. Exercise the same host composition in the authenticated fixture job if the private contract still owns v1.
   - IT-004-SC-01: The public dependency graph has no private source. The fixture job records the tested private revision without exporting it to the public build.
2. Extract the binary from each candidate package for the same platform. Install it beside the npm reference.
   - IT-004-SC-02: Binary digest, version and provenance agree. The legacy executable and global package state remain unchanged.
3. Exercise manual, Cargo-owned, checks-only and npm-registry override paths.
   - IT-004-SC-03: Manager calls occur only for a verified supported owner and explicit mutation request. The sibling npm prefix and files are unchanged.
4. Restore the prior candidate and rerun configuration and command replay. Inspect release metadata.
   - IT-004-SC-04: The restored binary reads unchanged operator state. The candidate records source availability and exact inputs before any publication.

## Expected Results

A single candidate artifact per platform underlies both packaging formats. Update uses its proven owner, rollback leaves state usable, and a candidate cannot change the default or downstream installs.

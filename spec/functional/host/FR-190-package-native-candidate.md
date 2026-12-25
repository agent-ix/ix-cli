---
id: FR-190
title: "Package one binary as a native archive and an npm candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Package one binary as a native archive and an npm candidate

## Description

When the release owner packs a built `ix` binary, the candidate tool shall write a native archive, an npm package and a candidate record into a new private staging directory.

## Behavior

- The archive and the npm package shall hold the same bytes of the one built binary. The tool shall not rebuild or modify it.
- The tool shall read the source revision and state from the binary's `version --json` report and refuse a binary whose state is not clean. It shall refuse a previous binary whose revision is the candidate's. It shall not require a clean state of the previous binary, because a `cargo install` build made without [the source stamp](./FR-193-stamp-built-source.md) reports a modified tree. It shall identify that binary by its digest.
- The tool shall read `Cargo.lock` and `LICENSE` from the source repository at the binary's revision. It shall refuse a revision that the repository does not hold.
- The candidate record `candidate.json` shall hold the version, target, license identifier, source revision, the SHA-256 of `Cargo.lock`, every Git dependency of the lock, the packaging toolchain, the binary digest, each artifact digest, the supported previous version, revision and binary digest, the persistence formats, the staging location and the publication state.
- The lock digest, Git dependencies and toolchain are recorded because FR-057 requires the record to hold the Cargo lock and the exact inputs, and the record travels with the artifacts to readers who have no checkout. The toolchain is the one of the packing host.
- The publication state shall be `private-staging`. The record shall hold the release owner's source-availability decision when one is given and an empty decision otherwise.
- The npm package shall have its own name per target, be marked private, restrict itself to the target's operating system and processor, and hold no script and no launcher.
- The tool shall refuse an existing staging directory. It shall publish, tag, sign and upload nothing.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-190-AC-1 | The binaries in the archive and the npm package are byte-for-byte the packed binary, and every recorded digest matches its file. | Test |
| FR-190-AC-2 | The record names the license, the binary's revision, the lock digest and Git dependencies at that revision, the previous version and revision, `private-staging` and the given or empty source-availability decision. | Test |
| FR-190-AC-3 | The npm package is private, is restricted to the target, has no script and is not the legacy npm package name. | Test |
| FR-190-AC-4 | A candidate binary that is not clean, an unknown revision, a previous build of the candidate's revision and an existing staging directory are each refused and leave no candidate record. | Test |

## Dependencies

- [Native candidates, update ownership and parity evidence](./FR-057-distribution-update-and-parity.md)

---
id: FR-214
title: "Stage and roll back a native candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-205"
    type: requires
---

# Stage and roll back a native candidate

## Description

When a release owner packages a built `ix` binary, the candidate tool shall produce the native archive and the npm packages from that one binary and record what it was built from.

## Behavior

- With `--catalog DIR`, the archive also holds every file of that directory under `ix-catalog/`, beside the binary. This is the standard download. Without it, the archive holds `ix` alone, which is the small download. The record names each catalog file with its digest. The directory holds `ix-index.json` and only regular files and directories, else the tool shall refuse and write nothing. All platforms of one candidate carry the same catalog. Installation and the npm platform package keep `ix-catalog` beside the binary, where [FR-187](../catalog/FR-187-starter-bundle.md) reads it.
- Each catalog file is at most 512 MiB unpacked. A catalog file above this limit is refused before the archive or record is written.
- The `ix-dist` tool is internal to this repository. It uploads nothing and starts no registry command.
- When it archives a binary, the tool shall ask that binary for its version, source revision, source state and state formats, on the platform that runs it. It shall read `Cargo.lock`, the license and the optional modules' manifests from that revision in Git. If the source state is not clean or the revision is absent, then the tool shall refuse and write nothing.
- The tool shall write a record beside the archive: version, revision, platform, license, digest of `Cargo.lock`, Git sources in it, digests of the binary and the archive, state formats, and the standard and optional command inventory. The optional inventory lists the routes of the modules that the binary names but does not contain.
- On Linux, the record shall name the newest glibc version that the binary needs.
- When it assembles a candidate, the tool shall refuse records that differ in version, revision, license, inputs, state formats or inventory, and archives or binaries whose digest differs from their record.
- npm admits every combination of the operating systems and processors that the launcher names. If a combination has no archive, then the tool shall refuse to assemble the set. On every other platform npm refuses the launcher before it changes the installed `ix`.
- The candidate manifest shall name the supported previous version with its revision, and state that source availability is pending the owner's approval. Each npm package is marked `private`, so npm refuses to publish it until a release changes that.
- The npm launcher shall start the binary of the matching platform package with the same arguments, streams and exit status. FR-205 owns its refusals.
- When it installs a candidate, the tool shall place the binary under its revision in a separate staging root, compare digest and identity with the record, and then switch the root's `bin/ix` link in one step. Earlier revisions stay in the root.
- An installed revision identifies its complete candidate, including whether its archive carries a catalog. A different candidate for an already installed revision is refused without changing the record, catalog files or active link.
- When the root already has an active binary, the tool shall first run read-only state commands with both binaries. If the new target fails one that the active binary passes, or supports only an older version of a state format, then the tool shall refuse the switch and change neither the link nor the state. This applies to installation and to rollback.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-214-AC-1 | A binary with a source state other than clean, an unknown revision or an unreadable identity is refused and leaves no output. A clean one produces an archive and a record with every listed member, equal for two runs. | Test |
| FR-214-AC-2 | Assembly refuses records with different revisions or lockfile digests, and an archive changed after its record was written. | Test |
| FR-214-AC-3 | The binary in the archive, the platform package and the staging root have the recorded digest, version and revision. | Test |
| FR-214-AC-4 | Installation and rollback in a staging root change no file of an `ix` installed elsewhere. Rollback activates the previous revision, which reads the state that the candidate wrote. Installing a candidate with the same revision but a different catalog variant is refused, and leaves the installed record and active link unchanged, in either staging order. | Test |
| FR-214-AC-5 | A target that cannot read the current state, or that supports an older format, is refused before the switch. The link, both binaries and the state are unchanged. | Test |
| FR-214-AC-6 | The candidate manifest names the license, input revisions, previous version and pending source availability, and npm refuses to publish its packages. | Test |
| FR-214-AC-7 | Assembly refuses archives for Linux x64 and macOS arm64 together and writes no package. On a platform without an archive, npm refuses the assembled launcher, and the `ix` that npm installed earlier still runs. | Test |
| FR-214-AC-8 | An archive made with a catalog holds its files beside the binary, and so do the npm platform package and the installed revision. An archive made without one holds `ix` alone. A catalog without an index, with another kind of entry, or with a file above 512 MiB unpacked is refused and leaves no output. | Test |

## Dependencies

- [Native candidates](./FR-057-distribution-update-and-parity.md)
- [Delivery through npm](./FR-205-deliver-through-npm.md)

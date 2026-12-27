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
- The tool shall write a record beside the archive: version, revision, platform, license, digest of `Cargo.lock`, Git sources in it, digests of the binary and the archive, state formats, and the standard and optional command inventory. The optional inventory lists the routes of the modules that the binary names but does not contain. `flow`, `board` and `relay` come from other repositories, so the tool shall ask the binary which of them it names. It shall list a module once.
- On Linux, the record shall name the newest glibc version that the binary needs.
- When it assembles a candidate, the tool shall refuse records that differ in version, revision, license, inputs, state formats or inventory, and archives or binaries whose digest differs from their record.
- npm admits every combination of the operating systems and processors that the launcher names. If a combination has no archive, then the tool shall refuse to assemble the set. On every other platform npm refuses the launcher before it changes the installed `ix`.
- The candidate manifest shall name the supported previous version with its revision, and state that source availability is pending the owner's approval. Each npm package is marked `private`, so npm refuses to publish it until a release changes that.
- The npm launcher shall start the binary of the matching platform package with the same arguments, streams and exit status. FR-205 owns its refusals.
- When it installs a candidate, the tool shall place the binary under its revision in a separate staging root, compare digest and identity with the record, and then switch the root's `bin/ix` link in one step. Earlier revisions stay in the root.
- An installed revision identifies its complete candidate, including whether its archive carries a catalog. A different candidate for an already installed revision is refused without changing the record, catalog files or active link.
- When the root already has an active binary, the tool shall first run read-only state commands with both binaries. If the new target fails one that the active binary passes, or supports only an older version of a state format, then the tool shall refuse the switch and change neither the link nor the state. This applies to installation and to rollback.

### Native release workflow

The workflow `release-native.yml` shall start only when a person dispatches it.
It builds each platform of the candidate on a runner of that platform, archives
the binary, and installs the archive into an empty staging root. It then
assembles the four archives of the one dispatched commit into the platform
packages, the launcher package and `candidate.json`, and keeps them as workflow
artifacts. The workflow has read access to the repository contents only. It
creates no tag or release and publishes no package.

### Proving the switch safe

The staging tool shall retain the format comparison and the read-only probes
`config doctor`, `marketplace list`, `modules` and `modules authority`. Under
[FR-057](./FR-057-distribution-update-and-parity.md), the candidate shall also
prove that the proposed reader can enforce the [lifecycle contract](../modules/FR-060-scoped-module-receipts.md)
for the root, including retained generations, enrolled projects outside the
working directory and durable withdrawals. The tool shall check the
target's ability to write within the declared window before activation.
The proof shall hold through the link change. A concurrent publication invalidates an earlier observation.

Equal version numbers, a missing format map and two failed probes give no
proof of compatibility. Both hosts must pass the applicable reads on valid
shared state. A release without a format map still needs successful reads
and evidence for that exact revision. If either fails, a record is malformed,
an intent is unresolved or the proposed reader would ignore an effective
restriction, then the tool
shall refuse with `Code::Incompatible` before activation. A candidate may
inspect enriched version 1 records on an isolated copy without making those
records eligible for a switch to the original reader.

### Qualification evidence

Use real executables built from clean, recorded revisions in separate,
disposable user and project roots. Keep three roles distinct: the original
reader and writer (`rust-v0.1.0` at `c012d02`), the historical failing candidate
(`83bf2a1`) and the repaired candidate. For the historical control, first
read each writer's own fixture with that writer, then attempt both cross-reads.
Preserve the two failing roots and executables for comparison.

Record full revisions, platform, released artifact identity, exact arguments,
both streams and exit statuses. Before and after each refusal, read the active
link target and directly compare the bytes of the installed record, both
binaries and the fixture's generation, receipt, authority and withdrawal files.
Check that previously absent records remain absent, including publication
intents and proposed successor generations. Repeat the same command and
compare the selected activation, output, exit status, module launches and
broker effects. Use a synthetic module and keep private registrations and
secrets out of the fixtures. A settings-only switch cannot qualify module state.

Qualify a replacement only from the reviewed fix at its exact merged revision.
The evidence shall identify which binary wrote each state and which binaries
can read and enforce it. Native rebuild and platform rollout retain their
independent release gates.

### Draft format checkpoint

A private catalog writer qualification build reports authority and module
generation format 2. The native staging path for the pinned window retains
its audited ceiling of 1, including on an empty root. It refuses to stage or
switch an unapproved v2 writer through that path. A root after its first
v2 authority write or generation publication is ineligible for a switch back
to `rust-v0.1.0`. An inspected retained v2 generation blocks the switch even
if another generation is selected. The refusal preserves the active link and
all state. A clean v1-only root with ordinary linked receipts remains subject
to the existing rollback checks.

Before this draft can become a supported candidate, approve a new rollback
reader and recovery plan, bind its exact revision and format capability, and
qualify the positive and negative cases of AC-9 through AC-11 with real
binaries. Include a partially completed catalog approval, exact registered
dependency closure, grant and trust revocations, and a damaged or refused
publication. Retain the v1 backup and qualification fixtures independently
of the disposable draft writer root.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-214-AC-1 | A binary with a source state other than clean, an unknown revision or an unreadable identity is refused and leaves no output. A clean one produces an archive and a record with every listed member, equal for two runs. | Test |
| FR-214-AC-2 | Assembly refuses records with different revisions or lockfile digests, and an archive changed after its record was written. | Test |
| FR-214-AC-3 | The binary in the archive, the platform package and the staging root have the recorded digest, version and revision. | Test |
| FR-214-AC-4 | Install and activate a trusted linked command with the original binary. Switch forward, list the same receipt and activation and invoke it. In a fresh root install and activate a representable link with the candidate. Roll back and invoke it with the original binary. In both cases both tools agree on IDs, exact arguments, stdout, stderr and status. Neither switch changes the operator state or another installation. Both staging orders still refuse a different catalog variant for the same revision without changing the record or active link. | Test |
| FR-214-AC-5 | Stage an unsupported target, a lower format, an enriched receipt for the original reader, a withdrawal the target would ignore, an unreadable project generation and a malformed receipt that both readers reject. Each incompatible switch fails with `Code::Incompatible`, exit 1 and a diagnostic on stderr. The link selects the same revision. Direct reads show byte-identical binaries, installed record and operator files, no new state and unchanged command and authorization outcomes. | Test |
| FR-214-AC-6 | The candidate manifest names the license, input revisions, previous version and pending source availability, and npm refuses to publish its packages. | Test |
| FR-214-AC-7 | Assembly refuses archives for Linux x64 and macOS arm64 together and writes no package. On a platform without an archive, npm refuses the assembled launcher, and the `ix` that npm installed earlier still runs. Archives of all four platforms assemble into four platform packages, each limited to its own operating system and processor, and one launcher that depends on all of them. | Test |
| FR-214-AC-8 | An archive made with a catalog holds its files beside the binary, and so do the npm platform package and the installed revision. An archive made without one holds `ix` alone. A catalog without an index, with another kind of entry, or with a file above 512 MiB unpacked is refused and leaves no output. | Test |
| FR-214-AC-9 | With `rust-v0.1.0` pinned, upgrade an ordinary trusted link, change its operation approval and exercise its command and grant. Roll back after each change. The pinned reader selects the updated receipt and activation and honors only their current grants. Revoke the grant, then the linked artifact's trust. Revoked grants yield `capability_denied` with zero broker effects. Revoked trust yields `trust_denied` with zero launches. Both use Refused and leave stdout empty. A link that needs a dependency without an enforceable source binding is refused before any write or launch. When a separately approved rollback reader can enforce such bindings, upgrade a linked module and its dependency together and repeat the grant cases after rollback with the exact new closure. Revoking dependency trust then yields `trust_denied` with Refused, empty stdout and zero launches. | Test |
| FR-214-AC-10 | Reproduce both historical failures in isolation. The original reader rejects the enriched generation from `83bf2a1`. The broken reader at `83bf2a1` rejects the original receipt. Both switches preserve the link and state. The repaired reader reopens both valid fixtures without rewriting either, retains exact receipt and activation IDs and enforces the recorded review, approved variables and withdrawal decisions on enriched input. A blocked command exits Refused with a diagnostic on stderr, empty stdout and zero launches. On the original fixture during the window the repaired host commits a representable linked install and refuses an incompatible mutation with `rollback_incompatible` before any persistent change. | Test |
| FR-214-AC-11 | Compare host JSON, archive record and manifest with actual changes to receipts, active bindings and trust. A mismatched declaration, an ignored block despite successful probes, or a changed generation between preflight and link replacement cannot authorize the switch. | Test |
| FR-214-AC-12 | The native release workflow has manual dispatch as its only trigger and `contents: read` as its only permission. It builds, archives and installs every platform that the candidate tool admits, each once, and assembles them together. It has no secret, and no step publishes, tags or creates a release. | Test |

## Dependencies

- [Native candidates](./FR-057-distribution-update-and-parity.md)
- [Delivery through npm](./FR-205-deliver-through-npm.md)

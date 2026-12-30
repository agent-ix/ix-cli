---
id: FR-214
title: "Stage and switch a native candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-205"
    type: requires
---

# Stage and switch a native candidate

## Description

When a release owner packages a built `ix` binary, the candidate tool shall produce the native archive and the npm packages from that one binary and record what it was built from.

## Behavior

- With `--catalog DIR`, the archive also holds every file of that directory under `ix-catalog/`, beside the binary. This is the standard download. Without it, the archive holds `ix` alone, which is the small download. The record names each catalog file with its digest. The directory holds `ix-index.json` and only regular files and directories, else the tool shall refuse and write nothing. All platforms of one candidate carry the same catalog. Installation and the npm platform package keep `ix-catalog` beside the binary, where [FR-187](../catalog/FR-187-starter-bundle.md) reads it.
- `ix-dist catalog --dir DIR` shall make that directory from the [official catalog](../catalog/FR-186-official-catalog.md). It holds the newest listed release of `agent-ix/starter` that is not a pre-release and every release that the resolver of [FR-085](../catalog/FR-085-resolve-marketplace-dependencies.md) selects for it on each platform of that release, with the packages of all their platforms from the GitHub releases that the catalog names. The copy therefore holds what `ix install agent-ix/starter` selects. Its index has these entries unchanged and the publishers and withdrawals of the catalog. If a package differs from its listed digest, if that starter release does not resolve on one of its platforms, for example because a member is withdrawn or has no package there, or if `DIR` is not empty, then the tool shall refuse. The index is written last, so a refused copy has none and cannot become a download.
- `ix-dist catalog` shall also put the [specification modules](../catalog/FR-187-starter-bundle.md#specification-modules) of the set into `DIR/spec-modules`. It takes the program from the copied `quoin` package of the platform that runs the tool, after the digest check, and starts `quoin module ensure-defaults` with a temporary home and no other variable than `PATH`. So the modules are the ones that this Quoin release pins, and they come from their public Git repositories. If the set has no `quoin` package for that platform, if the command fails, or if its result holds no module or another kind of entry than files and directories, then the tool shall refuse.
- The small download is `ix-<version>-<target>.tar.gz` and the standard one `ix-standard-<version>-<target>.tar.gz`, each with a `.json` record of the same name, so one release can hold both.
- Each catalog file is at most 512 MiB unpacked. A catalog file above this limit is refused before the archive or record is written.
- The `ix-dist` tool is internal to this repository. Only its `publish` command starts a registry command.
- When it archives a binary, the tool shall ask that binary for its version, source revision, source state and state formats, on the platform that runs it. It shall read `Cargo.lock`, the license and the optional modules' manifests from that revision in Git. If the source state is not clean or the revision is absent, then the tool shall refuse and write nothing.
- The tool shall write a record beside the archive: version, revision, platform, license, digest of `Cargo.lock`, Git sources in it, digests of the binary and the archive, state formats, and the standard and optional command inventory. The optional inventory lists the routes of the modules that the binary names but does not contain. `flow`, `board` and `relay` come from other repositories, so the tool shall ask the binary which of them it names. It shall list a module once.
- On Linux, the record shall name the newest glibc version that the binary needs.
- When it assembles a candidate, the tool shall refuse records that differ in version, revision, license, inputs, state formats or inventory, and archives or binaries whose digest differs from their record.
- npm admits every combination of the operating systems and processors that the launcher names. If a combination other than macOS on Intel has no archive, then the tool shall refuse to assemble the set. On every other platform npm refuses the launcher before it changes the installed `ix`.
- macOS on Intel is not supported and has no archive. npm installs the launcher there, and the launcher exits with status 2 and names the command that installs 0.10.3 ([FR-205](./FR-205-deliver-through-npm.md)).
- The candidate manifest shall name the release before it by tag and by the revision of that tag, and state that source availability is pending the owner's approval. Each npm package is marked `private`, so npm refuses to publish it. An [approved assembly](#publication-on-npm) changes both.
- The npm launcher shall start the binary of the matching platform package with the same arguments, streams and exit status. FR-205 owns its refusals.
- When it installs a candidate, the tool shall place the binary under its revision in a separate staging root, compare digest and identity with the record, and then switch the root's `bin/ix` link in one step. Earlier revisions stay in the root.
- An installed revision identifies its complete candidate, including whether its archive carries a catalog. A different candidate for an already installed revision is refused without changing the record, catalog files or active link.
- When the root already has an active binary, the tool shall first run read-only state commands with both binaries. If either binary fails one, or the target's record does not declare a state format of the active binary or declares an older version of it, then the tool shall refuse the switch and change neither the link nor the state. This applies to an installation and to the selection of a revision that is already in the root.
- When the root has no active binary and the operator state is not empty, the tool shall first run the same commands with the target.

### Native release workflow

The workflow `release-native.yml` shall start only when a person dispatches it.
It builds each platform of the candidate on a runner of that platform, archives
the binary, and installs the archive into an empty staging root. It then
assembles the three archives of the one dispatched commit into the platform
packages, the launcher package and `candidate.json`, and keeps them as workflow
artifacts. The assembled packages come from the small downloads. The workflow also
copies the starter set once and archives the same binary with it on each platform.
It installs each of these standard downloads into an empty root too and keeps
them as separate artifacts. If the starter set cannot be copied, then the run shall
make no standard download, show the failed copy, and still succeed with the small
downloads and the npm packages, because [publication](#publication-on-npm) needs a
successful run. The assembling checkout holds the release tags, because the manifest
records the revision of the previous one. The workflow has read access to the repository contents only. It
creates no tag or release and publishes no package.

### Publication on npm

When the release owner names the recorded source-availability decision, `ix-dist
assemble --approval URL` shall write that link into `candidate.json` and leave
`private` out of the packages. The packages are otherwise the same. The tool
shall refuse the approval and write nothing if one of these facts does not hold:

- The link is an `https` URL.
- The version is a release above 0.10.3, the last TypeScript version, so that no
  earlier installation counts it as older.
- The checkout is at the revision of the archives and has no changed tracked file,
  because the launcher and the README come from the tool.

`ix-dist publish` stages the packages of an approved candidate on npmjs with
`npm stage publish`, each under the dist-tag `next`. npmjs serves a staged package
only after a maintainer approves it with two-factor authentication. The tool shall
stage the platform packages before the launcher, which needs them, and a
maintainer approves them in that order. Before the first upload it shall compare each package
with its digest in `candidate.json` and ask npmjs for the same name and version.
A package that npmjs already has with the same integrity is skipped. npm refuses to
stage a version that is already staged, so the maintainer approves or rejects the
staged packages before a stopped publication is repeated. If npmjs has other contents or cannot be read, then
the tool shall upload nothing. With `--check` it reports what it would upload and
uploads nothing.

No command of the tool moves the `latest` tag. The owner moves it, and that is the
switch of [FR-205](./FR-205-deliver-through-npm.md).

The workflow `release.yml` shall start only when a person dispatches it on `main`.
It takes the archives of a successful run of `release-native.yml` on `main`,
checks out their commit, assembles them with the approval and publishes them. It
only checks unless the person selects publication. It authenticates to npm with
its own identity token. npm accepts that identity only for a package that exists,
so the upload step alone may read the secret `NPM_TOKEN`, and only when the person
selects bootstrap for a first publication. Otherwise the step sets no token.

### Proving the switch safe

The staging tool shall compare the recorded formats and run the read-only probes
`config doctor`, `marketplace list`, `modules` and `modules authority`. Under
[FR-057](./FR-057-distribution-update-and-parity.md), it shall also validate the
[lifecycle records](../modules/FR-060-scoped-module-receipts.md) of the operator
root, including retained generations, enrolled projects outside the working
directory and durable withdrawals. The proof shall hold through the link change.
A concurrent publication invalidates an earlier observation.

Two failed probes give no proof of compatibility. Both hosts must pass the
applicable reads on valid shared state. A record without a format map gives no
evidence of the formats that its binary reads. Such a binary can be replaced, but
it is no target for a switch from one that declares its formats. If a probe fails,
a record is malformed, an installed binary differs from its record or an intent is
unresolved, then the tool shall refuse with `Code::Incompatible` before
activation.

Catalog receipts, trust bound to a registration and withdrawal decisions do not
block a switch between binaries that declare the same formats. The tool needs no
fixed earlier release and no separate recovery plan, because state formats move
forward only.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-214-AC-1 | A binary with a source state other than clean, an unknown revision or an unreadable identity is refused and leaves no output. A clean one produces an archive and a record with every listed member, equal for two runs. | Test |
| FR-214-AC-2 | Assembly refuses records with different revisions or lockfile digests, and an archive changed after its record was written. | Test |
| FR-214-AC-3 | The binary in the archive, the platform package and the staging root have the recorded digest, version and revision. | Test |
| FR-214-AC-4 | Switch from a binary whose record has no format map to one that declares its formats, and then to a later revision with the same formats. Select the earlier of the two again. Each switch selects the exact revision, changes no operator state and leaves another installation unchanged. Repeat with operator state that holds catalog trust and a withdrawal decision. Both staging orders still refuse a different catalog variant for the same revision without changing the record or active link. | Test |
| FR-214-AC-5 | Stage an unsupported target, a target with a lower state format, a target without a format map after one that declares its formats, two binaries that fail the same probe, and a target for a root with a malformed receipt, generation, authority record or withdrawal ledger. Each switch fails with `Code::Incompatible` and a diagnostic. The link selects the same revision. The installed record and operator files keep their bytes, and the refused revision is not installed. | Test |
| FR-214-AC-6 | Without an approval, the candidate manifest names the license, input revisions, previous version and pending source availability, and npm refuses to publish its packages. | Test |
| FR-214-AC-7 | Assembly refuses archives for Linux x64 and macOS arm64 together and writes no package. On a platform without an archive, npm refuses the assembled launcher, and the `ix` that npm installed earlier still runs. Archives of all three platforms assemble into three platform packages, each limited to its own operating system and processor, and one launcher that depends on all of them. On macOS on Intel, npm installs that launcher, which exits with status 2 and names the command that installs 0.10.3. | Test |
| FR-214-AC-8 | An archive made with a catalog holds its files beside the binary, and so do the npm platform package and the installed revision. An archive made without one holds `ix` alone. A catalog without an index, with another kind of entry, or with a file above 512 MiB unpacked is refused and leaves no output. | Test |
| FR-214-AC-9 | A candidate of this source reads the state that `rust-v0.1.0` wrote: a linked receipt with its activation, trust and grant, and an original catalog receipt. The linked command keeps its receipt, activation and grant and starts. The catalog receipt is listed as `trust_denied` and starts after a fresh approved install. | Test |
| FR-214-AC-11 | Compare host JSON and archive record with the installed binary. A mismatched declaration, a replaced binary or record, or a changed receipt, activation, trust decision or withdrawal between preflight and link replacement cannot authorize the switch. | Test |
| FR-214-AC-12 | The native release workflow has manual dispatch as its only trigger and `contents: read` as its only permission. It builds, archives and installs every platform that the candidate tool admits, each once, and assembles them together. It has no secret, and no step publishes, tags or creates a release. | Test |
| FR-214-AC-13 | Assembly with an approval records the link, and npm accepts the packages for publication. An approval that is not an `https` URL, a version that is a pre-release or not above 0.10.3, a checkout at another revision and a changed tracked file are each refused, and no package is written. | Test |
| FR-214-AC-14 | Publication runs `npm stage publish` for the platform packages and then the launcher, each to npmjs under `next`, and never `npm publish`. A repeated publication stages only what npmjs lacks. A candidate without an approval, a changed package, other contents under the same version and an unreadable registry each end with no upload. `--check` uploads nothing. A failed upload ends the publication before the launcher. | Test |
| FR-214-AC-15 | The npm release workflow has manual dispatch as its only trigger, runs only on `main` and publishes only when that input is selected, which is off by default. It uses archives of a successful native release run on `main` and the commit of that run. It has read access to contents and runs and an identity token. Its upload step alone reads a secret, `NPM_TOKEN`, only when bootstrap is selected, which is off by default. It moves no dist-tag and creates no tag or release. | Test |
| FR-214-AC-16 | From an official catalog with two starter releases and a module outside them, the catalog command copies the newer starter release and the releases that resolve with it, with every package and unchanged metadata. A bundle member without a version requirement is copied too, and a newer pre-release of the starter is not. A missing member, a requirement that no listed release satisfies, a member without a package for one platform of the starter, an advisory or blocked release, a missing or changed package and a directory with a file are refused, and no index is written. An archive with a catalog is named `ix-standard-<version>-<target>.tar.gz` and one without `ix-<version>-<target>.tar.gz`. The workflow puts one copy into the standard download of each platform. A failed copy fails neither the run nor the small downloads and the npm packages, and makes no standard download. | Test |
| FR-214-AC-17 | The catalog command also copies every file that `quoin module ensure-defaults` of the copied Quoin installs as a specification module, and nothing else of its home, into `spec-modules`. The program sees no variable of the caller except `PATH`. A set without a `quoin` package for the running platform, a failed command and a result without a module are refused, and no index is written. The archive and the installed candidate hold the same files. | Test |

## Dependencies

- [Native candidates](./FR-057-distribution-update-and-parity.md)
- [Delivery through npm](./FR-205-deliver-through-npm.md)

# Build and try a native release candidate

A release candidate is one `ix` binary per platform, packed as a native archive
and as npm packages. You can install it beside the `ix` that you use, and return
to the previous version. Building one publishes nothing.

Run the commands in a clean checkout of the commit to release. You need Rust,
Git, Node.js and npm.

## Build the archives

On a computer of each platform, build the binary once and archive it:

```sh
mkdir -p dist/candidate
cargo build --locked --release -p ix
cargo run --locked -p ix-dist --example ix-dist -- archive --dir dist/candidate
```

This is the small download, with `ix` alone. The standard download also has the
starter set: IX Flow, Quire and Quoin. Copy the set from the official catalog, then
archive the same binary with it:

```sh
mkdir -p dist/catalog dist/standard
cargo run --locked -p ix-dist --example ix-dist -- catalog --dir dist/catalog
cargo run --release --locked -p ix-dist --example ix-dist -- \
  archive --dir dist/standard --catalog dist/catalog
```

`ix` reads the set from `ix-catalog` beside itself, so
`ix install agent-ix/starter --offline` works. The set has the packages of all its
platforms. The copy also runs the Quoin of the set once, which puts the default
specification modules into `ix-catalog/spec-modules`, so `ix quire validate` works
without a network too. For this it needs a network and a platform that has a Quoin
package. Use one directory per kind of download, because a directory can have only one
archive per platform.

This writes `ix-<version>-<target>.tar.gz`, or `ix-standard-<version>-<target>.tar.gz`,
and a `.json` record. The record has the source commit, the digests, the exact Git
dependencies and the commands of the binary. A binary from modified files is refused.

A Linux binary needs the glibc version of the computer that built it, or newer.
The record names that version as `glibc`. Build on the oldest system that you
want to support.

| Platform | Target | Build on |
|---|---|---|
| Linux, Intel or AMD | `x86_64-unknown-linux-gnu` | Linux x86_64 |
| Linux, Arm | `aarch64-unknown-linux-gnu` | Linux arm64 |
| macOS, Apple silicon | `aarch64-apple-darwin` | macOS arm64 |

One Apple silicon Mac with Docker can build all three. For Linux, run the two commands from [Build the archives](#build-the-archives) in
an `ubuntu:22.04` container with `--platform linux/arm64` or `--platform
linux/amd64`. The plain image has neither Rust, Git, Node.js nor a C compiler, so
install them in the container first. Those binaries need glibc 2.34 or newer.

## Make the npm packages

Choose the platforms to assemble together. npm checks the operating system and
the processor separately, so the set must have an archive for each combination of
the two. These sets work:

- one platform
- both Linux platforms
- Linux arm64 and macOS arm64
- all three platforms

macOS on Intel is not supported, so a set needs no archive for it. npm installs the
launcher there, and the launcher exits 2 and names the command that installs 0.10.3.

Linux x64 with macOS arm64 is refused. npm would also install that set on Linux
arm64 and replace a working `ix` with one that can't start.

Copy the archives and records of the set into one `dist/candidate`, then name the
tag of the release that the candidate replaces. The tag must be in your checkout:

```sh
cargo run --locked -p ix-dist --example ix-dist -- \
  assemble --dir dist/candidate --previous v0.12.1
```

This adds one npm package per platform, the `@agent-ix/ix` launcher package and
`candidate.json`. The npm packages contain the archived binaries. Archives from
different commits are refused.

## Build all platforms on GitHub

The workflow [Native release candidate](../.github/workflows/release-native.yml)
does both steps for one commit. It starts only when you run it by hand. Each
platform builds on its own runner, installs its archive into an empty directory and
starts the binary. The last job assembles the npm packages. Download the artifact
`candidate` from the run. It holds the small downloads, the npm packages and
`candidate.json`. The artifacts `standard-<target>` hold the standard downloads.
If the job `Copy the starter set` fails, the run still succeeds, but it has no
standard downloads. Correct the official catalog, then run the workflow again.
To publish both kinds, attach their archives and records to the GitHub release of the
version.

The workflow publishes nothing and has no credential to do so.

## Try the candidate

Install into a separate directory:

```sh
cargo run --locked -p ix-dist --example ix-dist -- \
  install --dir dist/candidate --root ~/ix-candidate
~/ix-candidate/bin/ix version
```

To try the npm packages, install both files into a separate prefix:

```sh
npm install -g --prefix ~/ix-candidate-npm \
  dist/candidate/agent-ix-ix-linux-x64-*.tgz dist/candidate/agent-ix-ix-[0-9]*.tgz
~/ix-candidate-npm/bin/ix version
```

Neither command changes the `ix` on your `PATH`. The candidate uses your normal
configuration. To keep it separate, set `IX_CONFIG_ROOT` to an empty directory.

## Return to the previous version

Each installed revision stays in the directory. Activate an earlier one by its
commit:

```sh
cargo run --locked -p ix-dist --example ix-dist -- \
  rollback --root ~/ix-candidate --revision <commit>
```

The earlier binary must declare every state format of the active one, and it must
first read your current configuration, catalog sources, installed modules and trust
decisions. Otherwise the switch is refused and nothing changes. `rust-v0.1.0`
declares no formats, so you cannot switch from a later candidate to it. The check
covers the installed modules of every project. It reads project settings only from
the current directory, so run it in the project that you use.

## Standard and optional commands

`candidate.json` lists every command route. The standard ones are in the binary.
The optional ones come from modules that you install:

| Module | Commands |
|---|---|
| `agent-ix/auth` | `login`, `logout`, `whoami` (unavailable in the first Rust release) |
| `agent-ix/flow` | `flow` |
| `agent-ix/board` | `board` |
| `agent-ix/relay` | `relay` |

The archive tool includes `flow`, `board` and `relay` only when the archived
binary names their providers in a clean environment.

See [Optional modules](./optional-modules.md).

The first Rust release has no configured live identity backend. Its `ix local
auth` group and `agent-ix/auth` module commands are unavailable. The retained
auth documentation describes the contract and planned integration only.

## Publish on npm

A publication uses the archives of one successful run of the workflow
[Native release candidate](../.github/workflows/release-native.yml) on `main`.
Before it:

- The owner's approval of the license and source availability is recorded, and you
  have its link. Without the link, `candidate.json` says `pending` and the packages
  are marked `private`, so npm refuses them.
- The version in `crates/ix/Cargo.toml` is a release above 0.10.3, the last
  TypeScript version, and npm does not have it.

Then run the workflow [Release to npm](../.github/workflows/release.yml) on `main` with
the run ID and the link. It makes the packages again with the approval and compares them
with npmjs. It stages them only if you select `publish`.

A staged package is not yet published. A maintainer of the package approves each one
with two-factor authentication, on npmjs.com or with npm 11.15.0 or later, the platform
packages first and `@agent-ix/ix` last:

```sh
npm login --registry https://registry.npmjs.org/
npm stage list --registry https://registry.npmjs.org/
npm stage approve <stage-id> --registry https://registry.npmjs.org/
```

`npm stage` ignores the registry setting of the scope, so give `--registry`.

npm refuses to stage a version that is already staged. If a run stops partway, approve
or reject (`npm stage reject <stage-id> --registry https://registry.npmjs.org/`) what is staged, then run the workflow again.
It skips the packages that npmjs already serves.

Each package gets the tag `next`. No installation follows that tag by itself. To use
the version, name the tag:

```sh
npm install -g --@agent-ix:registry=https://registry.npmjs.org/ @agent-ix/ix@next
```

To keep the TypeScript `ix` on `PATH` beside it, add `--prefix ~/ix-next` and start
`~/ix-next/bin/ix`.

### First publication of a platform package

npm accepts the identity of a workflow only for a package that exists and names that
workflow as its Trusted Publisher. For a new platform package, an owner of the npm
organization therefore does this once:

1. Store a stage-only npm token that can publish in `@agent-ix` as the organization
   secret `NPM_TOKEN`.
2. Run the workflow with `publish` and `bootstrap`, then approve the four packages.
3. In the settings of each of the four packages on npmjs, name the repository
   `agent-ix/ix-cli` and the workflow `release.yml` as the Trusted Publisher.

Later publications leave `bootstrap` off and use the workflow's identity.

### Switch every user

The owner of the package moves `latest`:

```sh
npm dist-tag add @agent-ix/ix@<version> latest --@agent-ix:registry=https://registry.npmjs.org/
```

From then on, users of the TypeScript `ix` 0.10.3 switch with one of these commands:

```sh
npm install -g @agent-ix/ix@latest
ix update --registry https://registry.npmjs.org/
```

`npm update -g` switches them too. A plain `ix update` in 0.10.3 looks in another registry,
fails and keeps 0.10.3. The [switch guide](switch-from-npm.md) has the details. In the Rust
`ix`, a plain `ix update` installs the new version.

The platform packages need no tag, because the launcher names their exact
version. Correct a defect with a higher version, published and tagged in the same way.

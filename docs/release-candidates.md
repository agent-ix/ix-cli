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

This is the small download, with `ix` alone. For the standard download, add
`--catalog <directory>`. The directory holds `ix-index.json` and the module
packages that it names, and `ix` reads them from `ix-catalog` beside itself, so
`ix install agent-ix/starter --offline` works. Use one directory per kind of
download, because both have the same file names.

This writes `ix-<version>-<target>.tar.gz` and a `.json` record. The record has
the source commit, the digests, the exact Git dependencies and the commands of
the binary. A binary from modified files is refused.

A Linux binary needs the glibc version of the computer that built it, or newer.
The record names that version as `glibc`. Build on the oldest system that you
want to support.

| Platform | Target | Build on |
|---|---|---|
| Linux, Intel or AMD | `x86_64-unknown-linux-gnu` | Linux x86_64 |
| Linux, Arm | `aarch64-unknown-linux-gnu` | Linux arm64 |
| macOS, Apple silicon | `aarch64-apple-darwin` | macOS arm64 |
| macOS, Intel | `x86_64-apple-darwin` | macOS x86_64 |

One Apple silicon Mac with Rosetta and Docker can build all four. The tool names
the platform that it was built for, so build it for the same target as `ix`:

```sh
rustup target add x86_64-apple-darwin
cargo build --locked --release --target x86_64-apple-darwin \
  -p ix -p ix-dist --bins --example ix-dist
target/x86_64-apple-darwin/release/examples/ix-dist archive \
  --binary target/x86_64-apple-darwin/release/ix --dir dist/candidate
```

For Linux, run the two commands from [Build the archives](#build-the-archives) in
an `ubuntu:22.04` container with `--platform linux/arm64` or `--platform
linux/amd64`. The plain image has neither Rust, Git, Node.js nor a C compiler, so
install them in the container first. Those binaries need glibc 2.34 or newer.

## Make the npm packages

Choose the platforms to assemble together. npm checks the operating system and
the processor separately, so the set must have an archive for each combination of
the two. These sets work:

- one platform
- both Linux platforms, or both macOS platforms
- Linux and macOS for the same processor
- all four platforms

Linux x64 with macOS arm64 is refused. npm would also install that set on Linux
arm64 and replace a working `ix` with one that can't start.

Copy the archives and records of the set into one `dist/candidate`, then name the
tag of the release that the candidate replaces. The tag must be in your checkout:

```sh
cargo run --locked -p ix-dist --example ix-dist -- \
  assemble --dir dist/candidate --previous rust-v0.1.0
```

This adds one npm package per platform, the `@agent-ix/ix` launcher package and
`candidate.json`. The npm packages contain the archived binaries. Archives from
different commits are refused.

## Build all four platforms on GitHub

The workflow [Native release candidate](../.github/workflows/release-native.yml)
does both steps for one commit. It starts only when you run it by hand. Each
platform builds on its own runner, installs its archive into an empty directory and
starts the binary. The last job assembles the npm packages. Download the artifact
`candidate` from the run. It holds the small downloads, the npm packages and
`candidate.json`.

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

## Before a public release

1. The owner approves the license and source availability. Until then
   `candidate.json` says that the decision is pending, and npm refuses to publish
   the packages because they are marked `private`.
2. The version is higher than 0.10.3, the last TypeScript version on npm.
3. The candidate is rebuilt from the release commit on every supported platform.
4. The TypeScript `ix`, the npm `latest` tag and other tools that install `ix`
   change only when the owner says so.

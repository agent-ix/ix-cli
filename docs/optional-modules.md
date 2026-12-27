# Optional modules

`ix login`, `ix logout`, `ix whoami` and `ix flow` come from optional modules.
The first Rust release has no configured live identity backend, so the
`agent-ix/auth` commands are unavailable. `ix flow` remains available from its
module.

| Module | Commands | Source |
|---|---|---|
| `agent-ix/auth` | `ix login`, `ix logout`, `ix whoami` (unavailable in the first Rust release) | [`crates/ix-auth`](../crates/ix-auth) |
| `agent-ix/flow` | `ix flow` | [`ix-flow`](https://github.com/agent-ix/ix-flow) |

Both modules target Linux and macOS. No other module can claim these commands.

## Usage

Install the available module from a configured marketplace that carries it:

```sh
ix install agent-ix/flow
```

### Planned service login

This section documents the `agent-ix/auth` contract for a later release. These
commands are unavailable in the first Rust release.

```sh
ix login service.example          # HTTPS
ix login service.example:8443     # another port is another session
ix whoami
ix logout --host service.example  # keep the other sessions
ix logout                         # remove every session
```

`ix login` prints a code and an approval page on stderr and waits for the
approval. In a desktop session it also opens the page. `--no-browser`,
`IX_NO_BROWSER` or `NO_BROWSER` prevents that. An `http://` host outside
`dev.ix` requires `--insecure`.

Tokens go to the selected [secret store](../spec/functional/secrets/index.md).
Expiry and audience go to the user configuration. An expired session stays
listed until you log in again or log out. Removing the module keeps the stored
sessions, so log out first if you no longer need them.

### Flow

`ix flow` runs the `ix-flow` program that the module contains and forwards every
argument. It does not use an `ix-flow` that you installed separately, and it needs
no network. A workflow sees only the
[variables that `ix` passes to modules](../spec/functional/host/FR-049-host-dispatch-lifecycle.md)
and the [settings of `ix-flow`](../spec/functional/optional/FR-201-tool-module-environment.md),
so for example `GITHUB_TOKEN` and `SSH_AUTH_SOCK` are absent. `ix flow --help` shows the module's
help. `ix flow run --help` shows the help of `ix-flow run`.

The exit status is that of `ix-flow`. The exception is status 5, which `ix`
reserves for an unknown command and reports as 4.

## Where packages come from

A catalog lists each package with its digest and `ix` installs only those bytes.
The packages of the official catalog are in GitHub releases. A network that limits
access must allow these hosts:

| Host | Use |
|---|---|
| `raw.githubusercontent.com` | Index of the official catalog |
| `github.com` | Address of a release package |
| `release-assets.githubusercontent.com` | Download of a release package |

Your own catalog can keep packages beside `ix-index.json` or name a public GitHub
release. For a release, add `packages` to the `release` of the entry and use the file
name of each asset as its `location`:

```json
"packages": { "repository": "acme/ix-modules", "tag": "v0.1.0" }
```

`ix` sends no credential when it downloads a package from a GitHub release, so it
can't read a release of a private repository.

## Use the private Agent IX catalog

Some Agent IX modules are for customers only. Their catalog is a private GitHub
repository, so you need a GitHub account that Agent IX gave read access.

Register the catalog once:

```sh
ix marketplace add private-catalog --kind private --publisher agent-ix \
  --location https://raw.githubusercontent.com/agent-ix/private-catalog/HEAD/ix-index.json \
  --credential-ref private-catalog/authorization
ix secrets set private-catalog/authorization
```

The second command asks for the value of the HTTP `Authorization` header. Enter
`Bearer`, a space and a GitHub token that can read the repository. `ix` keeps it in
your [secret store](../spec/functional/secrets/index.md) and sends it only to this
catalog.

Use a token that can only read, and only this repository, where GitHub lets you create
one: a fine-grained token with the `Contents` permission set to read-only.

`ix marketplace refresh --source private-catalog` then lists the modules, and
`ix install` installs them as from any other catalog. The packages are beside the
index, so no other host is necessary for them.

## Package the modules

These maintainer commands include the unavailable auth module's source package.
Packaging it does not make its commands available in the first Rust release.

Put the manifest and the built executables in one directory:

```sh
cargo build --release -p ix-auth --examples
mkdir -p build/auth/bin build/catalog
cp crates/ix-auth/module/*.toml build/auth/
cp target/release/examples/ix-auth-{login,logout,whoami} build/auth/bin/
ix module validate build/auth
ix module test build/auth
ix module package build/auth --output-dir build/catalog
```

The [`ix-flow`](https://github.com/agent-ix/ix-flow) repository builds and
releases the flow module.

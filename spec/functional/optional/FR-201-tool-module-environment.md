---
id: FR-201
title: "Give team tool modules the variables their programs read"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-200"
    type: requires
---

# Give team tool modules the variables their programs read

## Description

When the host starts a listed first-party tool module, it shall pass the
variables listed for that module in addition to the
[FR-049](../host/FR-049-host-dispatch-lifecycle.md) allowlist.

## Behavior

Without this, `ix board` and `ix relay` lose credentials and session identity
that `ix-board` and `agent-msg` read when run by name, `ix quire` finds
other modules than `quire`, `ix flow` opens other runs than `ix-flow`,
`ix signet` uses another state directory, `ssh-keygen` or verifier policy than
`signet`, and `ix assurance` cannot sign with the keys of an SSH agent.

| Module | Purpose | Additional variables |
|---|---|---|
| `agent-ix/board` | Credentials | `LINEAR_API_KEY`, `GITHUB_TOKEN`, `GH_TOKEN`, `DBUS_SESSION_BUS_ADDRESS`, `SSH_AUTH_SOCK` |
| `agent-ix/board` | Settings and metrics | `IX_BOARD_*`, `IX_PROMETHEUS_URL`, `IX_BUILD_METRICS_URL`, `TEAM_RETRO_HOME` |
| `agent-ix/board` | Session | `HOSTNAME` and every variable of `agent-ix/relay` |
| `agent-ix/relay` | Session and relay | `HERDR_ENV`, `HERDR_PANE_ID`, `IX_RELAY_*`, `AGENT_MSG_ROLE`, `CODEX_HOME`, `CODEX_THREAD_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `DBUS_SESSION_BUS_ADDRESS` |
| `agent-ix/relay` | Board queries, Herdr and SSH | `LINEAR_API_KEY`, `IX_BOARD_*`, `HERDR_SERVER`, `HERDR_SOCKET_PATH`, `SSH_AUTH_SOCK` |
| `agent-ix/relay` | Proxy | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lowercase forms |
| `agent-ix/flow` | Directories of runs and settings, Node program for custom checks | `IX_FLOW_STATE_DIR`, `IX_FLOW_CONFIG_ROOT`, `IX_FLOW_NODE` |
| `agent-ix/signet` | State directory, `ssh-keygen` program, verifier policy file | `SIGNET_HOME`, `SIGNET_KEYGEN`, `SIGNET_VERIFIER_POLICY` |
| `agent-ix/assurance` | Prompt of `ssh-keygen` for a signing key | `SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE`, `DISPLAY` |
| `agent-ix/assurance` | Signing service of `gitsign` | `GITSIGN_*`, `SIGSTORE_CONNECTOR_ID`, `SIGSTORE_FULCIO_ROOT`, `SIGSTORE_FULCIO_URL`, `SIGSTORE_OIDC_CLIENT_ID`, `SIGSTORE_OIDC_CLIENT_SECRET_FILE`, `SIGSTORE_OIDC_ISSUER`, `SIGSTORE_OIDC_REDIRECT_URL`, `SIGSTORE_REKOR_PUBLIC_KEY`, `SIGSTORE_REKOR_URL`, `SIGSTORE_REKOR_VERSION`, `SIGSTORE_ROOT_FILE`, `SIGSTORE_TIMESTAMP_CERT_CHAIN`, `SIGSTORE_TIMESTAMP_SERVER_URL`, `SIGSTORE_TOKEN_PROVIDER` |
| `agent-ix/assurance` | Certificate authorities for network requests | `SSL_CERT_DIR`, `SSL_CERT_FILE` |
| `agent-ix/assurance` | Settings and workflow inputs | `ASSURANCE_PROTECTED_TOKENS`, `EA_GITLAB_RELEASE_RECEIVER_CONFIG`, `EA_SELFTEST_CACHE_DIR`, `GITHUB_OUTPUT`, `REVIEW_GATE_BASE_SHA`, `REVIEW_GATE_PULL_REQUEST`, `REVIEW_GATE_REPOSITORY` |
| `agent-ix/assurance` | It starts `quoin`, `quire` and `ix-flow` | Every variable of `agent-ix/quoin` and `agent-ix/flow` |
| `agent-ix/quire` | Module and schema roots, self-test programs | `IX_HOME`, `IX_FILAMENT_MODULES_PATH`, `IX_SCHEMA_PATH`, `QUIRE_SELFTEST_CACHE_DIR` |
| `agent-ix/quire` | `quire validate` can start `quoin` | Every variable of `agent-ix/quoin` |
| `agent-ix/quoin` | Module and schema roots | `IX_HOME`, `IX_FILAMENT_MODULES_PATH`, `IX_SCHEMA_PATH`, `QUOIN_MODULE_PATHS`, `QUOIN_SEMANTIC_ROOT` |
| `agent-ix/quoin` | Settings and programs | `QUOIN_ORG`, `QUIRE_DRIVER_BIN`, `FILAMENT_ANALYZE_BIN`, `FSL_DRIVER_BIN`, `Z3_BIN`, `CVC5_BIN`, `QUOIN_SELFTEST_CACHE_DIR`, `VISUAL`, `EDITOR` |
| `agent-ix/quoin` | It starts `ix-flow` | Every variable of `agent-ix/flow` |
| `agent-ix/quoin` | `git` and network | `SSH_AUTH_SOCK`, `GIT_*`, `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lowercase forms |
| `agent-ix/quoin` | Build facts that `quoin observe` records | `CI`, `GITHUB_ACTIONS`, `GITHUB_JOB`, `RUNNER_ARCH`, `RUNNER_OS`, `CARGO_BUILD_RUSTC`, `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER`, `CARGO_BUILD_RUSTC_WRAPPER`, `CARGO_BUILD_RUSTDOC`, `CARGO_BUILD_RUSTDOCFLAGS`, `CARGO_BUILD_RUSTFLAGS`, `CARGO_ENCODED_RUSTDOCFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_INCREMENTAL`, `CARGO_PROFILE_DEV_DEBUG`, `CARGO_PROFILE_TEST_DEBUG`, `CARGO_TARGET_*`, `CLIPPY_CONF_DIR`, `RUSTC`, `RUSTC_BOOTSTRAP`, `RUSTC_WORKSPACE_WRAPPER`, `RUSTC_WRAPPER`, `RUSTDOC`, `RUSTDOCFLAGS`, `RUSTFLAGS`, `RUSTUP_TOOLCHAIN`, `RUST_TEST_NOCAPTURE` |

A name that ends in `*` matches by prefix. `ix-board` reads the relay settings
itself and starts `agent-msg`, `herdr`, `gh` and `ssh`, so its list covers what
those programs need.

A module receives its list when it has the listed identity and comes from the
`official` source, or from a local directory that the operator links or tests.
The same identity from another source receives none of it, because an operator
can register a source under any publisher name.

The build facts are listed by name, because a `CARGO_*` prefix would also pass
registry tokens. Token variables such as `GITHUB_TOKEN` are not in the lists of
`agent-ix/assurance`, `agent-ix/quire` and `agent-ix/quoin`: `gh` uses its own
stored login.

The `SIGSTORE_` names are also listed one by one, because the prefix would pass
the identity token `SIGSTORE_ID_TOKEN`. Without these settings, `gitsign` would
sign an approval with the public service although the person chose a private one.

The identity of a CI job, such as `ACTIONS_ID_TOKEN_REQUEST_TOKEN` and
`ACTIONS_ID_TOKEN_REQUEST_URL`, is withheld from `agent-ix/assurance`. Whoever
has it can sign as the job. A command that needs it refuses under `ix assurance`,
so a workflow starts `engineering-assurance` by name for it.

`ASSURANCE_PROTECTED_TOKENS` is no credential. It holds the terms that the
content-rights check refuses, and without it the check passes over them.

`IX_FLOW_BINARY` and `IX_FLOW_VERSION` are not in the list of `agent-ix/flow`. The
npm package of `ix-flow` sets them for its own program, and they would replace the
program or the version of the module.

The host passes on the value that it received. The values that it chooses are
`IX_HOME`, `IX_FILAMENT_MODULES_PATH` and `PATH` of `agent-ix/quire`, under the conditions of
[FR-187](../catalog/FR-187-starter-bundle.md#specification-modules).

The list belongs to the host's assignment. A manifest cannot extend it. The
list of a private module comes with its assignment under
[FR-200](./FR-200-reserve-tool-roots.md#assignments-from-a-private-source).

Each module release compares the variables that its program reads with the
host's list. A missing name is added here before that release is listed.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-201-AC-1 | Each listed module route receives its listed variables, including one name for each prefix, and every other module route receives none of them. | Test |
| FR-201-AC-2 | A module with another identity cannot obtain a listed variable by declaring it, linking a directory or reusing a root. A module with a listed identity from a source that is not first party receives none. | Test |
| FR-201-AC-3 | A privately assigned module receives the variables of its assignment and no variable listed only for another module. | Test |
| FR-201-AC-4 | For the listed module release, every variable read by its program is in the FR-049 allowlist, in the list above, or recorded with the release as a withheld credential, as set by the program for its own children, or as used by tests or services only. | Inspection |

## Dependencies

- [Host dispatch](../host/FR-049-host-dispatch-lifecycle.md)

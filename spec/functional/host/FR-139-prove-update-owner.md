---
id: FR-139
title: "Prove the update owner of the running binary"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Prove the update owner of the running binary

## Description

When an operation could update the Rust IX binary, the host shall classify the installation as a confirmed Cargo installation, a pinned Cargo installation or an unconfirmed installation from local evidence.

## Behavior

- The host shall confirm a Cargo installation only when every one of these facts holds:
  - The canonical running executable is `bin/ix` under Cargo's effective install root.
  - The `.crates.toml` receipt in that root names the `ix` executable in exactly one entry. The entry names the package `ix` and the Git source `https://github.com/agent-ix/ix-cli`.
  - The commit in the receipt equals the source revision built into the running binary.
- The host shall resolve the effective install root in Cargo's order: `CARGO_INSTALL_ROOT`, the nearest `install.root` in Cargo's configuration files, `CARGO_HOME`, then `.cargo` under the home directory. If a consulted configuration file is unreadable, malformed or uses `include`, then the host shall leave the installation unconfirmed.
- When the receipt's source carries a `rev`, `tag` or `branch` selector, the host shall classify the installation as pinned to that selector. The selector is the operator's pin.
- If any fact is missing or contradicts another, then the host shall leave the installation unconfirmed and report which fact failed.
- Classification reads local files only. It shall start no process, make no remote call and write nothing. A sibling npm `ix`, its files and its position on `PATH` supply no evidence.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-139-AC-1 | A binary at the effective root with a matching receipt is confirmed. Each of a standalone path, an npm-shaped path, a missing receipt, a malformed receipt, a foreign package, a foreign source and a different receipt commit is unconfirmed with its own reason. | Test |
| FR-139-AC-2 | `CARGO_INSTALL_ROOT` overrides `install.root`, which overrides `CARGO_HOME`. A binary in a root that Cargo would not install into is unconfirmed. A malformed configuration file and one with `include` are each unconfirmed. | Test |
| FR-139-AC-3 | Receipts with a `rev`, `tag` or `branch` selector classify as pinned and report the selector. | Test |

## Dependencies

- [Native candidates, update ownership and parity evidence](./FR-057-distribution-update-and-parity.md)
- [Update ownership decision](../../architecture/ADR-001-rust-ix-host.md#update-ownership)

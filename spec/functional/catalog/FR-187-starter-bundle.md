---
id: FR-187
title: "Set up the starter bundle with one approval"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-186"
    type: requires
---

# Set up the starter bundle with one approval

## Description

The host shall install the starter set through the ordinary bundle and module
install contracts.

## Behavior

`agent-ix/starter` is an ordinary bundle module in the official catalog. Its
manifest names the `flow`, `quire` and `quoin` modules at exact versions that
were tested together. The host has no starter-specific code path. The standard
download carries the bundle and module archives as the
[bundled catalog](./FR-186-official-catalog.md), so setup works offline. Setup is
`ix install agent-ix/starter`, with or without `--offline`. The
small download carries `ix` alone and `ix install agent-ix/starter` completes it.

Setup shows the install plan and asks once. For unattended machines the setting
`IX_APPROVED_RELEASE=<publisher>/<name>@<version>` names one exact release: an
install whose single requested root is exactly that module version is approved
without a prompt. The setting covers catalog releases only: `ix link` ignores it,
and so does a lock that contains linked content, because a directory can claim
any name and version. Any other value, version or root still prompts, and a
malformed value is refused.

The set updates and rolls back as one through its receipts.

A bundle stands for its exact set. When the operator removes a member, the plan
of `ix uninstall` therefore also lists and removes the bundle receipts that need
it. This applies to every module that contributes only bundles. The other members
stay active as separate modules, and each update moves them separately. The
removed module stays removed: no update adds it back while nothing installed
needs it. Installing the bundle again restores the set. If a module with other
contributions needs the member, then the removal is refused with
`dependency_in_use` as before.

When `quoin` or
`quire` is already on `PATH` outside `ix`, setup says so and leaves that
installation unchanged. Local commands, elements, config and secrets stay built
in.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-187-AC-1 | With bundled archives and no network, setup leaves `ix quoin --version`, `ix quire --version` and `ix flow --version` answering. | Test |
| FR-187-AC-2 | The unattended setting approves only the exact named release from a catalog; malformed values are refused. A linked directory with the same name and version still needs an approval. | Test |
| FR-187-AC-3 | One `ix uninstall` of a member removes it with the bundle and leaves the other members active. A later update does not restore it. Set update and rollback act on all members together. | Test |
| FR-187-AC-4 | A standalone `quoin` or `quire` is reported and left unchanged. | Test |

## Dependencies

- [FR-186](./FR-186-official-catalog.md) supplies the catalog that lists the bundle.

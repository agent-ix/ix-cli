---
id: FR-203
title: "Honor a withdrawn catalog release"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
---

# Honor a withdrawn catalog release

## Description

When a refreshed catalog marks a release withdrawn, the host shall stop
resolving it and shall tell the operator which installed modules it affects.

## Behavior

The index carries a `withdrawals` list.

| Field | Value |
|---|---|
| `module`, `version` | The qualified module and exact version |
| `digests` | The artifact digests of that release |
| `status` | `advisory`, `blocked` or `lifted` |
| `reason` | Text shown to the operator |
| `replacement` | Optional. A version of the same module that fixes the problem |
| `revision` | A positive integer, raised with every change to this withdrawal |

| Status | New install or rollback to it | Installed copy |
|---|---|---|
| `advisory` | refused | runs, with a notice |
| `blocked` | refused | command refused with a typed denial; other modules and built-ins keep working |
| `lifted` | allowed | runs without a notice |

The notice and the denial give the reason and the replacement version. Without a
replacement, or when the replacement is itself withdrawn, they say that no fixed
version is available.

### Whose withdrawal counts

A withdrawal applies only to a release from the source that publishes it. For an
installed copy, the source ID, module, version and digest in its receipt must
all match. A withdrawal in one catalog has no effect on a copy that came from
another catalog or from a linked directory. An index can withdraw only modules
of a publisher that it may list.

### What the host remembers

The host records each withdrawal for its source, with its revision. An index has
no date or sequence, so the rule uses only the record and the revision:

- A recorded withdrawal stays in force when a later index does not contain it.
- A higher revision replaces the record. A lower one is ignored.
- An equal revision with different content makes the index invalid, and the
  record stays.
- A mistaken withdrawal is lifted by publishing it with status `lifted` and a
  higher revision. Removing it from the index does not lift it.

An offline host applies its records. A project file or manifest cannot clear
one. Removing a source keeps the records that match an installed copy. Reusing
a source ID at a different location does not transfer those records.

The bundled catalog belongs to the official source. The host applies recorded
official withdrawals to its entries even when the network source is disabled.
An older bundled index cannot lower a revision or clear an installed block.

The host never uninstalls or replaces a module by itself.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-203-AC-1 | A withdrawn release is absent from resolution and refused by install, lock install and rollback. | Test |
| FR-203-AC-2 | An installed `advisory` release runs and reports the notice on stderr with unchanged stdout and exit status. The command of a `blocked` one exits Refused with zero spawns. | Test |
| FR-203-AC-3 | A recorded withdrawal applies offline, after a refresh whose index lacks it, and after one that carries a lower revision. | Test |
| FR-203-AC-4 | A `lifted` record with a higher revision makes the release installable and an installed copy run without a notice. | Test |
| FR-203-AC-5 | The notice and the denial name the replacement version. With no replacement, and with a withdrawn one, they say that no fixed version is available. | Test |
| FR-203-AC-6 | With the same module, version and digest installed from source A, a `blocked` withdrawal in source B leaves the copy running and installable from A. The same withdrawal in source A stops it. | Test |
| FR-203-AC-7 | An index that carries a recorded revision with different content is refused as invalid, and the record stays in force. | Test |
| FR-203-AC-8 | After its source is removed, a `blocked` installed copy is still refused. | Test |

## Dependencies

- [Catalog sources](./FR-072-catalog-sources.md)
- [Listing provenance](./FR-202-listing-provenance.md)

---
id: FR-203
title: "Honor a withdrawn catalog release"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
---

# Honor a withdrawn catalog release

## Description

When a refreshed catalog marks a release withdrawn, the host shall stop
resolving it and shall tell the operator which installed modules it affects.

## Behavior

A withdrawal names the module, version, artifact digests, a reason and a
severity of `advisory` or `blocked`. It stays in the index. An offline host
applies the withdrawals in its cached index. A project file or manifest cannot
clear one. Planned in AGE-2380.

| Severity | New install or rollback to it | Installed copy |
|---|---|---|
| `advisory` | refused | runs, with a notice that names the fixed version |
| `blocked` | refused | command refused with a typed denial; other modules and built-ins keep working |

The host never uninstalls or replaces a module by itself.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-203-AC-1 | A withdrawn release is absent from resolution and refused by install, lock install and rollback. | Test |
| FR-203-AC-2 | An installed `advisory` release runs and reports the notice on stderr with unchanged stdout and exit status. A `blocked` one starts no process. | Test |
| FR-203-AC-3 | The cached withdrawal applies offline, and an older index cannot remove a withdrawal the host has recorded. | Test |

## Dependencies

- [Catalog sources](./FR-072-catalog-sources.md)

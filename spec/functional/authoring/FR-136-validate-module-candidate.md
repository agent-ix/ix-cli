---
id: FR-136
title: "Validate a module candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-117"
    type: requires
---

# Validate a module candidate

## Description

When an author validates a module directory or package, IX shall apply the
static checks that an installation applies to the same content.

## Behavior

`ix module validate <path> [--platform <os/arch>] [--json]` accepts a module
directory or a package file. The default platform is the running one.

IX shall copy the content into private staging with the installer's
[path, file-kind and size rules](../modules/FR-061-verify-and-admit-module-candidates.md),
and shall inspect only that copy. The checks run in this order.

1. Materialization returns `artifact_unavailable`, `unsafe_artifact` or
   `artifact_limit_exceeded`.
2. The [module contract](ix://agent-ix/ix-module/FR-001) admits the manifest
   for the running host version, the selected platform, the host's protocol
   majors and its reserved command roots. A refusal returns
   `admission_rejected` with the contract's code as the reason.
3. Every declared entrypoint has an executable permission. Otherwise IX
   returns `entrypoint_not_executable` with the entrypoint as the subject.
4. The declared contributions convert to the
   [catalog's contribution declarations](../catalog/FR-084-catalog-release-metadata.md).
   A module without a contribution returns `catalog_index_invalid`.
5. A [deployment definition](../modules/FR-190-module-deployment-definitions.md)
   is valid for the manifest.

A module directory that contains `.git` at its root returns
`version_control_present`, because every file in the directory becomes part of
the package.

Validation reads no installation scope. Ownership of a command root or a
storage namespace by another installed module is checked at installation. No
check starts a process, contacts a source or writes outside staging.

The report names the module, version, platform, selected protocol major and
contributions.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-136-AC-1 | A module directory and its package give the same report with zero child starts and no change to the directory or the configuration root. | Test |
| FR-136-AC-2 | A missing path, a truncated archive, and packages with a symlink, an escaping path or a duplicate member return their documented artifact codes. | Test |
| FR-136-AC-3 | A missing or malformed manifest, a reserved command root, an unsupported platform or host version, and a missing entrypoint each return `admission_rejected` with the contract's reason. | Test |
| FR-136-AC-4 | An entrypoint without an executable permission returns `entrypoint_not_executable`, a manifest without contributions returns `catalog_index_invalid`, and a directory with a root `.git` returns `version_control_present`. | Test |

## Dependencies

- [Canonical module contract](ix://agent-ix/ix-module/FR-001)
- [Contribution comparison at installation](../modules/FR-117-admit-locked-contributions.md)

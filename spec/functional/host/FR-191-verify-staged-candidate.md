---
id: FR-191
title: "Verify a staged candidate by clean installation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-190"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-192"
    type: requires
---

# Verify a staged candidate by clean installation

## Description

When the release owner verifies a staged candidate, the candidate tool shall install both packages into empty disposable prefixes and write a verification report only when every check passes.

## Behavior

- When verification starts, the tool shall compare every artifact with its recorded digest and refuse a mismatch.
- The tool shall extract the native archive into an empty directory and install the npm package offline into its own empty prefix without running scripts. It shall not use the operator's npm configuration or global prefix.
- Both installed binaries shall have the recorded binary digest and report the recorded version and a clean source at the recorded revision.
- The tool shall record the base command inventory of each installed binary. Each route of the optional login and flow modules shall be absent and report its activation command.
- The tool shall then install both modules from packages built from the given executables into a disposable state root and record the activated inventory, which adds exactly the routes their manifests declare.
- The tool shall commit a configuration edit and a trust revocation with the candidate, [restore](./FR-192-restore-supported-previous-binary.md) the previous binary, and compare the configuration value, module listing, authority listing and refused route that the previous binary reads with what the candidate read.
- The tool shall make a second state unreadable to the previous binary, with the owner-only mode that the host requires, and confirm that the restore is refused for the unknown field with the installed candidate and that state unchanged.
- When a legacy executable is named, the tool shall confirm that its bytes are unchanged.
- The report `verification.json` shall hold each inventory and digest. A failed check shall leave no report.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-191-AC-1 | A staged candidate installs from both packages, and the report records equal digests, versions and base inventories without the optional routes. | Test |
| FR-191-AC-2 | The activated inventory is the base inventory plus `login`, `logout`, `whoami` and `flow`. | Test |
| FR-191-AC-3 | The previous binary reads the edited setting, the receipts and the revocation, and the unreadable state refuses the restore without changing anything. A previous binary that accepts the unknown field fails the verification. | Test |
| FR-191-AC-4 | A changed native archive and a changed npm package are each refused before installation and leave no report. | Test |

## Dependencies

- [Candidate packaging](./FR-190-package-native-candidate.md)
- [Optional modules](../optional/index.md)

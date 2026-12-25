---
id: FR-102
title: "Issue an owner-only target-bound operator kubeconfig"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-044"
    type: requires
  - target: "ix://agent-ix/identity/FR-035"
    type: requires
---
# FR-102: Issue an owner-only target-bound operator kubeconfig

## Description

When `ix local auth kubeconfig issue` succeeds, the Rust host SHALL atomically publish a single-context operator kubeconfig for the verified cluster with mode `0600`.

## Behavior

Preserve `--output/-o`, `--context-name` (default `ix-local`) and `--force`. Inspect the destination and validate options before reading the credential. The selected principal needs read permission on `system/ix-cli-admin-token`. Validate the Secret type, binding to `system/ix-cli-admin` and decoded nonempty token. Reuse the verified cluster server and CA. Include only the operator principal in the emitted file. Describe the file destination and next use without printing its credentials.

Create an owner-only temporary file in the destination directory, write and synchronize it, and commit it atomically. Refuse an existing destination without force even when it appears after initial validation. With force, replace only the named admissible destination without following a final symlink. Missing authority, missing or malformed Secret and a failed write leave any previous file intact before commit. An uncertain final durability result identifies the destination and actual observed state.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-102-AC-1 | Issuance creates one context from the selected server and CA, names the context correctly, and writes only the scoped principal with mode `0600`. A fixture Kubernetes API authenticates the issued credential as `system:serviceaccount:system:ix-cli-admin`. | Test |
| FR-102-AC-2 | A malformed, absent or denied Secret produces no file. A path already present, created concurrently without force, or a symlink target cannot be overwritten or followed. Force can atomically replace the admissible existing file. | Test |
| FR-102-AC-3 | Fault injection before publication preserves the old file or leaves a new destination absent. Captured output, diagnostics, process arguments and environment contain zero decoded token bytes. The route makes no identity-service calls. | Test |

## Dependencies

- [Operator kubeconfig issue](./FR-044-auth-kubeconfig-issue.md) defines the artifact and credential custody contract.
- [Operation authority](./FR-095-bind-local-identity-authority.md) supplies the bound context for the Secret read.

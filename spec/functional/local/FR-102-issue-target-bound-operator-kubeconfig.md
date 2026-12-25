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

Preserve `--output/-o`, `--context-name` (default `ix-local`) and `--force`. Inspect the destination and validate options before reading the credential. The selected principal needs read permission on `system/ix-cli-admin-token`. Validate the Secret type, binding to `system/ix-cli-admin` and decoded nonempty token.

To construct a `VerifiedOperatorToken`, authenticate to the verified Kubernetes endpoint using only the candidate bearer. Submit a non-persisting `authentication.k8s.io/v1` SelfSubjectReview and require the exact returned username `system:serviceaccount:system:ix-cli-admin`. Pin the transport to the bound endpoint and CA, with no redirects, proxy or caller credential fallback. If the review fails, cannot be performed, returns malformed data or identifies a different principal, then the controller SHALL refuse before file publication. [FR-150](./FR-150-verify-operator-kubernetes-profile.md) then verifies the principal's exact profile. Reuse the verified server and CA in the file and report its destination without credentials.

Create an owner-only temporary file in the destination directory, write and synchronize it, and commit it atomically. Refuse an existing destination without force even when it appears after initial validation. With force, replace only the named admissible destination without following a final symlink. Missing authority, missing or malformed Secret and a failed write leave any previous file intact before commit. An uncertain final durability result identifies the destination and actual observed state.

The profile check is not built yet. Until it is, the Rust route publishes after the SelfSubjectReview alone. [AGE-2369](https://linear.app/agent-ix/issue/AGE-2369) owns the check through [FR-150](./FR-150-verify-operator-kubernetes-profile.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-102-AC-1 | Before publication, the bound fixture API receives a SelfSubjectReview authenticated solely by the candidate bearer and returns the exact operator username. Issuance then creates one named context with the selected server, CA and verified operator credential at mode `0600`. | Test |
| FR-102-AC-2 | A malformed, absent or denied Secret produces no file. A path already present, created concurrently without force, or a symlink target cannot be overwritten or followed. Force can atomically replace the admissible existing file. | Test |
| FR-102-AC-3 | Fault injection before publication preserves the old file or leaves a new destination absent. Captured output, diagnostics, process arguments and environment contain zero decoded token bytes. The route makes no identity-service calls. | Test |
| FR-102-AC-4 | An invalid token or a foreign principal in a correctly labeled Secret fails verification. A denied, unavailable or malformed SelfSubjectReview also fails. Each case leaves a new destination absent or an existing destination intact, even with force. | Test |

## Dependencies

- [Operator kubeconfig issue](./FR-044-auth-kubeconfig-issue.md) defines the artifact and credential custody contract.
- [Operation authority](./FR-095-bind-local-identity-authority.md) supplies the bound context for the Secret read.

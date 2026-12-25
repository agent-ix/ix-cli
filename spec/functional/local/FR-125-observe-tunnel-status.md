---
id: FR-125
title: "Observe cloudflared status and effective tunnel hosts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
---
# FR-125: Observe cloudflared status and effective tunnel hosts

## Description

When `ix tunnel status` is invoked, the controller SHALL report observed cloudflared workload and tunnel routing state from the verified target.

## Behavior

Report confirmed release presence separately from observed deployment readiness, progressing, absent and unavailable. Match readiness to the selected deployment generation. Derive observed tunnel hosts from release-owned Ingress and verified intent or known legacy observation. Include admitted explicit hostname overrides outside the default suffix. Host suffix alone does not establish managed exposure. Report pending operations and unresolved legacy claims separately from observed served hosts. Use bounded read-only observations and keep permission or decode errors distinct from absence.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-125-AC-1 | A Helm release with no ready pod reports installed but not ready. `Running` without workload readiness also reports not ready. | Test |
| FR-125-AC-2 | Observed routing includes an explicit hostname and excludes an unrelated Ingress with the same suffix. Legacy unresolved state is distinguishable from an observed host. | Test |
| FR-125-AC-3 | An API denial or malformed response produces an observation failure with zero mutations. No status path reads credential values. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.

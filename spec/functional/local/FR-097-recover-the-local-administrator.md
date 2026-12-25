---
id: FR-097
title: "Recover the local administrator through explicit pod execution"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/identity/FR-020"
    type: requires
  - target: "ix://agent-ix/auth/ADR-004"
    type: requires
---
# FR-097: Recover the local administrator through explicit pod execution

## Description

When an operator invokes `ix local auth reset-admin` or `ix local admin-reset`, the Rust host SHALL use the same explicit recovery operation against `auth/identity`.

## Behavior

The recovery authority covers both in-pod `identity.cli reset-admin` and publication to `system/admin-bootstrap`. Use the same typed Secret writer as bootstrap. Select the upstream selector for the supplied `--user` email or username. When no selector is supplied, use identity's default administrator selection. The configured internal domain supplies the intended administrator address for the existing `--new-email` behavior. A definitive no-administrator result may seed on the unqualified recovery route. A missing or non-admin named target leaves all administrators unchanged.

Creation and reset of an administrator SHALL occur only through the installed in-pod management CLI. A definitive ambiguous result shows the safe `--user` guidance. Denial, database failure, malformed output, interruption and uncertain execution are distinct from no administrator. If the result could have committed and publication cannot be confirmed, then the host SHALL report incomplete recovery and require explicit operator action.

Before invoking seed or reset, admit a usable HTTPS login URL from the selected identity deployment's declared public origin. Missing, ambiguous or HTTP-only configuration refuses before exec. The admitted URL is used both for protected Secret publication and for the final result. The in-pod result's URL is advisory because older identity versions may return HTTP even after committing. It cannot replace the preflight URL or invalidate an otherwise valid committed credential.

The identity container is the single container in the selected deployment whose `envFrom` declares both `identity-config` and `identity-secrets`. The declared public origin and the in-pod command belong to that container. Its name comes from the observed deployment, not from the host: the released chart names it `fastapi`. Seed and reset SHALL name the observed container explicitly on exec, so a default-container annotation or container order cannot select another one. If no container or more than one declares both sources, then the host SHALL refuse before exec.

An explicit `env` value on that container overrides its `envFrom` sources. Kubernetes expands `$(VAR)` references in such a value at container start, so the host SHALL refuse a value containing `$(` before exec. Without an explicit value, the origin comes from an unprefixed `identity-config` reference, and Kubernetes lets a later `envFrom` source override an earlier one. If a later source could supply `IDENTITY_PUBLIC_BASE_URL` under its prefix, then the host SHALL refuse before exec. The one exception is the chart's `identity-secrets` Secret, admitted after its observed keys show that it does not supply the setting. Reading that Secret requires the matching get right, and a denied or malformed read refuses before exec.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-097-AC-1 | Both spellings and both supplied selector forms call the same exec-only recovery and Secret publication operation against the verified cluster. | Test |
| FR-097-AC-2 | An unqualified definitive no-admin response invokes seed once. Named target not found, ambiguity, under-scoped access, database failure and malformed output produce zero seed calls and Secret writes. | Test |
| FR-097-AC-3 | Losing the reply or failing Secret publication after recovery reports the affected stage and issues no second reset. No HTTP, ingress, port forward or services proxy can reach administrator creation or reset. | Test |
| FR-097-AC-4 | The released chart's HTTP-only default refuses before seed or reset. With an admitted HTTPS origin, a committed response containing the legacy HTTP URL still publishes and reports the protected credential with only the preflight HTTPS URL. | Test |
| FR-097-AC-5 | With a sidecar listed first and annotated as the default container, seed and reset exec into the released chart's `fastapi` container, whose configuration was admitted. No container or two containers declaring both settings sources refuse with zero exec. | Test |
| FR-097-AC-6 | A later `envFrom` source that could override the public origin, or an explicit value containing `$(`, refuses seed and reset with zero exec and zero Secret writes, including an `identity-secrets` Secret that holds the setting. The released chart's `fastapi` container with `identity-config` then `identity-secrets` is admitted when the Secret lacks it. | Test |

## Dependencies

- [Operation authority](./FR-095-bind-local-identity-authority.md) distinguishes recovery credentials from the issued operator profile.
- [Namespace and bootstrap Secret contract](./auth.md) supplies the shared publication target and record.

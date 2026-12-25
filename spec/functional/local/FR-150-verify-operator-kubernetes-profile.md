---
id: FR-150
title: "Verify the scoped operator Kubernetes profile"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-102"
    type: requires
  - target: "ix://agent-ix/identity/FR-034"
    type: requires
---
# FR-150: Verify the scoped operator Kubernetes profile

## Description

When issuing an operator kubeconfig, the Rust host SHALL verify that the candidate principal holds exactly the scoped operator profile before publication.

## Behavior

The operator principal is `system:serviceaccount:system:ix-cli-admin`. Its profile is this closed set of rules:

| Namespace | Resource | Resource name | Verbs |
|---|---|---|---|
| `system` | `serviceaccounts/token` | `ix-cli-admin` | `create` |
| `auth` | `services/proxy` | `http:auth-service:80` | `create` |
| `auth` | `services/proxy` | `http:identity:80` | `get`, `create`, `patch`, `delete` |

Every rule names its resource exactly, because RBAC treats `*` inside a resource name as a literal character. The review APIs and discovery paths that Kubernetes grants to every authenticated ServiceAccount are outside the comparison.

When [FR-102](./FR-102-issue-target-bound-operator-kubeconfig.md) has verified the candidate bearer, the host SHALL submit a SelfSubjectRulesReview with that same bearer for every namespace in the cluster. The elevated context supplies the namespace list. If the list or a review is denied, malformed or marked incomplete, then the host SHALL refuse before file publication. If a table rule is missing, then the host SHALL report an incompatible identity chart, whether or not other rules are present. If the table is complete and any additional rule is present in any namespace, then the host SHALL report an over-broad operator principal. An additional rule includes a wildcard verb, API group, resource or an unnamed resource, and any pod exec, pod port-forward, pod proxy or Secret right.

Routine account, membership, invitation and password routes require the selected principal to be the operator principal. The host SHALL confirm this with a SelfSubjectReview before any provider request. A different principal, including a cluster administrator, receives a typed refusal that names `ix local auth kubeconfig issue`. The host makes no request on behalf of another principal.

Administrator seed, administrator recovery, kubeconfig issuance and identity settings run under a separately selected elevated context. If the selected principal is the operator principal, then the host SHALL refuse these routes before any provider call, even when Kubernetes would allow the request.

The check describes the cluster at issuance. It does not detect rights that an administrator grants later.

[AGE-2369](https://linear.app/agent-ix/issue/AGE-2369) owns this requirement and stays open until every criterion holds in the native route. Once the check is built, issuance refuses every chart that does not carry this exact profile.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-150-AC-1 | A fixture API returns exactly the profile rules in `system` and `auth` and no rule elsewhere. Kubeconfig issuance then publishes the file. There is one review per listed namespace, and all carry only the candidate bearer. | Test |
| FR-150-AC-2 | Removing any one profile rule, or replacing an exact name with a pattern, reports an incompatible chart, also when an extra rule is present. A new destination stays absent and an existing file is unchanged, even with force. | Test |
| FR-150-AC-3 | Adding `pods/exec`, `pods/portforward`, a Secret read, an unnamed `services/proxy` rule or a `*` verb, group or resource reports an over-broad principal and publishes nothing. A Secret read or pod exec right bound only in `platform`, or only in a namespace outside the contract, gives the same result. | Test |
| FR-150-AC-4 | A denied namespace list publishes nothing. A denied, malformed or incomplete rules review in any namespace does the same. | Test |
| FR-150-AC-5 | A cluster administrator that selects a routine route is refused with zero TokenRequests, exchanges and identity requests. The message names the issuance command. | Test |
| FR-150-AC-6 | A fixture grants the operator principal pod exec by mistake. Seed, reset, settings and issuance under that principal are refused with zero exec calls and zero writes. The same routes proceed under the elevated fixture context. | Test |

## Dependencies

- [Operation authority](./FR-095-bind-local-identity-authority.md) distinguishes routine and elevated capabilities.
- [Kubeconfig issuance](./FR-102-issue-target-bound-operator-kubeconfig.md) verifies the candidate bearer and publishes the file.
- [Administrator recovery](./FR-097-recover-the-local-administrator.md) defines the elevated recovery route.
- [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md) records why the profile excludes pod exec.

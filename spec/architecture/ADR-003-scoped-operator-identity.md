---
type: ADR
id: ADR-003
title: "Scoped operator identity for local identity administration"
status: proposed
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-001"
    type: "relates_to"
---

# ADR-003: Scoped operator identity for local identity administration

## Status

Proposed, 2026-12-25. [AGE-2369](https://linear.app/agent-ix/issue/AGE-2369) owns this decision.

## Context

[FR-095](../functional/local/FR-095-bind-local-identity-authority.md) requires a provider that binds each account and membership operation to one cluster, subject, operation and tenant. The Rust host refuses these routes until such a provider exists. The table records what the inspected revisions offer. It is source evidence from Git tags and `main`. Publication of the matching OCI charts was not checked.

| Revision | What it supplies | Scoped routes |
|---|---|---|
| `auth` v0.7.3 (`8869858`) through v0.8.3 (`672c0fd`), and `main` (`b841776`) | Every lock selects identity 0.10.2 and auth-service 0.9.3. Identity 0.10.2 has the administrator CLI, invite, uninvite and reset. It has no operator role, headless acceptance, lookup or membership routes. | Refused |
| `identity` v0.11.3 (`c968b55`) through v0.11.9 (`2890ae0`) | Adds the operator ServiceAccount, acceptance, lookup and membership routes. These releases rely on pod exec as the caller check and define no operator scope or tenant contract. No `auth` release locks them. | Refused |
| `identity` `main` (`4dd8f24`), untagged | Account and membership-write handlers require an exact scope. They do not yet bind an account to the caller's tenant. | Refused |
| `auth-service` v0.11.7 (`e7dced6`) and `main` (`1e511a5`) | The password, client and machine grants issue no `identity:internal:*` scope. The machine grant's `*` claim fails exact scope matching and would be excluded in any case. | Refused |
| First `auth` release that locks identity and auth-service releases reporting `ix-operator/1` | The contract in [FR-151](../functional/local/FR-151-exchange-scoped-operator-grant.md) and [FR-152](../functional/local/FR-152-admit-scoped-identity-provider.md) | Admitted |

Three Kubernetes facts constrain the transport:

- RBAC matches `resourceNames` literally. The chart's `identity-*` entry therefore matches no generated pod name. An exec or port-forward grant that works must cover every pod in the namespace.
- Pod exec into identity reaches its administrator recovery CLI. It cannot separate routine work from recovery.
- The API server removes the `Authorization` header after it authenticates a request. A service bearer sent in that header never reaches a proxied Service. [API server source](https://github.com/kubernetes/apiserver/blob/v0.34.0/pkg/endpoints/filters/authentication.go#L88-L89)

## Decision

**Issuer.** auth-service exchanges a short-lived Kubernetes ServiceAccount token for one operation-scoped, tenant-bound token. It remains the only issuer identity trusts.

**Transport.** Routine routes use the Kubernetes Service proxy at the verified API endpoint. RBAC names the two Services exactly. The service token travels in a dedicated request header. This keeps the existing rule that non-administrator routes are gated by kubeconfig and stay off public ingress. [Command suite contract](../functional/local/auth.md)

**Separation.** The routine operator principal holds no pod exec, port-forward, Secret read or configuration right. Administrator seed and recovery, kubeconfig issuance and settings each need a separately selected elevated context. [FR-150](../functional/local/FR-150-verify-operator-kubernetes-profile.md)

**Compatibility.** The host admits a provider by its reported contract version. It does not infer capability from a chart version.

## Consequences

The identity, auth-service and auth repositories must implement and release their halves before a live scoped route works. Until then the Rust host keeps its typed refusal. Its fixture tests can proceed against the contract.

The operator kubeconfig stops being sufficient for `reset-admin`. This tightens the operator lifecycle in the auth repository, which currently lists that command under the scoped credential.

The Service proxy leg from the API server to the pod is plain HTTP inside the cluster. This is accepted for a local cluster. A remote or multi-tenant cluster needs an HTTPS Service target and a new contract version.

`ix local auth config email test` has no identity endpoint in any inspected revision. Contract version 1 leaves it as a typed refusal.

## Alternatives Considered

- **Pod exec with a wrapper script.** The npm baseline uses it. It grants recovery authority to every routine caller, and RBAC cannot narrow it to identity pods.
- **Port forward to the identity pod.** It avoids the recovery CLI, but the same RBAC limit opens every pod in the namespace.
- **Public ingress.** It accepts a normal bearer header. It also exposes account administration wherever the hostname is exposed, including a Cloudflare tunnel.
- **Identity verifies the Kubernetes token itself.** It removes one exchange. It adds a second trust root and a second scope mapping beside auth-service.
- **The auth-service machine grant or a stored OAuth client.** The first carries wildcard authority. The second is a standing credential that needs its own provisioning and custody.

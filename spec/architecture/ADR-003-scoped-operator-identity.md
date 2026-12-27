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

[FR-095](../functional/local/FR-095-bind-local-identity-authority.md) requires a provider that binds each account and membership operation to one cluster, subject, operation and tenant. The Rust host refuses these routes until such a provider exists. No inspected release reports `ix-operator/1`.

Three Kubernetes facts constrain the transport:

- RBAC matches `resourceNames` literally, and generated pod names change. An exec or port-forward grant must therefore cover every pod in the namespace.
- Pod exec into identity reaches its administrator recovery CLI. It cannot separate routine work from recovery.
- The API server removes the `Authorization` header after it authenticates a request. A service bearer sent in that header never reaches a proxied Service. [API server source](https://github.com/kubernetes/apiserver/blob/v0.34.0/pkg/endpoints/filters/authentication.go#L88-L89)

## Decision

**Issuer.** auth-service exchanges a short-lived Kubernetes ServiceAccount token for one operation-scoped, tenant-bound token. It remains the only issuer identity trusts.

**Transport.** Routine routes use the Kubernetes Service proxy at the verified API endpoint. RBAC names the two Services exactly. The service token travels in a dedicated request header. This keeps the existing rule that non-administrator routes are gated by kubeconfig and stay off public ingress. [Command suite contract](../functional/local/auth.md)

**Separation.** The routine operator principal holds no pod exec, port-forward, Secret read or configuration right. Administrator seed and recovery, kubeconfig issuance and settings each need a separately selected elevated context. [FR-150](../functional/local/FR-150-verify-operator-kubernetes-profile.md)

**Compatibility.** The host admits a provider by its reported contract version. It does not infer capability from a chart version. The deployer admits the chart by the same principle: it compares the rendered operator objects with one closed set and refuses every other access object. [FR-215](../functional/local/FR-215-admit-scoped-operator-chart-objects.md)

## Consequences

The identity, auth-service and auth repositories must implement and release their halves before a live scoped route works. Until then the Rust host ends these routes in a typed refusal. The host half is built against the contract and tested with fixtures.

The host checks the exact profile, so `ix local auth kubeconfig issue` refuses every chart that does not carry it. That includes every chart published before the contract. Issuance works again with the first compatible `auth` release.

The operator kubeconfig stops being sufficient for `reset-admin`. Recovery uses the elevated context instead.

The Service proxy leg from the API server to the pod is plain HTTP inside the cluster. This is accepted for a local cluster. A remote or multi-tenant cluster needs an HTTPS Service target and a new contract version.

Contract version 1 has no operation for `ix local auth config email test`. That route stays outside the routine operator surface. The host validates the recipient, requires the selected elevated Kubernetes principal, confirms the Deployment has observed its current generation, matches one ready pod to the current Deployment revision and its single settings container, then opens a one-shot port-forward bound to `127.0.0.1`. A Rust HTTP client sends one JSON POST to the specified pod-local email-test path with ambient proxy use and redirects disabled. Cancellation closes the local request and stops/reaps the port-forward before returning. It does not add an operator grant, service token or public route. The path is an integration and fixture contract until a backend release supplies the endpoint. A future least-privilege path can replace this elevated operation only with a separately reviewed contract.

## Alternatives Considered

- **Pod exec with a wrapper script.** The npm baseline uses it. It grants recovery authority to every routine caller, and RBAC cannot narrow it to identity pods.
- **Port forward to the identity pod.** It avoids the recovery CLI, but the same RBAC limit opens every pod in the namespace.
- **Public ingress.** It accepts a normal bearer header. It also exposes account administration wherever the hostname is exposed, including a Cloudflare tunnel.
- **Identity verifies the Kubernetes token itself.** It removes one exchange. It adds a second trust root and a second scope mapping beside auth-service.
- **A machine grant or a stored OAuth client.** Neither is bound to one operation and tenant. A stored client is also a standing credential that needs its own provisioning and custody.

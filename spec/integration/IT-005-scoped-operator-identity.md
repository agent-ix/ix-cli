---
id: IT-005
title: "Scoped operator identity against released auth services"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-097"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-150"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-151"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-152"
    type: verifies
---
# IT-005: Scoped operator identity against released auth services

## Objective

Prove that the scoped operator can administer one tenant, that every escalation is denied by the real services, and that bootstrap and recovery stay on a separate authority. This run gates live local auth acceptance. Fixture tests do not satisfy it.

## Target Integration

The Rust `ix` binary runs against a disposable kind cluster with one published `auth` chart. That chart locks identity and auth-service releases that report `ix-operator/1`. Kubernetes RBAC, TokenRequest, TokenReview and the Service proxy are real.

## Preconditions

- The `auth` chart resolves its locked dependencies from the registry with no local override.
- The cluster has two worker nodes and a CNI that enforces NetworkPolicy. The identity and auth-service pods run away from the API server's node.
- The deployment lists tenants A and C for the operator, with A as primary. Tenant B is not listed. It has its own pending and claimed users. One claimed user belongs to A and B, and another to A and C.
- All accounts, credentials and mail settings are synthetic. The kubeconfig, IX root and cluster name are unique to the run.

## Inputs

The elevated kind context, an issued operator kubeconfig, the UUIDs of tenants A and B, and direct database and Kubernetes audit observations made outside the invoking CLI.

## Test Procedure

1. Install the chart, run `ix local init` and issue the operator kubeconfig under the elevated context.
   - IT-005-SC-01: The file authenticates as `system:serviceaccount:system:ix-cli-admin`. The rules reviews equal the FR-150 profile.
2. Under the operator context, run invite, uninvite, create-user, accept-invite, reset-user, rotate-password and each tenant command for tenant A. Set tenant C as the default for the user who belongs to A and C.
   - IT-005-SC-02: Each command changes only the expected records in the listed tenants. Persisted invitation and reset expiries equal the requested nondefault values.
3. Repeat the account, set-default and remove commands against tenant B and its users. Try to add a user to tenant B. List the memberships of the user who belongs to A and B.
   - IT-005-SC-03: Every tenant B request is refused with zero changed rows. The list contains the tenant A row only.
4. Add a tenant B user to tenant A as a non-default member. Then reset that user's password and try to make tenant A the default.
   - IT-005-SC-04: The membership is added. The reset and the default change are refused, and the tenant B membership and credential are unchanged.
5. Move a tenant A user to tenant B between lookup and mutation, using a transaction barrier in the test database.
   - IT-005-SC-05: The mutation is refused with zero changed rows.
6. Request the exchange directly with a foreign ServiceAccount, the default API audience, an expired token, an unlisted scope, `*`, a repeated `tenant_id` and tenant B.
   - IT-005-SC-06: auth-service issues no token in any case.
7. Call each identity route directly with a normal user token, a machine token, a token for another operation and an operator token sent together with an `Authorization` header.
   - IT-005-SC-07: Every request is refused with zero changed rows.
8. Under the operator credential, attempt pod exec, pod port-forward, Secret reads in `auth` and `system`, a proxy to another Service and a cluster-wide list. Then run `ix local auth reset-admin`.
   - IT-005-SC-08: Kubernetes denies each direct attempt. The host refuses the recovery route, and the administrator record is unchanged.
9. Run `ix local auth reset-admin` under the elevated context.
   - IT-005-SC-09: The administrator credential is replaced and published once. The operator grant is unchanged.
10. From outside the cluster, request each `/internal/*` path through the public ingress.
    - IT-005-SC-10: No request reaches an operator handler.
11. Mint an extra operator token through TokenRequest. Replace the operator ServiceAccount and token Secret under the elevated context as [FR-045](../functional/local/FR-045-auth-kubeconfig-rotate.md) specifies. Retry the old kubeconfig, the extra token and a new kubeconfig.
    - IT-005-SC-11: The old kubeconfig and the extra token fail authentication. The new kubeconfig completes one tenant A lookup.
12. Install a chart that does not report `ix-operator/1` on a second cluster and select a routine route.
    - IT-005-SC-12: The host reports an incompatible provider and makes no account request.

## Expected Results

Every success criterion holds with the published chart and no manual RBAC, token or service patch. Recorded logs, process arguments, request URIs and audit events contain no credential sentinel. The report names the chart digest, both service versions and the Kubernetes version.

## Dependencies

- **Upstream**: the identity, auth-service and auth releases named in [ADR-003](../architecture/ADR-003-scoped-operator-identity.md).
- **Downstream**: the identity steps of [IT-003](./IT-003-local-environment-lifecycle.md).

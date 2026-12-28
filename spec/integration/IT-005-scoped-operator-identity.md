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
- The deployment lists tenants A and C for the operator, with A as primary. Tenant B is not listed. It has its own pending, claimed and suspended users. One claimed user belongs to A and B, and another to A and C.
- All accounts, credentials and mail settings are synthetic. The kubeconfig, IX root and cluster name are unique to the run.

## Inputs

The elevated kind context, an issued operator kubeconfig, the UUIDs of tenants A and B, and direct database and Kubernetes audit observations made outside the invoking CLI.

## Test Procedure

1. Install the chart with the operator profile enabled for tenants A and C, with the values that the chart's [operator guide](https://github.com/agent-ix/auth/blob/main/docs/operator-lifecycle.md#chart-settings) names. Run `ix local init` and issue the operator kubeconfig under the elevated context. Then run `ix local auth config registration set invite_only`, because the chart refuses invitations by default.
   - IT-005-SC-01: The file authenticates as `system:serviceaccount:system:ix-cli-admin`. The rules reviews over every namespace equal the FR-150 profile.
2. Bind a Secret read to the operator in `platform` only and issue again to a new path. Remove the binding afterwards.
   - IT-005-SC-02: Issuance reports an over-broad principal and publishes no file.
3. Under the operator context, run invite, uninvite, create-user, accept-invite, reset-user, rotate-password and each tenant command for tenant A. Set tenant C as the default for the user who belongs to A and C.
   - IT-005-SC-03: Each command changes only the expected records in the listed tenants. Persisted invitation and reset expiries equal the requested nondefault values.
4. Repeat the account, set-default and remove commands against tenant B and its users. Try to add a user to tenant B. List the memberships of the user who belongs to A and B.
   - IT-005-SC-04: Every tenant B request is refused with zero changed rows. The list contains the tenant A row only.
5. Try to add to tenant A, without `--is-default`, a user whose only default membership is in tenant B and is suspended. Then add three tenant B users to tenant A as non-default members: one active, one with a suspended account and one with a pending invitation. Each of the three has an active default membership in tenant B. After the additions, suspend the tenant B membership of the suspended user as well. Set the membership suspensions in the database, because identity refuses to suspend an active default membership. For each of the three, attempt a reset, an uninvite, an invitation refresh and a change of default to tenant A.
   - IT-005-SC-05: The first addition is refused with HTTP 409 `would_violate_default_invariant` and zero changed rows. The three other memberships are added. Every later request is refused, and the tenant B memberships, invitations and credentials are unchanged. After both the account suspension and the tenant B membership suspension are lifted, only the original password opens that account.
6. Target the administrator account with every account and membership command under the operator context.
   - IT-005-SC-06: Every request is refused with zero changed rows.
7. Send an invite with `only_if_absent` for a pending account and for a claimed account. Then use a transaction barrier to create an account between the lookup and the invite of create-user.
   - IT-005-SC-07: Each invite is refused, and the existing account and invitation are unchanged.
8. Use a transaction barrier to move a tenant A user to tenant B between lookup and mutation. Use another to disable the reset policy between the grant reply and the reset commit.
   - IT-005-SC-08: Both mutations are refused with zero changed rows.
9. Request the exchange directly with a foreign ServiceAccount, the default API audience, an expired token, an unlisted scope, `*`, a repeated `tenant_id` and tenant B.
   - IT-005-SC-09: auth-service issues no token in any case.
10. Deploy auth-service with a wildcard subject, then a wildcard scope, then a wildcard tenant in the operator grant configuration. Request an exchange after each. Restore the original values afterwards.
    - IT-005-SC-10: auth-service reports an invalid grant configuration and issues no operator token in any case.
11. Call each identity route directly with a normal user token, a machine token and an operator token sent together with an `Authorization` header. Call the reset route with an uninvite token, and each other route with a reset token.
    - IT-005-SC-11: Every request is refused with zero changed rows.
12. Under the operator credential, attempt pod exec, pod port-forward, Secret reads in `auth` and `system`, a proxy to another Service and a cluster-wide list. Then run `ix local auth reset-admin`.
    - IT-005-SC-12: Kubernetes denies each direct attempt. The host refuses the recovery route, and the administrator record is unchanged.
13. Run `ix local auth reset-admin` under the elevated context.
    - IT-005-SC-13: The administrator credential is replaced and published once. The operator grant is unchanged.
14. From outside the cluster, send a valid operator token in the operator header through the public ingress. Try every operator path in FR-152, the grant and contract endpoints, and the public membership endpoints.
    - IT-005-SC-14: No request reaches an operator handler. No public handler accepts the token.
15. Mint an extra operator token through TokenRequest. Replace the operator ServiceAccount and token Secret under the elevated context as [FR-045](../functional/local/FR-045-auth-kubeconfig-rotate.md) specifies. Retry the old kubeconfig, the extra token and a new kubeconfig.
    - IT-005-SC-15: The old kubeconfig and the extra token fail authentication. The new kubeconfig completes one tenant A lookup.
16. Install the last `auth` chart published before the contract on a second cluster. Run `ix local auth kubeconfig issue` under its elevated context.
    - IT-005-SC-16: Issuance reports the missing operator token Secret under FR-102 and publishes no file. Identity and auth-service receive no request.

## Expected Results

Every success criterion holds with the published chart. The only manual RBAC change is the negative binding in step 2, and the only altered settings are the operator profile and the registration mode in step 1, the reset policy in step 8 and the grant values in step 10. Recorded logs, process arguments, request URIs and audit events contain no credential sentinel. The report names the chart digest, both service versions and the Kubernetes version.

## Dependencies

- **Upstream**: the first identity, auth-service and auth releases that implement [ADR-003](../architecture/ADR-003-scoped-operator-identity.md).
- **Downstream**: the identity steps of [IT-003](./IT-003-local-environment-lifecycle.md).

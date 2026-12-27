---
id: FR-152
title: "Admit a scoped identity provider by contract version"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-151"
    type: requires
---
# FR-152: Admit a scoped identity provider by contract version

## Description

When a routine identity route has its scoped token, the Rust host SHALL confirm that identity recognizes the exact grant under contract `ix-operator/1` before any other request.

## Behavior

The host reaches identity through the Service proxy path `/api/v1/namespaces/auth/services/http:identity:80/proxy`. The host SHALL send the scoped token as `X-Ix-Operator-Authorization: Bearer <token>`. The Kubernetes bearer occupies `Authorization`, which the API server consumes.

For an operation with a listed scope, the host first calls `GET /internal/operator/grant`. The reply is a closed object:

| Field | Meaning |
|---|---|
| `contract` | `ix-operator/1` |
| `subject` | The operator ServiceAccount username |
| `tenant_id`, `tenant_status` | The one tenant of the token and its status |
| `scopes` | The exact scopes of the token |
| `registration_mode` | The current registration policy |
| `password_reset_mode`, `reset_expiry_hours` | The current reset policy and its supported minimum and maximum |

The host SHALL construct a `TenantGrant` only when the subject, tenant, scopes and contract equal those of the verified principal and exchange, and the tenant is active. A missing endpoint reports an incompatible identity release. The refusal names the reported contract, or its absence, and states that the installed `auth` release needs an upgrade. The host SHALL NOT infer support from a chart, image or application version.

`accept-invite` and `rotate-password` hold no scoped token, so they cannot call the grant endpoint. For these routes the host SHALL first call `GET /internal/operator/contract` and require the closed reply `{"contract": "ix-operator/1"}`. This request carries no operator header and no credential other than the Kubernetes bearer. If the endpoint is missing or the reply differs, then the host SHALL refuse before it sends the invitation token or any password.

### Operations

| Route | Requests to identity | Scopes |
|---|---|---|
| `invite` | `POST /internal/users/invite` | `identity:internal:user_invite` |
| `create-user` | `POST /internal/users/lookup`, then `POST /internal/users/invite` with `only_if_absent: true` | `identity:internal:users_lookup`, `identity:internal:user_invite` |
| `uninvite` | `POST /internal/users/uninvite` | `identity:internal:user_uninvite` |
| `reset-user` | `POST /internal/users/reset` with `expires_in_hours` | `identity:internal:user_reset` |
| `tenant list` | `POST /internal/users/lookup`, then `GET /internal/operator/users/{user_id}/memberships` | `identity:internal:users_lookup`, `identity:memberships:read` |
| `tenant add` | `POST /internal/operator/memberships` with exactly one of `email` or `username`, and `tenant_id`, `role`, `is_default` | `identity:memberships:write` |
| `tenant set-default`, `tenant remove` | `POST /internal/users/lookup`, then `PATCH` or `DELETE` on `/internal/operator/users/{user_id}/memberships/{tenant_id}` | `identity:internal:users_lookup`, `identity:memberships:write` |
| `accept-invite` and the acceptance stage of `create-user` | `POST /internal/users/accept-invite` | None. The single-use invitation token is the authority. |

Lookup returns `account_state` as `pending` or `claimed` with the user and tenant. A user outside the granted tenant and an unknown user produce the same `user_not_found` reply. `tenant add` therefore names the user directly, because lookup cannot return someone who is not yet a member. The host discards any session token in an acceptance reply. The single membership write scope covers add, set-default and remove within the granted tenant.

`rotate-password` uses the same transport. It sends the password grant to `/api/v1/token` on auth-service. It then sends the returned rotate token in the operator header to `POST /users/me/password` on identity. Neither request uses the exchange. `config email test` is outside this routine operator contract. It requires the elevated settings principal and uses a revision-matched ready identity pod and a one-shot loopback port-forward under [FR-103](./FR-103-reconcile-local-identity-configuration.md). It SHALL NOT use an operator grant or public ingress. The endpoint remains an integration and fixture contract until a backend release supplies it.

### Reply shapes

The grant reply is closed. `scopes` is an array of strings. `reset_expiry_hours` is the closed object `{"minimum": n, "maximum": n}`. The host reads the fields below from the other replies and ignores additional ones.

| Request | Reply fields |
|---|---|
| Lookup | `user_id`, `tenant_id`, `account_state` |
| Invite | `invite_url`, `expires_at`, `email_sent`, and `invite_token` when the token is not the `token` query value of `invite_url` |
| Acceptance | `user_id`, `tenant_id` |
| Reset | `reset_url`, `expires_at` |
| Membership list | `memberships`, each with `tenant_id`, `role`, `status`, `is_default` |
| Password grant | `rotate_token`, absent when no rotation is required |

A refusal names a stable code in `error`, `code` or `detail`. The host reports these codes distinctly and never renders other provider text: `user_not_found`, `membership_exists`, `membership_not_found`, `tenant_not_found`, `suspended_cannot_set_default`, `would_violate_default_invariant`, `cross_tenant_admin_forbidden`, `admin_target_forbidden`, `account_exists`, `invalid_groups`, `registration_closed`, `password_reset_disabled`, `reset_expiry_unsupported`, `password_policy`, `invite_expired`, `invite_used`, `invite_invalid`.

Request paths and query strings carry UUIDs only. Email addresses, usernames and tokens travel in bodies or the operator header, because the API server records request URIs.

### Provider obligations

A provider that reports `ix-operator/1` guarantees the constraints below. [IT-005](../../integration/IT-005-scoped-operator-identity.md) verifies them against the real services.

Against any other provider the routes above end in a typed refusal. Live acceptance needs [IT-005](../../integration/IT-005-scoped-operator-identity.md) to pass.

## Constraints

| ID | Constraint | Type | Validation |
|----|------------|------|------------|
| FR-152-CON-1 | Each handler with a listed scope requires the `identity:operator` audience, the exact scope and one tenant claim. It rejects a request that carries both an `Authorization` header and the operator header. | Security | Integration Test |
| FR-152-CON-2 | The handler evaluates the tenant inside the transaction that commits the mutation. It rejects a user who has left the tenant since lookup. | Security | Integration Test |
| FR-152-CON-3 | Reset, uninvite, invitation refresh and any default-tenant change affect the whole account. They are refused when the user has any membership that is not deleted, including a suspended one, in a tenant that the operator's configuration does not list. | Security | Integration Test |
| FR-152-CON-4 | A membership read returns the granted tenant's row only. | Security | Integration Test |
| FR-152-CON-5 | An invite with `only_if_absent` fails without changes when the account exists at commit. | Integrity | Integration Test |
| FR-152-CON-6 | Reset persists the requested expiry and checks the reset policy inside the same transaction. | Security | Integration Test |
| FR-152-CON-7 | Every listed route refuses an administrator account as its target. | Security | Integration Test |
| FR-152-CON-8 | Every `/internal/*` path stays outside public ingress. A handler outside `/internal/*` rejects a token with the `identity:operator` audience. | Security | Integration Test |

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-152-AC-1 | Every route in the operations table sends the exact method, path and body fields. Each request with a listed scope carries the scoped token in the operator header only. An acceptance request carries the invitation token in its body and no operator header. | Test |
| FR-152-AC-2 | A missing grant endpoint, an unknown contract, or a mismatched subject, tenant or scope set refuses with zero account or membership requests. An inactive tenant does the same. | Test |
| FR-152-AC-3 | A fixture without the grant endpoint and one that reports another contract version are each refused as incompatible. Neither receives an account request. A fixture without the contract endpoint, or with another version there, refuses standalone `accept-invite` and `rotate-password`. It receives zero invitation tokens, and auth-service and identity receive zero passwords. | Test |
| FR-152-AC-4 | A closed registration policy, a disabled reset policy or an unsupported expiry in the grant reply refuses the matching route before its mutation. A provider refusal at commit after a policy change is reported as that policy refusal. | Test |
| FR-152-AC-5 | An email, username, invitation token or password sentinel appears zero times in recorded request URIs. | Test |
| FR-152-AC-6 | An acceptance reply that contains session tokens yields the user and tenant only. The session tokens appear in no output or store. | Test |
| FR-152-AC-7 | Rotation makes one contract request, one password grant and one rotation request through the Service proxy and zero operator exchanges. | Test |

## Dependencies

- [Grant exchange](./FR-151-exchange-scoped-operator-grant.md) supplies the token and its expected claims.
- [Invitations](./FR-098-invite-and-revoke-local-users.md), [user creation](./FR-099-claim-or-create-local-users.md), [password routes](./FR-100-reset-and-rotate-local-user-passwords.md) and [membership routes](./FR-101-administer-local-tenant-membership.md) define the command behavior.
- [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md) records the releases inspected and the transport choice.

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

The host first calls `GET /internal/operator/grant`. The reply is a closed object:

| Field | Meaning |
|---|---|
| `contract` | `ix-operator/1` |
| `subject` | The operator ServiceAccount username |
| `tenant_id`, `tenant_status` | The one tenant of the token and its status |
| `scopes` | The exact scopes of the token |
| `registration_mode` | The current registration policy |
| `password_reset_mode`, `reset_expiry_hours` | The current reset policy and its supported minimum and maximum |

The host SHALL construct a `TenantGrant` only when the subject, tenant, scopes and contract equal those of the verified principal and exchange, and the tenant is active. A missing endpoint reports an incompatible identity release. The refusal names the reported contract, or its absence, and states that the installed `auth` release needs an upgrade. The host SHALL NOT infer support from a chart, image or application version.

### Operations

| Route | Requests to identity | Scopes |
|---|---|---|
| `invite` | `POST /internal/users/invite` | `identity:internal:user_invite` |
| `create-user` | `POST /internal/users/lookup`, then `POST /internal/users/invite` with `only_if_absent: true` | `identity:internal:users_lookup`, `identity:internal:user_invite` |
| `uninvite` | `POST /internal/users/uninvite` | `identity:internal:user_uninvite` |
| `reset-user` | `POST /internal/users/reset` with `expires_in_hours` | `identity:internal:user_reset` |
| `tenant list` | `POST /internal/users/lookup`, then `GET /admin/users/{user_id}/memberships` | `identity:internal:users_lookup`, `identity:memberships:read` |
| `tenant add` | `POST /internal/operator/memberships` with exactly one of `email` or `username`, and `tenant_id`, `role`, `is_default` | `identity:memberships:write` |
| `tenant set-default`, `tenant remove` | `POST /internal/users/lookup`, then `PATCH` or `DELETE` on `/admin/users/{user_id}/memberships/{tenant_id}` | `identity:internal:users_lookup`, `identity:memberships:write` |
| `accept-invite` and the acceptance stage of `create-user` | `POST /internal/users/accept-invite` | None. The single-use invitation token is the authority. |

Lookup returns `account_state` as `pending` or `claimed` with the user and tenant. A user outside the granted tenant and an unknown user produce the same `user_not_found` reply. `tenant add` therefore names the user directly, because lookup cannot return someone who is not yet a member. The host discards any session token in an acceptance reply.

`rotate-password` uses the same transport. It sends the password grant to `/api/v1/token` on auth-service. It then sends the returned rotate token in the operator header to `POST /users/me/password` on identity. Neither request uses the exchange. `config email test` has no operation in this contract and keeps its typed refusal.

Request paths and query strings carry UUIDs only. Email addresses, usernames and tokens travel in bodies or the operator header, because the API server records request URIs.

### Provider obligations

A provider that reports `ix-operator/1` guarantees all of the following. [IT-005](../../integration/IT-005-scoped-operator-identity.md) verifies them against the real services.

- Each handler with a listed scope requires the `identity:operator` audience, the exact scope and one tenant claim. It rejects a request that carries both an `Authorization` header and the operator header.
- The handler evaluates the tenant inside the transaction that commits the mutation. It rejects a user who has left the tenant since lookup.
- Reset, uninvite, invitation refresh and any default-tenant change affect the whole account. They are refused when the user has an active membership in a tenant that the operator's configuration does not list. Adding such a user to a listed tenant therefore gives no authority over the account.
- A membership read returns the granted tenant's row only.
- `only_if_absent` fails without changes when the account exists.
- Reset persists the requested expiry and checks the reset policy inside the same transaction.
- Administrator accounts are refused by every listed route.
- The listed `/internal/*` paths stay outside public ingress.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-152-AC-1 | Every route in the operations table sends the exact method, path, scope and body fields. Each request carries the scoped token in the operator header only. | Test |
| FR-152-AC-2 | A missing grant endpoint, an unknown contract, or a mismatched subject, tenant or scope set refuses with zero account or membership requests. An inactive tenant does the same. | Test |
| FR-152-AC-3 | A fixture without the grant endpoint and one that reports another contract version are each refused as incompatible. Neither receives an account request. | Test |
| FR-152-AC-4 | A closed registration policy, a disabled reset policy or an unsupported expiry in the grant reply refuses the matching route before its mutation. A provider refusal at commit after a policy change is reported as that policy refusal. | Test |
| FR-152-AC-5 | An email, username, invitation token or password sentinel appears zero times in recorded request URIs. | Test |
| FR-152-AC-6 | An acceptance reply that contains session tokens yields the user and tenant only. The session tokens appear in no output or store. | Test |
| FR-152-AC-7 | Rotation makes one password grant and one rotation request through the Service proxy and zero operator exchanges. | Test |

## Dependencies

- [Grant exchange](./FR-151-exchange-scoped-operator-grant.md) supplies the token and its expected claims.
- [Invitations](./FR-098-invite-and-revoke-local-users.md), [user creation](./FR-099-claim-or-create-local-users.md), [password routes](./FR-100-reset-and-rotate-local-user-passwords.md) and [membership routes](./FR-101-administer-local-tenant-membership.md) define the command behavior.
- [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md) records the releases inspected and the transport choice.

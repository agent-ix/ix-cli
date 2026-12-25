---
id: FR-151
title: "Exchange the operator identity for one scoped tenant grant"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-150"
    type: requires
---
# FR-151: Exchange the operator identity for one scoped tenant grant

## Description

When a routine identity route needs service authority, the Rust host SHALL obtain one short-lived token limited to that operation's scopes and one tenant.

## Behavior

This applies to every operation with a listed scope in [FR-152](./FR-152-admit-scoped-identity-provider.md). `accept-invite` and `rotate-password` make no exchange. Their authority is the invitation token and the user's current password.

All requests in this requirement use the verified endpoint, trust and operator principal from [FR-150](./FR-150-verify-operator-kubernetes-profile.md). They follow no redirect and use no ambient proxy.

1. The host SHALL create a TokenRequest for `system/ix-cli-admin` with the single audience `agent-ix:operator-exchange` and a 600-second expiry.
2. The host SHALL post the exchange below to auth-service through the Service proxy path `/api/v1/namespaces/auth/services/http:auth-service:80/proxy/api/v1/token/operator`.
3. The host SHALL validate the whole reply before contacting identity.

The exchange is an [RFC 8693](https://www.rfc-editor.org/rfc/rfc8693) form request:

| Field | Value |
|---|---|
| `grant_type` | `urn:ietf:params:oauth:grant-type:token-exchange` |
| `subject_token` | The TokenRequest result |
| `subject_token_type` | `urn:ietf:params:oauth:token-type:jwt` |
| `audience` | `identity:operator` |
| `scope` | Exactly the scopes that [FR-152](./FR-152-admit-scoped-identity-provider.md) lists for the operation |
| `tenant_id` | The tenant UUID when the route names one, otherwise omitted |

A successful reply is a closed object with `access_token`, `issued_token_type`, `token_type`, `expires_in`, `scope`, `tenant_id` and `contract`. The contract value is `ix-operator/1`. The `issued_token_type` is `urn:ietf:params:oauth:token-type:access_token` and the `token_type` is `Bearer`. The expiry is at most 300 seconds. The reply contains no refresh token.

The host SHALL refuse the reply if its scope set differs from the request, contains `*`, names a different tenant or lacks exactly one tenant UUID. A reply with an unknown contract, an unexpected field or an excessive expiry receives the same refusal.

The provider's configuration lists the tenants an operator may administer and names one of them as primary. A single listed tenant is primary. When the route names no tenant, auth-service selects the primary tenant if it is active. The account routes have no tenant option, so they act in the primary tenant. A provider reply of `tenant_required`, `invalid_target`, `invalid_scope` or `access_denied` remains a distinct refusal. A missing exchange endpoint reports an incompatible auth-service release.

The host SHALL keep both tokens in protected memory for one invocation only. If the scoped token expires during a composite route, then the host SHALL stop and report the last confirmed stage. The host SHALL NOT use the machine, client, device or password grant, or an optional login session, as a fallback for this exchange.

## Constraints

| ID | Constraint | Type | Validation |
|----|------------|------|------------|
| FR-151-CON-1 | Both token values stay out of URLs, process arguments, environment, files, logs, telemetry and diagnostics. | Security | Test |
| FR-151-CON-2 | An admitted auth-service validates the subject token through TokenReview with the exact exchange audience, and maps the exact ServiceAccount to configured scopes and tenants. | Security | Integration Test |
| FR-151-CON-3 | An admitted auth-service rejects a grant configuration that contains a wildcard subject, scope or tenant. | Security | Integration Test |

[AGE-2369](https://linear.app/agent-ix/issue/AGE-2369) owns this requirement and stays open until every criterion holds in the native route. Until then the scoped routes refuse before any request.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-151-AC-1 | Each operation with a listed scope makes one TokenRequest and one exchange with the exact audience, expiry, scope set and tenant. The scoped token then reaches only identity. Standalone `accept-invite` and `rotate-password` make zero TokenRequests and zero exchanges. | Test |
| FR-151-AC-2 | A reply with an added scope, a missing scope, `*`, a different tenant, no tenant, an unknown contract, an extra field, a different token type, a refresh token or an expiry above 300 seconds causes zero identity requests. | Test |
| FR-151-AC-3 | With no tenant argument, the request omits `tenant_id` and the reply's single tenant is used. A `tenant_required` reply for a missing, unnamed or inactive primary tenant is refused before any identity request. | Test |
| FR-151-AC-4 | A 404, a denial, a malformed reply, a redirect or a transport failure from either step returns its own typed refusal. The machine, client, device, password and optional-login paths each receive zero requests. | Test |
| FR-151-AC-5 | Sentinel subject and scoped tokens appear zero times in URLs, argv, environment, files, logs and output, on success and on each failure. | Test |
| FR-151-AC-6 | Expiry between the stages of create-user reports the last confirmed stage and makes zero further writes. | Test |

## Dependencies

- [Operator profile](./FR-150-verify-operator-kubernetes-profile.md) supplies the principal and the two Service proxy rights.
- [Provider admission](./FR-152-admit-scoped-identity-provider.md) lists the scopes per operation and consumes the token.
- [Protected credentials](./FR-104-protect-local-identity-secret-io.md) governs token custody.

---
id: FR-098
title: "Issue and revoke local user invitations"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/identity/FR-018"
    type: requires
---
# FR-098: Issue and revoke local user invitations

## Description

When an authorized operator invokes `invite` or `uninvite`, the identity controller SHALL perform the corresponding pending-invitation operation against the selected identity service.

## Behavior

`invite <email>` accepts `--username`, `--display-name`, comma-separated `--groups` and `--ttl` in 1–168 hours, defaulting to 72. The existing standalone spelling has no tenant option. Obtain one active, authorized `InviteTenant` from the admitted provider's verified invocation grant for the selected operator. Refuse if the provider identifies no tenant, an inactive tenant or an ambiguous selection. Do not infer a tenant from the email, an ambient default or a list of memberships. Send that exact `tenant_id` and the validated TTL as `expires_in_hours` to the admitted invite method.

Observe registration policy for the invitation preflight and distinguish policy refusal, invalid groups, already claimed, missing and unauthorized results. The provider SHALL authorize the tenant of an existing pending account when refreshing its invitation. Render the returned link and expiry in one explicit result along with email delivery status. `uninvite <email>` revokes a pending invite within the operation's grant and reports the outcome without disclosing the token.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-098-AC-1 | A provider grants one active tenant. Fresh and refreshed requests carry its exact UUID and a nondefault `expires_in_hours` value. Persisted expiry matches the requested TTL and each success emits one link and the returned delivery status. | Test |
| FR-098-AC-2 | A closed registration mode, invalid input, missing scope, and missing, inactive or ambiguous invite tenant each cause zero invite writes. A conflict or invalid group response is distinct from a registration refusal. | Test |
| FR-098-AC-3 | Revocation succeeds for the pending invite. Missing and already-claimed states fail with distinct outcomes and the claimed user is unchanged. | Test |
| FR-098-AC-4 | Losing the response after a possible write reports uncertain invitation state and makes no automatic refresh or revocation call. | Test |

## Dependencies

- [Grant exchange](./FR-151-exchange-scoped-operator-grant.md) identifies the operator's primary tenant for this route.
- [Operation authority](./FR-095-bind-local-identity-authority.md) admits the invitation or revocation capability.
- [Protected credential delivery](./FR-104-protect-local-identity-secret-io.md) applies to the invitation link.

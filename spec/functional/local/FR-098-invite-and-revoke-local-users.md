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

`invite <email>` accepts `--username`, `--display-name`, comma-separated `--groups` and `--ttl` in 1–168 hours, defaulting to 72. Validate the arguments before a provider mutation. Observe registration policy for the invitation preflight and distinguish policy refusal, invalid groups, already claimed, missing and unauthorized results. The service applies its own policy on mutation and owns invitation refresh. Render the returned link and expiry in one explicit result along with email delivery status. `uninvite <email>` revokes a pending invite and reports the outcome without disclosing the token.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-098-AC-1 | Valid invite options reach the typed request exactly. Fresh and refreshed success each emit one invitation link and the returned delivery status. | Test |
| FR-098-AC-2 | A closed registration mode, invalid input or missing scope produces zero invite writes. A conflict or invalid group response is distinct from a registration refusal. | Test |
| FR-098-AC-3 | Revocation succeeds for the pending invite. Missing and already-claimed states fail with distinct outcomes and the claimed user is unchanged. | Test |
| FR-098-AC-4 | Losing the response after a possible write reports uncertain invitation state and makes no automatic refresh or revocation call. | Test |

## Dependencies

- [Operation authority](./FR-095-bind-local-identity-authority.md) admits the invitation or revocation capability.
- [Protected credential delivery](./FR-104-protect-local-identity-secret-io.md) applies to the invitation link.

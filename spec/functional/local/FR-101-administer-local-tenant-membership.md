---
id: FR-101
title: "Administer local tenant membership with scoped authority"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-042"
    type: requires
  - target: "ix://agent-ix/identity/FR-033"
    type: requires
---
# FR-101: Administer local tenant membership with scoped authority

## Description

When `tenant list`, `add`, `set-default` or `remove` runs, the identity controller SHALL resolve the requested user to a typed identity ID and perform the operation under its verified tenant authority.

## Behavior

User lookup accepts the existing email or username argument. Set-default and remove name the resolved user and exactly the supplied tenant UUID. Add sends the supplied email or username with that tenant UUID, and the provider resolves the user in the same transaction. Tenant-constrained lookup cannot return a user who is not yet a member. Add uses `--role member|admin|owner` and optional `--is-default`. The default role is `member`. Set-default requests an atomic default change. Remove requests soft deletion. The identity service owns the transaction and default-membership invariant. The controller surfaces duplicate or unknown membership, invalid or suspended default, missing replacement and cross-tenant denials as distinct outcomes.

For a tenant-scoped actor, the admitted provider SHALL constrain lookup and list to the grant's tenant. The result can contain only membership data from that tenant, including when the selected user belongs to several tenants. The unrestricted upstream membership GET cannot serve as the scoped provider.

[AGE-2369](https://linear.app/agent-ix/issue/AGE-2369) owns the direct add in FR-101-AC-1 and stays open until it holds in the native route. The current Rust controller still looks the user up before an add. The live route refuses before any request, because no provider is admitted.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-101-AC-1 | Email and username lookup each resolve to the same fixture user. List reports role, status and default. Add sends the exact selector and tenant UUID. Promotion and removal send the exact IDs. Each alters only the authorized membership records. | Test |
| FR-101-AC-2 | Malformed identifiers, unknown user, too-narrow scope and a tenant-local admin with the right scope targeting a different tenant produce zero unauthorized membership writes and disclose zero foreign membership rows. An authorized list for a shared user returns only the granted tenant's row. | Test |
| FR-101-AC-3 | Duplicate add, suspended promotion and removal of the only active default report distinct errors and preserve a valid default. Loss of a mutation response is uncertain until observed. | Test |

## Dependencies

- [Provider admission](./FR-152-admit-scoped-identity-provider.md) defines the membership requests and the limit on default changes for shared users.
- [Tenant membership commands](./FR-042-auth-tenant.md) supply the command options and reply errors. Their request paths are the npm baseline.
- [Operation authority](./FR-095-bind-local-identity-authority.md) binds the selected actor and tenant.

---
id: FR-042
title: "ix local auth tenant — Tenant membership CRUD"
type: FR
relationships:
  - target: "ix://agent-ix/identity/FR-033"
    type: "implements"
    cardinality: "1:1"
  - target: "ix://agent-ix/identity/FR-036"
    type: "consumes"
    cardinality: "1:1"
  - target: "ix://agent-ix/auth/FR-008"
    type: "implements"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/local/auth"
    type: "extends"
    cardinality: "1:1"
---

## Moved under [FR-206](../host/FR-206-retire-typescript-packages.md)

FR-101 owns tenant membership.

Source paths, test runners and framework class names below describe the pinned
[npm baseline](../../../docs/compatibility.md). The named successors govern the
native host. Keep the observable behavior except for documented differences.

# FR-042: `ix local auth tenant` — Tenant membership CRUD

## Description

Four sibling subcommands wrap identity's [FR-033](ix://agent-ix/identity/FR-033) `/admin/users/{user_id}/memberships`
endpoints so operators can manage tenant membership from the CLI. Every
verb first resolves email → user_id via identity [FR-036](ix://agent-ix/identity/FR-036)
(`POST /internal/users/lookup`), then issues the relevant [FR-033](ix://agent-ix/identity/FR-033) HTTP verb.

The lookup rule above and the paths below describe the npm baseline. The Rust host
sends the requests in [FR-152](./FR-152-admit-scoped-identity-provider.md) instead. Its `add` names the user by
email or username and makes no lookup.

| Subcommand | Verb | Path |
|---|---|---|
| (resolve) | POST | `/internal/users/lookup` ([FR-036](ix://agent-ix/identity/FR-036)) |
| `list <email>` | GET | `/admin/users/{user_id}/memberships` |
| `add <email> --tenant <id> --role <r> [--is-default]` | POST | `/admin/users/{user_id}/memberships` |
| `set-default <email> --tenant <id>` | PATCH | `/admin/users/{user_id}/memberships/{tenant_id}` |
| `remove <email> --tenant <id>` | DELETE | `/admin/users/{user_id}/memberships/{tenant_id}` |

### Mechanism

The npm implementation sent lookup and membership calls through
`kubectlRaw`. Rust requires a tenant-bound provider for both lookup and
membership reads or mutations. [FR-095](./FR-095-bind-local-identity-authority.md),
[FR-101](./FR-101-administer-local-tenant-membership.md)

## Constraints

- **FR-042-CON-1**: Rust SHALL dispatch only through the admitted
  tenant-bound provider. The npm baseline used `kubectlRaw`.
- **FR-042-CON-2**: Operator-facing errors translate identity envelope
  codes into human-readable messages (`would_violate_default_invariant`,
  `suspended_cannot_set_default`, `cross_tenant_admin_forbidden`,
  `membership_exists`, `membership_not_found`).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-042-AC-1 | `list` resolves the user then GETs memberships and renders one Item per authorized row. Rust receives no out-of-scope rows. | Unit test |
| FR-042-AC-2 | `list` reports "no user matched" when the [FR-036](./FR-036-cluster-stop-start.md) lookup returns 404 `user_not_found`. | Unit test |
| FR-042-AC-9 | The resolver uses the lookup operation. Input containing `@` is sent as `{email}`, and username input is sent as `{username}`. Rust `add` sends the same selector in its own request. For the other verbs, Rust binds the lookup to its tenant grant. | Unit test |
| FR-042-AC-3 | `add` POSTs `{tenant_id, role, is_default}` and renders the response. The Rust body also carries the user selector. | Unit test |
| FR-042-AC-4 | `add` 409 `membership_exists` surfaces "already exists". | Unit test |
| FR-042-AC-5 | `add` 403 `cross_tenant_admin_forbidden` surfaces an admin-authorization message. | Unit test |
| FR-042-AC-6 | `set-default` PATCHes `{is_default: true}` and renders the result. | Unit test |
| FR-042-AC-7 | `set-default` 400 `suspended_cannot_set_default` surfaces the constraint. | Unit test |
| FR-042-AC-8 | `remove` DELETEs and 409 `would_violate_default_invariant` is surfaced as a default-invariant error. | Unit test |

## Dependencies

- Upstream: identity/[FR-033](ix://agent-ix/identity/FR-033).
- Downstream: `apps/ix/src/commands/local/auth/tenant/{list,add,set-default,remove}.ts`,
  `packages/local/src/commands/auth-tenant.tsx`,
  `packages/local/tests/auth-tenant.test.ts`.

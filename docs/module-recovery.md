# Recover module state

`ix` refuses to run modules when it cannot read their recorded state safely.
Built-in commands keep working.

```sh
ix modules repair             # user scope
ix modules repair --project   # current project
```

| Refusal | Cause | Recovery |
|---|---|---|
| `publication_uncertain` or `retirement_unconfirmed` | An install, rollback or uninstall stopped while it was publishing | Run `ix modules repair` for the scope, then repeat the operation if `ix modules` does not show its result |
| `state_invalid` with reason `authority_lock_missing` | `authority.lock` was deleted | Run `ix modules repair` |
| `state_invalid` from `ix modules authority` without that reason | `authority.json` is damaged | [Approve the modules again](#damaged-trust-record) |

Repair keeps the version that was published when the operation stopped. It never
repeats or undoes an operation, and it changes no trust decision or grant.

## Missing trust lock

Trust decisions and grants are in `module-lifecycle/v1/authority.json` in the `ix`
config directory. While `authority.lock` beside it is missing, no module runs and
no decision can change, so `ix modules revoke` is refused too. Repair restores the
lock, and every decision applies again.

Do not create the lock yourself. Repair first waits for trust changes in progress and
for module commands that are about to start. A lock that you create does not, so a
revocation could finish while such a command still starts.

## Damaged trust record

1. Delete `authority.json`. This withdraws every trust decision and grant.
2. Run `ix install` or `ix link` again for each module that you still trust.
3. Run `ix modules grant` again for each operation that a module needs.

Do not restore `authority.json` from a backup. An older copy brings back decisions
that you have since revoked, and `ix` cannot detect it.

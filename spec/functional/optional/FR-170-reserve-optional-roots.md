---
id: FR-170
title: "Reserve optional roots for first-party modules"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
---

# Reserve optional roots for first-party modules

## Description

The host shall admit each optional command root only from the first-party
module that the host assigns to it.

## Behavior

| Root | Assigned module |
|---|---|
| `login`, `logout`, `whoami` | `agent-ix/auth` |
| `flow` | `agent-ix/flow` |

The assignment covers the root path itself. A manifest that declares a path
below one of these roots fails admission. Module validation, installation,
linking and dispatch read one assignment table.

If a module with another identity declares an assigned root, then the host shall refuse it with the reserved-route cause and record no receipt.

The base distribution contains neither module and never installs one
implicitly. While an assigned root has no active module, its invocation
returns `provider_unavailable` with the install command as the remedy.

The `agent-ix/auth` executables shall be Cargo example targets, because
[FR-140](../host/FR-140-update-through-owner.md) allows executable targets
in the `ix` package only. The `agent-ix/flow` program comes from the `ix-flow`
repository, as [FR-173](./FR-173-run-ix-flow-from-its-module.md) states.

The host shall add these inherited variables to the child environment of an
`agent-ix/auth` route, in addition to the allowlist of
[FR-049](../host/FR-049-host-dispatch-lifecycle.md):

| Purpose | Variables |
|---|---|
| Operator's credential store selection | `IX_SECRETS_BACKEND`, `IX_AGE_STORE`, `DBUS_SESSION_BUS_ADDRESS` |
| Approval page in the desktop session | `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `XDG_CURRENT_DESKTOP`, `XDG_DATA_DIRS`, `BROWSER`, `IX_NO_BROWSER`, `NO_BROWSER` |

No other module route receives them.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-170-AC-1 | Without the modules, each of the four roots exits Refused with `provider_unavailable` and a remedy that names its module. Root help lists none of them. The configuration root stays unchanged. | Test |
| FR-170-AC-2 | The `agent-ix/auth` and `agent-ix/flow` packages validate, install and dispatch. A module with another identity that declares an assigned root, and an assigned module that declares a path below its root, fail validation and installation with no receipt. | Test |
| FR-170-AC-3 | An `agent-ix/auth` route receives the listed variables. A route of another module receives none of them. | Test |
| FR-170-AC-4 | Uninstalling one of the two modules makes its roots unavailable. The other module's commands and the stored login sessions remain. | Test |

## Dependencies

- [Host-reserved optional routes](../../architecture/ADR-001-rust-ix-host.md#providers-and-executable-boundary)
- [Module admission](../modules/FR-061-verify-and-admit-module-candidates.md)

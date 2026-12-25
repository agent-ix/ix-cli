---
id: FR-201
title: "Give team tool modules the variables their programs read"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-200"
    type: requires
---

# Give team tool modules the variables their programs read

## Description

When the host starts an assigned team tool module, it shall pass the variables
listed for that module in addition to the
[FR-049](../host/FR-049-host-dispatch-lifecycle.md) allowlist.

## Behavior

Without this, `ix board` and `ix relay` lose credentials and session identity
that `ix-board` and `agent-msg` read when run by name. Planned in AGE-2379.

| Module | Purpose | Additional variables |
|---|---|---|
| `agent-ix/board` | Credentials | `LINEAR_API_KEY`, `GITHUB_TOKEN`, `GH_TOKEN`, `DBUS_SESSION_BUS_ADDRESS`, `SSH_AUTH_SOCK` |
| `agent-ix/board` | Settings and metrics | `IX_BOARD_*`, `IX_PROMETHEUS_URL`, `IX_BUILD_METRICS_URL`, `TEAM_RETRO_HOME` |
| `agent-ix/board` | Session | `HERDR_SERVER`, `HERDR_SOCKET_PATH`, and every variable of `agent-ix/relay` |
| `agent-ix/board` | Proxy | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lowercase forms |
| `agent-ix/relay` | Session and relay | `HERDR_ENV`, `HERDR_PANE_ID`, `IX_RELAY_*`, `AGENT_MSG_ROLE`, `CODEX_HOME`, `CODEX_THREAD_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `DBUS_SESSION_BUS_ADDRESS` |

A name that ends in `*` matches by prefix. `ix-board` reads the relay settings
itself and starts `agent-msg`, `herdr`, `gh` and `ssh`, so its list covers what
those programs need.

The list belongs to the host's assignment. A manifest cannot extend it. The
list of a private module comes with its assignment under
[FR-200](./FR-200-reserve-tool-roots.md#assignments-from-a-private-source).

The table was read from `ix-board` at `4371ae8` and `ix-relay` at `99afaf2`.
Each module release compares the variables that its program reads with the
host's list. A missing name is added here before that release is listed.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-201-AC-1 | Each listed module route receives its listed variables, including one name for each prefix, and every other module route receives none of them. | Test |
| FR-201-AC-2 | A module with another identity cannot obtain a listed variable by declaring it, linking a directory or reusing a root. | Test |
| FR-201-AC-3 | A privately assigned module receives the variables of its assignment and no variable listed only for another module. | Test |
| FR-201-AC-4 | For the listed module release, every variable read by its program is in the FR-049 allowlist, in the list above, or recorded with the release as used by tests or services only. | Inspection |

## Dependencies

- [Host dispatch](../host/FR-049-host-dispatch-lifecycle.md)

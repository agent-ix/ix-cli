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

| Module | Additional variables |
|---|---|
| `agent-ix/board` | `LINEAR_API_KEY`, `GITHUB_TOKEN`, `GH_TOKEN`, `HERDR_ENV`, `HERDR_PANE_ID`, `IX_BOARD_*`, `IX_PROMETHEUS_URL`, `TEAM_RETRO_HOME`, `DBUS_SESSION_BUS_ADDRESS` |
| `agent-ix/relay` | `HERDR_ENV`, `HERDR_PANE_ID`, `IX_RELAY_*`, `CODEX_HOME`, `CODEX_THREAD_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `DBUS_SESSION_BUS_ADDRESS` |

The list belongs to the host's assignment. A manifest cannot extend it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-201-AC-1 | Each listed module route receives its listed variables, and every other module route receives none of them. | Test |
| FR-201-AC-2 | A module with another identity cannot obtain a listed variable by declaring it, linking a directory or reusing a root. | Test |

## Dependencies

- [Host dispatch](../host/FR-049-host-dispatch-lifecycle.md)

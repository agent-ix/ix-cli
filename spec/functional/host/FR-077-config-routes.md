---
id: FR-077
title: "Run configuration commands through the native host"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-075"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-076"
    type: requires
---

## Description

The Rust host shall dispatch the four shipped configuration commands with the pinned npm syntax and the native stream and diagnostic contract.

## Behavior

- `config get [plugin] <key>` shall default to `core`, print the resolved value or an unset listing on stdout, and identify the value's origin. Arrays and objects appear as compact JSON on one unwrapped line. An unknown namespace returns a typed failure.
- `config set [plugin] <key> <value>` shall default to `core`, coerce scalars through the schema and accept JSON for arrays and objects. It shall report a successful update on stdout with the declared field and submitted value.
- `config edit [plugin]` shall default to `core` and run the first selected editor from `VISUAL`, `EDITOR`, or `vi` with the staging path. The editor inherits the terminal streams. A completed valid edit reports success on stdout.
- `config doctor` shall report registered user and project layers as valid, absent, or invalid and list unregistered YAML paths without reading their contents. Its origin metadata shall come from the same resolution as `config get`. It returns status `1` with its completed report when a registered input is invalid or unreadable or an enabled namespace directory cannot be listed. A directory failure produces a typed discovery incident and the report includes the available results from both layers. Unregistered files alone leave the status successful. Diagnostics use stderr, with stable error codes and sanitized field, layer and remedy information. Piped results contain no terminal control sequences.
- `config takeover` is a Rust addition to the npm commands. [FR-204](./FR-204-take-over-shared-state.md) owns it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-077-AC-1 | The executable exercises default and explicit namespaces through get and set. Successful scalar and collection outputs retain the npm values. Unset fields succeed. Unknown namespaces and invalid values emit typed errors on stderr with empty stdout. | Test |
| FR-077-AC-2 | The executable selects `VISUAL` before `EDITOR` and passes a staging file to the editor. It reports a committed valid edit and reports editor, validation and conflict failures with distinct reasons. | Test |
| FR-077-AC-3 | Diagnostic fixtures show matching get and doctor origins with and without the project layer. Doctor reports unknown filenames without parsing them and returns `1` for a registered validation failure. Diagnostic output excludes raw invalid values and credential sentinels. | Test |

## Dependencies

- [Pinned npm command observations](../../../docs/compatibility.md)
- [Native stream and outcome contract](../../architecture/ADR-001-rust-ix-host.md)

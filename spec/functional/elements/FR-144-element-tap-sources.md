---
id: FR-144
title: "Keep element taps as repository sources"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-012"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-075"
    type: requires
---

# Keep element taps as repository sources

## Description

When an elements command needs its operator-selected repositories, the elements
controller shall read the tap file written by npm IX in place and convert each
entry into a typed repository source.

## Behavior

The file is `elements-taps.yaml` under the selected user configuration root.
It is the single record of taps for npm IX and Rust IX. Rust IX performs no
import step and writes no second registry, so either host can be removed or
restored without converting state. Project configuration cannot supply a tap.

A tap is `github.com/<owner>` for an organization or `github.com/<owner>/<repo>`
for one repository. Owner and repository use ASCII letters, digits, `_`, `.`
and `-`. The names `.` and `..` are refused. The root tap is
`github.com/agent-ix`. It is first when the file is absent, empty or omits it.
When the file lists the root tap elsewhere, the file order is kept. Repeated
entries collapse to the first one.

A malformed document, a `taps` value other than a list of text, or a file over
1 MiB refuses the command and leaves the file unchanged. An invalid entry
refuses discovery and names that entry. `tap list` and `tap remove` still
accept it, so the operator can see and remove it.

Adding a tap validates it, appends it and invalidates the discovery cache for
that tap. Adding a configured tap succeeds and leaves the file unchanged.
Removing a tap drops every copy of it and invalidates its cache. Removing an
absent tap succeeds, as in npm IX. The root tap cannot be removed. A writer
holds an exclusive lock, rereads the file, preserves other keys and replaces
the file atomically. Rust writers serialize with each other. npm IX takes no
lock on this file.

A template can contain hooks, which are programs that the renderer starts with
the operator's rights. Adding a tap trusts every repository it supplies, now and
later, to run hooks when one of its elements is scaffolded. `tap add` says so
when it adds a tap. The root tap is trusted by default.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-144-AC-1 | An absent file, an empty file and an npm-written file each yield the root tap and the npm entries in order, with duplicates collapsed. Listing creates no file. | Test |
| FR-144-AC-2 | Adding an organization or repository tap persists the npm document shape, keeps unknown keys and removes only that tap's cache record. The report states that the tap's templates can run code. Adding it again leaves the bytes unchanged. | Test |
| FR-144-AC-3 | Malformed tap text, `.` or `..` components, another host and removal of the root tap return typed refusals and leave the file unchanged. | Test |
| FR-144-AC-4 | An invalid entry written by hand is listed, refuses discovery by name, and can be removed. A malformed or oversized document refuses every tap operation without a write. | Test |
| FR-144-AC-5 | Concurrent Rust additions of different taps all survive. | Test |
| FR-144-AC-6 | The native `tap list` route writes the default tap to stdout with empty stderr. Root removal exits nonzero, writes the refusal once to stderr and leaves stdout empty. A second selected configuration root sees none of the first root's taps. | Test |

## Dependencies

- [npm tap requirements](./FR-012-elements-tap.md)
- [Compatibility baseline](../../../docs/compatibility.md)
- [Configuration roots](../host/FR-075-config-snapshot.md)

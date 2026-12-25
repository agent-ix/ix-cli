# AGE-2379: ix-board, ix-relay and the build queue as modules

Requirements: [FR-200](../spec/functional/optional/FR-200-reserve-tool-roots.md), [FR-201](../spec/functional/optional/FR-201-tool-module-environment.md). Split into one ticket for each repository. The build tool's repository is private, so its slice is recorded on the Linear ticket.

## Findings (checked 2026-12-25)

- Agents and hooks call `ix-board` and `agent-msg` by name (plugin hooks). A module adds a second way in and changes neither name. The relay's program is `agent-msg`; `ix relay` runs it.
- `ix-board` v0.26.0 releases Linux x86_64 only. `ix-relay` v0.13.2 releases `agent-msg` and `relay-watcher` for Linux x86_64 and macOS arm64.
- Both ship service units. The services stay installed and owned as they are today. A module holds no daemon and `ix` starts none.
- The default module environment would strip the credentials and session variables these programs read. FR-201 fixes that. Its list was checked against both repositories on 2026-12-25 and covers the programs that `ix-board` starts.

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `ix-board` | Variable list compared with FR-201, manifest (`board`, passthrough), archives for the agreed platforms, self-update source `ix`, check that service installers never pick up the module copy |
| 1 | B | `ix-relay` | Variable list compared with FR-201, manifest (`relay`, passthrough to `agent-msg`), archives. `relay-watcher` stays a service and is left out of the module. |
| 1 | C | private | Build tool slice (Linear) |
| 2 | D | `agent-plugins` | Catalog entries |
| 3 | E | all | Acceptance, including one real agent session with the module installed beside the standalone tools |

Starts after AGE-2378 wave 2, which proves the pattern on less critical tools. The host side of FR-200 and FR-201 lands there, in AGE-2378 slice E, so this plan has no `ix-cli` slice and nothing in AGE-2378 waits for it. If slice A or B finds a variable that FR-201 lacks, that slice carries the small `ix-cli` change. Each program's installed copy keeps serving agents throughout; nothing here restarts a service.

## Acceptance criteria

1. `ix board ...` and `ix relay ...` match `ix-board ...` and `agent-msg ...` in streams and exit code on each repository's command cases, inside and outside a Herdr pane.
2. Every shipped hook and skill command runs unchanged with the module installed and with it absent.
3. Installing, updating or removing a module leaves the running services, their units and the standalone binaries byte-for-byte unchanged.
4. Both copies read the same settings and state. A version difference between a module copy and a running service is reported by the program, as it is today between two installs.
5. FR-200 and FR-201 tests pass.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | Starter set or optional | All three optional. They need Linear, a relay hub or a shared build host, so none is useful on a fresh machine. |
| 2 | Are agent hooks allowed to move to `ix relay` / `ix board` later | No. Hooks keep the direct names; a hook should not depend on the host. |
| 3 | Platforms beyond those released today | Add Linux arm64 and macOS arm64 for `ix-board` in slice A |

---
id: FR-076
title: "Publish validated namespace edits atomically"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-075"
    type: requires
---

## Description

The Rust configuration store shall publish a namespace update only after validation under its compatible writer lock.

## Behavior

- A targeted update shall acquire the exclusive legacy `<file>.lock` with owner-only mode and the owning process ID. The store shall wait up to five seconds for a busy lock. When a lock is at least 30 seconds old, the store shall reclaim it if its PID is unreadable or the operating system confirms that its process is absent. A timeout leaves the configuration file untouched.
- While holding the lock, a targeted update shall reread the latest user file, validate its existing shape, apply the addressed value and validate the complete resulting namespace. Only the user layer supplies the persisted document. Other values in that file, including additional keys admitted by its schema, survive the update. Strict unknown fields yield `config_invalid` with the field and `ix config edit` guidance. A missing user file starts with the schema defaults.
- A targeted removal shall delete one entry of a map with arbitrary keys under the same lock and validation. If the file or the entry is absent, then the store shall report that and write nothing.
- An explicit edit shall seed a file in a private staging directory beside the original, release the lock for the editor, and reacquire the lock before publication. Publication requires successful editor completion, a schema-valid YAML mapping and an unchanged original. An empty document or a YAML null fails validation. A conflicting update returns a typed refusal and preserves the committed version. The operator repairs malformed or schema-invalid documents by replacing their complete content in the editor. Cancellation and editor failure leave the original unchanged.
- The transaction shall write owner-only YAML to a same-directory temporary file and replace the target atomically after validation. The store shall remove its own staging files and release its lock on completion or recoverable failure. Unix files use mode `0600` and directories created by the store use mode `0700`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-076-AC-1 | Two successful targeted updates to separate fields in one namespace preserve both changes. A controlled writer holding the npm-style lock blocks publication until release. | Test |
| FR-076-AC-2 | A strict unknown field, malformed file, invalid submitted value, or failed replacement leaves existing YAML bytes unchanged. The strict failure names the offending field and repair route without its value. | Test |
| FR-076-AC-3 | An editor can repair a strict unknown field and commit valid YAML. Nonzero exit, invalid staged YAML and concurrent modification each preserve the authoritative file and return distinct failure information. | Test |
| FR-076-AC-4 | Rust writes the registered file path with owner-only permissions and npm reads the resulting value. Environment and project inputs stay out of user YAML. Unregistered files retain their original bytes. | Test |
| FR-076-AC-5 | Removing one map entry preserves every other value and reports the removal. Removing an absent entry, also without a file, creates and changes nothing. A declared field cannot be removed, and a strict unknown field or malformed file keeps its bytes. | Test |

## Dependencies

- [Coexistence decisions](../../architecture/ADR-001-rust-ix-host.md)
- [Host and state coexistence](../../integration/IT-001-host-and-state-coexistence.md)

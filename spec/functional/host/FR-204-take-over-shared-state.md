---
id: FR-204
title: "Take over the shared state at switch-over"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-079"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Take over the shared state at switch-over

## Description

When the operator runs `ix config takeover`, the Rust `ix` shall become the
writer of the shared age store that the npm `ix` wrote. It shall use the npm
`ix`'s settings, keyring entries and clusters as they are, except for the
doubtful `true` values described below.

## Behavior

Settings, keyring entries and clusters are already shared and need no takeover.
The age store does, because the npm `ix` writes it without a lock.

### Trigger and reversal

- Only the operator's command starts a takeover, and it asks for confirmation
  that no npm `ix` is in use. Installation, update, first run, project files and
  modules never start one.
- `--yes` gives the confirmation on the command line. Without it and without a
  terminal, the command is refused. A refused or declined command changes
  nothing.
- The takeover holds for one user config root and is recorded there. The
  command also accepts a root that has no age store yet. It decrypts an existing
  store first, and is refused if the Rust `ix` cannot read all of it.
- The command is refused while a TypeScript version of `@agent-ix/ix` is on
  `PATH`. The refusal is `secret_typescript_ix_present` and names its path.
- Before takeover, [FR-080](../secrets/FR-080-shared-age-store.md) applies: the
  npm `ix` is the only writer. The refusal of a write names the takeover
  command.
- `ix config takeover --undo` removes the record and returns the authority to
  the npm `ix`. It asks for no confirmation.
- Every process that writes the shared age store, including the login module,
  repeats the record check and the `PATH` check before every write. After a
  rollback to the TypeScript version, any Rust `ix` left on the machine therefore
  refuses to write, with or without `--undo`.

The `PATH` check inspects every `ix` in an absolute `PATH` directory, not only
the first one. Such a file belongs to the TypeScript version if it is in, links
to, or is a shell shim for a package named `@agent-ix/ix` whose manifest has an
`oclif` member. An `ix` that names that package but has an unreadable manifest
counts as the TypeScript version.

A TypeScript `ix` outside `PATH`, such as one under another Node version, or one
behind the shim of a version manager, cannot be found this way. The confirmation
text says so.

### Writes

Writes from Rust are serialized. The host compares the stored file with the one
it read just before it replaces it, and refuses with `secret_age_busy` if they
differ. Every write keeps a form that the last npm release reads.

The takeover covers the credentials that the npm `ix` also has. Catalog and module
credentials stay in the isolated store of
[FR-081](../secrets/FR-081-isolated-age-store.md). With shared age selected after
a takeover, a write of one returns `secret_age_selection_invalid`.

### Settings that npm may have changed

The npm `ix config set` stores `true` when the operator enters `false`. This
affects telemetry consent, the update check and the external domain. A stored
`true` does not show which one was meant, so every user who switches is asked,
with or without a takeover.

- A stored `true` in one of the three settings is doubtful until the operator
  sets that setting, to either value, with the Rust `ix config set`.
- The host records the confirmed settings with the modification time of the file that it
  wrote. If another program changes the file, a stored `true` is doubtful again.
  A Rust edit to another setting confirms nothing.
- A `true` that the Rust `ix` itself adds is not doubtful. This is a schema
  default that `ix config set` stores with another setting, or a value that the
  operator adds with `ix config edit`. The host records it as confirmed.
- Only a stored YAML boolean `true` in the user layer is doubtful. The npm `ix`
  stores no other form.
- Doubtful telemetry consent counts as off. This narrows
  [FR-087](./FR-087-operator-telemetry-consent.md): file-backed consent also needs the
  confirmation, read under the same checks. An inherited `IX_TELEMETRY` keeps
  its meaning.
- The update check and the external domain keep the stored value, so that a
  working cluster does not change.
- Until each doubtful value is confirmed, every built-in command with a terminal
  on stderr names the setting and the command that confirms it. `ix doctor` and
  `ix config doctor` report it always, on stderr. The notice changes neither stdout
  nor the exit status. It comes after the command's own output, so the command
  that confirms the last doubtful value shows none. Help, `ix version` and
  `ix completion` read no settings and show none.

### Stores that are covered

| Store | After the switch |
|---|---|
| Operating-system keyring | Used as it is on each platform of [FR-079](../secrets/FR-079-os-keyring-coexistence.md) |
| Shared age store on the Linux filesystems and macOS volumes that FR-080 admits | Read as it is, written after takeover |
| Shared age store on XFS, OverlayFS or another macOS volume | Not readable by the Rust `ix` |

For the last row, takeover is refused with `secret_age_unavailable` and changes
nothing. The refusal names the path and the choices: enter the value again into
the keyring with `ix secrets set`, use the credential's environment variable,
move the config root to a filesystem that FR-080 admits, or stay on the last
TypeScript version. No `ix` command exports stored values, so moving to the
keyring needs them entered again.
On macOS, FR-080 also refuses a store that an access control list entry opens to
others. Takeover then returns `secret_permissions_denied` with the path, and
changes nothing. The operator removes the entry and repeats the command.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-204-AC-1 | On a home written by the last npm release, with secrets in the keyring or in an age store that FR-080 admits, the Rust `ix` reads every setting and secret. After takeover it sets and removes a secret, and the last npm release then reads the result. | Test |
| FR-204-AC-2 | A failed or interrupted write leaves the earlier store readable by both. A store that changed after it was read is not overwritten. | Test |
| FR-204-AC-3 | A cluster created by the npm `ix` answers status, stop, start and teardown under the Rust `ix`. | Test |
| FR-204-AC-4 | On a home where the npm `ix` stored `true` for the three settings, with keyring secrets and no takeover, the first built-in command on a terminal and both doctor commands name each setting and its confirming command. Stdout and exit status are unchanged. The same holds where takeover is refused. | Test |
| FR-204-AC-5 | Before takeover, and after installation, update and first run without the command, a write to the shared age store is refused with `secret_shared_age_read_only` and the store is byte-for-byte unchanged. | Test |
| FR-204-AC-6 | With a TypeScript `ix` on `PATH`, takeover is refused with `secret_typescript_ix_present`, also when it is not the first `ix` there. When one is installed after takeover, the next Rust write is refused, and the npm `ix` reads and writes the store. A Rust `ix` that npm installed does not cause a refusal. After `--undo`, Rust writes are refused without a TypeScript `ix` present. | Test |
| FR-204-AC-7 | On XFS, OverlayFS and a macOS volume that FR-080 does not admit, takeover of an existing age store returns `secret_age_unavailable` with the path and the choices. The store is byte-for-byte unchanged and the last npm release still reads it. On an admitted macOS volume, takeover succeeds, and with an access control list entry that allows access it returns `secret_permissions_denied` and changes nothing. | Test |
| FR-204-AC-8 | With a doubtful telemetry value, an eligible command writes no record. After `ix config set telemetry.enabled true` it writes one. After `false`, it writes none and the notice is gone. The doubtful update check and external domain keep their stored effect. | Test |
| FR-204-AC-9 | After a confirmation, a Rust edit to another setting keeps it. A write by the npm `ix` that leaves `true` makes the value doubtful again. A Rust edit to another setting does not confirm a doubtful value. | Test |

## Dependencies

- [Distribution update and parity](./FR-057-distribution-update-and-parity.md)
- [Age write authority during coexistence](../../architecture/ADR-001-rust-ix-host.md#age-write-authority-during-coexistence)

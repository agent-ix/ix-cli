---
id: FR-080
title: "Read the shared legacy age store"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/integration/IT-001"
    type: requires
---

## Description

The Rust age provider shall open the selected legacy age store with read-only authority while npm owns shared writes. npm owns them until a [takeover](../host/FR-204-take-over-shared-state.md).

## Behavior

- The provider shall read the existing X25519 identity `secrets.key` and binary `secrets.d/<plugin>.age` files using an established age implementation. The decrypted payload is a UTF-8 YAML mapping from unqualified secret names to string values. Duplicate keys, invalid types and decryption or decoding failures produce `secret_ciphertext_invalid`.
- The provider shall resolve an untagged plain scalar by the YAML 1.2 core schema that npm uses. Text outside the schema's null, boolean, integer and float forms is a string, including `0b1010`, `-0x1f` and `+0x1`. An escaped lone UTF-16 surrogate decodes to U+FFFD, which is the text npm sends when it encodes that value as UTF-8. A byte order mark (U+FEFF) is an ordinary character after the start of the plaintext, because npm writes it unquoted inside values. One such value leaves the other entries in its namespace readable.
- When the requested entry or its blob is absent in a healthy store, the provider shall return `unset`. When an existing blob has no readable, valid and owner-protected identity, it shall return a typed identity or permissions error. This includes a missing identity when any legacy blob exists. Reads shall create zero directories, keys or blobs.
- The provider shall verify the owner and access restrictions at the file boundary. Unix uses `0700` for the secrets directory and `0600` for files. The inherited setgid bit on a directory grants no access and is accepted. Where Unix mode bits are unavailable, the provider shall verify equivalent owner-only access or refuse. The provider accepts only regular files and directories of the expected kind within the selected root.
- The selected user config root shall belong to the operator and grant no group or other write access. The provider shall refuse any other root with `secret_permissions_denied` and leave its mode unchanged, including a root that an earlier program created as `0775`. Each permission, alias and filesystem refusal shall name the refused path. The operator repairs the mode.
- The host shall resolve symbolic links in the selected user config root once per invocation, before it builds an age store. The resolved path is the canonical user config root for shared age, isolated age and catalog storage. A link above or at the selected root is therefore not an alias. The provider follows zero symbolic links while opening the canonical root and everything below it, and refuses aliases and ambiguous paths with `secret_age_alias`. A root that does not exist yet resolves through its nearest existing ancestor. A link that cannot be resolved receives the same refusal.
- The provider shall need only search permission on a directory above the root. If such a directory cannot be listed, then the provider shall check its case sensitivity by looking up a case variant of the next path component. If the component has no ASCII letters or is absent, then the provider shall refuse the directory with `secret_permissions_denied`.
- The provider shall refuse a filesystem whose access grants or name-resolution rules cannot be checked. Credential storage is supported on the Linux ext family, Btrfs and tmpfs. There the POSIX ACL mask is included in the group mode bits, so a grant beyond the required mode is refused. A case-folded directory and a case variant of the reserved `rust-state/age` root are ineligible.
- When any directory on the path to the store is on XFS or OverlayFS, the provider shall return `secret_age_unavailable` and name the filesystem and the path. XFS is ineligible even if inode flags report no case folding, because the flags omit the volume's ASCII-insensitive feature on some kernels. OverlayFS reports its own type and hides the filesystems of its layers, so the provider cannot establish that no layer is XFS. Both refusals apply to healthy npm stores. The operator can use the operating-system keyring, a credential's declared environment override, the npm entrypoint, or a config root on a supported filesystem.
- A target without a verified access adapter returns `secret_age_unavailable` before opening credentials.
- The `macos-age` feature of `ix-secrets` builds the macOS access adapter, and the `ix` and `ix-auth` executables enable it. On macOS the provider shall admit only a local APFS or HFS+ volume that honors ownership, and shall refuse any directory or file whose extended ACL has an allow entry. Deny entries grant nothing and are accepted. It applies the same owner and mode checks as Linux. Every ancestor of the root must be listable. A case-insensitive volume is admitted: credential names are fixed lowercase names, and the reserved `rust-state/age` root is refused in any case spelling.
- Windows has no access adapter.
- A [takeover](../host/FR-204-take-over-shared-state.md) by the operator transfers the shared writes of one user config root to Rust. The next rule applies to every root without one.
- When any caller requests set or delete on shared age, the age provider shall return `secret_shared_age_read_only` before mutation, even for a missing entry or a store selected through `auto` or an overridden config root. The host shall surface the selected store and the choices of editing with npm, running `ix config takeover` or explicitly selecting isolated Rust age. Any domain action that requires a credential write shall check this authority before its own side effects. [Local bootstrap](../local/FR-053-cluster-lifecycle.md) owns that obligation for `ix local init`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-080-AC-1 | Rust reads the synthetic pinned npm age fixture in two selected roots and reports the expected presence and source. A missing entry and a completely absent store return `unset` and create no files. | Test |
| FR-080-AC-2 | Missing, unreadable, invalid or over-permissioned identities, corrupt binary ciphertext, invalid decrypted YAML, and linked or non-regular objects produce the applicable typed failures. Fixture bytes and permissions are unchanged after the failures. | Test |
| FR-080-AC-3 | Without a takeover, pinned and fallback shared age reject credential mutation at the backend boundary, including a write preflight for an absent entry. The captured bytes, directory entries and backend selection are unchanged. | Test |
| FR-080-AC-5 | For each age mutation, only isolated authority permits the operation to proceed while npm writes the shared store. Shared entry mutations then report a read-only store. After a takeover they proceed. Shared import always reports that explicit isolated selection is required. | Test |
| FR-080-AC-6 | Synthetic Linux fixtures distinguish a masked POSIX ACL from an effective grant and refuse case variants of a selected root inside `rust-state/age` before creating credentials. | Test |
| FR-080-AC-7 | The Linux directory admission check rejects XFS with `secret_age_unavailable` when the casefold inode flag is clear or cannot be obtained. It refuses before traversing children or opening credential files, and the error names the filesystem and the path. | Test |
| FR-080-AC-8 | On a Linux filesystem with directory case folding enabled, selecting a root through a case-folded directory refuses reads and writes with `secret_age_alias` before creating credentials. The refusal is the same when that directory permits search but not listing. | Test |
| FR-080-AC-9 | On a target without a verified access adapter, shared reads and isolated reads, writes, deletes and import return `secret_age_unavailable` and create no files. | Test |
| FR-080-AC-10 | The Linux directory admission check rejects OverlayFS with `secret_age_unavailable` without consulting inode flags. Reads, writes and import in an overlay directory create no files. | Test |
| FR-080-AC-11 | An existing root with a group or other write bit is refused for shared and isolated selection. The diagnostic is `secret_permissions_denied` and names the root, and the root's mode is unchanged. A refused directory or file below the root is named the same way. | Test |
| FR-080-AC-12 | With a selected root that is a symbolic link, and with one below a linked parent, the assembled host reads the npm fixture, imports it and resolves a catalog entry in the same store as the direct path. A link in place of a credential directory or file is still refused as an alias. | Test |
| FR-080-AC-13 | The npm fixture is readable below an ancestor that permits search but not listing, and in a root whose setgid bit npm's directories inherited. Isolated import succeeds in both layouts. | Test |
| FR-080-AC-14 | Every value of a fixture written by the pinned npm backend is read back and imported. The fixture includes strings that resemble numbers, line and paragraph separators, block text, quoted text, byte order marks at the start and inside of a value, and lone surrogates. Plain core-schema numbers, booleans and nulls are refused. | Test |
| FR-080-AC-15 | On macOS, the npm fixture is read, isolated set, read, delete and import succeed on APFS with owner-only modes, and an allow ACL entry on the root, a credential directory or a credential file refuses access with `secret_permissions_denied` while a deny entry does not. | Test |
| FR-080-AC-16 | On macOS, the assembled `ix` host reads the npm fixture, refuses to change it, imports it into the isolated store, and removes the imported credential. | Test |

## Dependencies

- [Age write authority during coexistence](../../architecture/ADR-001-rust-ix-host.md#age-write-authority-during-coexistence)
- [Host and state coexistence](../../integration/IT-001-host-and-state-coexistence.md)
- [YAML 1.2 core schema](https://yaml.org/spec/1.2.2/#103-core-schema)

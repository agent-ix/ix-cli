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

The Rust age provider shall open the selected legacy age store with read-only authority while npm owns shared writes.

## Behavior

- The provider shall read the existing X25519 identity `secrets.key` and binary `secrets.d/<plugin>.age` files using an established age implementation. The decrypted payload is a UTF-8 YAML mapping from unqualified secret names to string values. Duplicate keys, invalid types and decryption or decoding failures produce `secret_ciphertext_invalid`.
- When the requested entry or its blob is absent in a healthy store, the provider shall return `unset`. When an existing blob has no readable, valid and owner-protected identity, it shall return a typed identity or permissions error. This includes a missing identity when any legacy blob exists. Reads shall create zero directories, keys or blobs.
- The provider shall verify the owner and access restrictions at the file boundary. Unix uses `0700` for the secrets directory and `0600` for files. Where Unix mode bits are unavailable, the provider shall verify equivalent owner-only access or refuse. The provider accepts only regular files and directories of the expected kind within the selected root. Aliases and ambiguous paths receive a typed refusal.
- The provider shall refuse a filesystem whose effective access grants or name-resolution rules cannot be checked. On supported Linux filesystems the POSIX ACL mask is included in the group mode bits, so a grant beyond the required mode is refused. A case-folded directory and a case variant of the reserved `rust-state/age` root are ineligible. Linux XFS is ineligible even if inode flags report no case folding. A target without a verified effective-access adapter returns `secret_age_unavailable` before opening credentials.
- When any caller requests set or delete on shared age, the age provider shall return `secret_shared_age_read_only` before mutation, even for a missing entry or a store selected through `auto` or an overridden config root. The host shall surface the selected store and the choices of editing with npm or explicitly selecting isolated Rust age. Any domain action that requires a credential write shall check this authority before its own side effects.
- For `ix local init`, when the bootstrap credential broker needs to provision or reconfigure a stored registry credential, it shall check write authority before prompting or publishing the credential. If shared age refuses, bootstrap may record read-only preflight observations and shall stop before kind cluster creation, Kubernetes reconciliation, release deployment and administrator seeding.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-080-AC-1 | Rust reads the synthetic pinned npm age fixture in two selected roots and reports the expected presence and source. A missing entry and a completely absent store return `unset` and create no files. | Test |
| FR-080-AC-2 | Missing, unreadable, invalid or over-permissioned identities, corrupt binary ciphertext, invalid decrypted YAML, and linked or non-regular objects produce the applicable typed failures. Fixture bytes and permissions are unchanged after the failures. | Test |
| FR-080-AC-3 | Pinned and fallback shared age reject credential mutation at the backend boundary, including a write preflight for an absent entry. The captured bytes, directory entries and backend selection are unchanged. | Test |
| FR-080-AC-4 | A recording `ix local init` bootstrap fixture requires stored registry credential setup with shared age selected. The credential broker returns `secret_shared_age_read_only` and publishes no credential. The bootstrap records no kind creation, Kubernetes mutation, release deployment or administrator seed. A wired host acceptance run observes the same refusal before mutation through the native route. | Test |
| FR-080-AC-5 | For each age mutation, only isolated authority permits the operation to proceed. Shared entry mutations report a read-only store and shared import reports that explicit isolated selection is required. | Test |
| FR-080-AC-6 | Synthetic Linux fixtures distinguish a masked POSIX ACL from an effective grant and refuse case variants of a selected root inside `rust-state/age` before creating credentials. On a case-folded filesystem, selecting a root through a case-folded directory refuses before creating credentials. | Test |
| FR-080-AC-7 | The Linux directory admission check rejects XFS with `secret_age_unavailable` when the casefold inode flag is clear or cannot be obtained. It refuses before traversing children or opening credential files. | Test |

## Dependencies

- [Age write authority during coexistence](../../architecture/ADR-001-rust-ix-host.md#age-write-authority-during-coexistence)
- [Host and state coexistence](../../integration/IT-001-host-and-state-coexistence.md)

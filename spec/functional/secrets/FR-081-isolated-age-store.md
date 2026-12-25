---
id: FR-081
title: "Mutate an explicitly selected isolated age store"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/integration/IT-001"
    type: requires
---

## Description

The Rust age provider shall publish writes and explicit legacy imports only in the operator-selected, isolated Rust age store.

## Behavior

- `IX_AGE_STORE=isolated` in the operator's invocation environment shall select the Rust age store for the selected user config root. An absent or empty selector selects shared age. Any other selector returns `secret_age_selection_invalid` when an age operation is requested. The backend mode remains governed by [FR-078](./FR-078-resolve-declared-credentials.md). YAML, project settings, manifests and the legacy entrypoint have no authority to select Rust write access.
- The host shall derive the isolated destination from the canonical user config root defined by [FR-080](./FR-080-shared-age-store.md) and the fixed Rust-managed suffix `rust-state/age/legacy`. The backend shall reject destinations, staging paths and credential files that alias the shared store, escape their admitted roots or alias another store. A config-root override equal to or nested inside the reserved Rust age directory is invalid for age operations. Root selection and read-only operations create zero files. The isolated store uses the shared age format and owner-only permissions.
- The backend shall serialize set, delete and import with one bounded writer lock per isolated store outside the publication directory. First set stages the identity and initial blob, then publishes a complete store. Subsequent edits read, validate and replace one namespace map within the same lock. Deleting the last entry removes its blob and retains the identity. Deleting an absent entry creates neither an identity nor a blob. Contention beyond the deadline returns `secret_age_busy`.
- When the operator invokes `ix secrets age import` with isolated selection, the provider shall validate a quiesced shared source and stage every existing encrypted namespace before publication. It shall verify file types, permissions, identity, ciphertext and mappings, and detect observed source changes before publication. It shall preserve every validated entry, including those whose plugin is currently unregistered, and encrypt the destination under a fresh identity. A missing source, malformed or changing source, or already initialized destination returns a typed refusal. Import does not change the backend mode or persist the invocation's selector.
- The backend shall publish the initial set or import atomically into an unpublished destination while holding the writer lock, with no overwrite of an existing store. Before publication, refusal, write error and interruption leave the old published state intact. Staging paths remain private and ineligible for reads. Recovery of abandoned staging data is limited to positively identified stages under the writer lock. When the final publish succeeded but durability cannot be confirmed, the provider shall return `secret_age_commit_unconfirmed` with a check-current-state recovery action. Shared identity and ciphertext bytes are preserved on all Rust paths.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-081-AC-1 | Explicit selection plus a first set publishes readable isolated state with owner-only access. Without the selector the same write receives the shared-store refusal. Invalid selectors and alias fixtures publish zero credential state. | Test |
| FR-081-AC-2 | Controlled concurrent first writes and later edits retain all successful changes with one identity. A concurrent import and first write cannot overwrite the winner. Lock timeout, injected pre-publication failure and interruption preserve the prior readable snapshot. The next writer can proceed after abandoned staging is recovered. | Test |
| FR-081-AC-3 | Explicit import copies the complete value set from a synthetic multi-namespace legacy fixture under a fresh isolated identity. Byte comparisons preserve the source. Missing, corrupt, insecure, changing and occupied cases leave the prior destination and source bytes intact. | Test |
| FR-081-AC-4 | Delete of a missing isolated entry yields already absent and creates no credential files. Removing the last populated value leaves the identity usable. An injected post-publish durability failure yields the distinct unconfirmed code and a subsequent read identifies the visible state without retrying the write. | Test |
| FR-081-AC-5 | With no operator selector, an assembled-host write to age receives the shared-store refusal under a config-root override or project YAML that claims isolated selection. | Test |

## Dependencies

- [Age write authority during coexistence](../../architecture/ADR-001-rust-ix-host.md#age-write-authority-during-coexistence)
- [Host and state coexistence](../../integration/IT-001-host-and-state-coexistence.md)

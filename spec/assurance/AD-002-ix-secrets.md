---
id: AD-002
title: "IX secrets crate design"
type: ArchitectureDescription
status: proposed
owner: "IX CLI architecture"
system: "Agent IX CLI"
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-001"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-001"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-079"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-081"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-082"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-083"
    type: realizes
---

# IX secrets crate design

## System Boundary

`ix-secrets` owns credential qualification, value resolution, backend selection, legacy keyring identity and age storage. A consumer supplies the user roots, typed backend policy, admitted declarations and an environment reader. The crate depends on `ix-cli-kit` credential primitives and an established age library. A library consumer can configure it without linking IX argument parsing, UI, marketplace, or project settings.

The native host reads backend mode and roots from `ix-config`, admits declarations, and supplies the operator-controlled age selector. It composes the shared UI and the credential provider. It owns the `CatalogCredentialLookup` implementation and consumes the existing marketplace `CatalogSource`, `CatalogCredentialRef`, `HttpsEndpoint` and `CatalogAuthorization` types. Catalog registry and transport remain in `ix-marketplace`. Built-in local, tunnel and optional service login routes consume narrowly scoped credential operations. The module grant broker owns its own admission and isolated scope under [ADR-001](../architecture/ADR-001-rust-ix-host.md).

## Views

| Interface owner | Inputs and responsibility |
|---|---|
| `ix-config` | Validated `core.secretsBackend` and invocation roots, with provenance. Its snapshot carries only settings and references. |
| `ix-secrets` | A validated address distinguishing a legacy ID from a credential in an admitted Rust scope, plus declarations and a typed storage policy. Resolves a value, checks presence, sets, deletes or imports through explicit capabilities. |
| `ix-cli-kit` | Reuse `SecretValue`, `Presence`, `DeleteStatus` and the OS `CredentialBackend` seam. Map typed kit errors into `ix-secrets` errors. Preserve IX source labels and environment rules at the IX policy boundary. |
| Native host | Checks catalog registration authority, issues scoped storage requests and turns the redacted value into one sensitive `CatalogAuthorization`. Owns argument validation, terminal prompts, report rendering and outcome mapping. |
| `ix-marketplace` | Calls `CatalogCredentialLookup` for the exact private registration, verifies transport policy and owns one request's authorization header. |

Each invocation starts with no backend selected. Explicit and environment values can resolve in that state. The first storage operation selects the backend and records the probe result. The selection is then fixed through the rest of the invocation. A failed readiness check remains a typed failure for that selection. Storage status and `which` drop secret values within the backend boundary and return presence and source only.

The dependency-free policy takes typed observations and returns a decision. The invocation publishes the first decision once, including a failed readiness check. Pinned age performs zero keyring probes, pinned keyring failure performs zero age validation, and only auto with a failed initial probe can carry a keyring fallback reason. The age mutation boundary requires isolated authority for preflight, entry mutation and import. A private catalog authorization requires both exact equality with a current user registration and equality with its private credential reference. Filesystem validation, registry visibility, synchronization, encryption and network I/O remain adapter responsibilities.

| Failure class | Typed result and repair |
|---|---|
| Expected absence | `None` for value lookup, `Absent` for status and `AlreadyAbsent` for delete. |
| Request and policy | Stable codes include `secret_id_invalid`, `secret_undeclared`, `secret_environment_invalid`, `secret_environment_override`, `secret_age_selection_invalid` and `secret_shared_age_read_only`. The report identifies the valid ID, relevant setting, or operator action using safe metadata. |
| Keyring | Distinguish `secret_keyring_locked`, `secret_keyring_unavailable` and `secret_keyring_failed`. Retry after the operator restores access to the same store. |
| Age reads and admission | Distinguish `secret_identity_missing`, `secret_identity_unreadable`, `secret_identity_invalid`, `secret_permissions_denied`, `secret_ciphertext_invalid`, `secret_age_alias`, `secret_age_limit` and `secret_age_unavailable`. Report the affected store with restoration or permission repair guidance. |
| Age writes and import | Distinguish `secret_age_busy`, `secret_age_source_missing`, `secret_age_source_changed`, `secret_age_destination_occupied`, `secret_age_write_failed`, `secret_age_interrupted` and `secret_age_commit_unconfirmed`. Preserve the published state on pre-publish failures. For an unconfirmed commit, read the active store before any retry. |
| Catalog lookup | Carry the underlying typed reason at the internal boundary. Return the catalog contract's `catalog_credential_unavailable` at transport with one safe repair action. |

Use a crate-owned `Copy` code catalog and `thiserror` envelope. Sanitize diagnostics at the adapter boundary because filesystem, YAML, OS and HTTP errors can include input data. The host reports a single credential failure through the terminal session that owns the invocation. For malformed secrets routes, suppress parser echoes of unrecognized argument text. The only argument-bearing types here carry identifiers and modes. The credential wrapper is redacted in debug output and has no display or serialization. Clear temporary plaintext owned by age decoding, staging preparation and masked input as soon as the operation releases it. Hold identity bytes, decrypted text and encoded text in one allocation of sufficient size, because clearing a grown buffer misses the allocations it replaced. The YAML parser's internal scalar buffers are outside this guarantee.

## Decisions

The design keeps shared age reads compatible with npm, gives Rust sole write authority over an isolated destination, and scopes private catalog credentials to exact operator registrations.

### Authority and migration

Carry separate shared-read and isolated-write capabilities. Two capabilities make the authority distinction checkable below the CLI and for domain callers. An `age-file` backend remains age for both capabilities. An operator can pin `IX_SECRETS_BACKEND=age-file` with `IX_AGE_STORE=isolated` to use the isolated store even when the keyring is healthy. `ix secrets age import` uses the isolated destination explicitly without a keyring probe. After import, the operator selects the same mode for subsequent use. Provisioning writes only Rust state.

Use the selected user root's `rust-state/age` directory as the Rust age boundary. Its `legacy`, `catalog` and `module` stores hold independent identities and blobs in the age format. Use a private parent and same-filesystem stage. The host resolves links in the selected root once and passes the canonical root to every age store. The adapter then follows no links, so a link swapped in after resolution is refused. Admit directories and object handles by ownership, type and canonical containment. Reject symlink or hardlink aliases among credential objects and validate opened handles before use. The Linux adapter uses handle-relative filesystem operations and atomic no-clobber publication. It recognizes the ext filesystem family, Btrfs and tmpfs for POSIX access checks. It refuses other filesystem types for credentials and does not traverse a directory reported as case-folded. The Linux adapter refuses XFS before traversing its directories because an inode flag check cannot establish the absence of the volume's ASCII-insensitive feature. It refuses OverlayFS for the same reason: the overlay reports its own type, and a container cannot see which filesystem backs each layer. A container whose root filesystem is an overlay therefore uses the keyring or environment overrides. macOS mode bits alone cannot establish effective access when extended ACLs apply. The macOS adapter therefore also refuses any extended ACL allow entry, reading ACLs through the safe `exacl` interface. The `ix` and `ix-auth` executables enable it through the `macos-age` feature. Windows and other targets without a verified effective-access adapter return `secret_age_unavailable` before opening credentials. Bound content before parsing or decrypting and reject oversized data explicitly. The limits are 4 KiB for the identity, 16 MiB each for encoded and decoded blobs, 1024 namespaces and 256 MiB encoded total per import, and five seconds of writer lock acquisition.

Restoring XFS support requires a safe reader for `XFS_IOC_FSGEOMETRY` on the opened directory handle. Verify the kernel and geometry version report `XFS_FSOP_GEOM_FLAGS_DIRV2CI` reliably before treating a clear flag as evidence. Require native fixtures for both ordinary and ASCII-insensitive XFS volumes and keep the refusal on unavailable or ambiguous results. [XFS filesystem geometry manual](https://manpages.debian.org/unstable/xfslibs-dev/ioctl_xfs_fsop_geometry.2.en.html#FILESYSTEM_FEATURE_FLAGS)

For the isolated store, order each mutation as `Lock → Validate → Stage → Publish → Release`. Use an OS-backed exclusive lock with a stable lock file outside the publication directory and release on writer exit. Sync staged data before publication. First write and import use a single no-clobber publication of the complete store. Existing-store mutations publish a complete namespace replacement or unlink the last-entry blob. Sync the parent directory after publishing where supported and distinguish errors after the commit point. Read-only access uses a complete published directory and complete blob file. A corrupt or incomplete published store requires repair and is ineligible for first-write initialization.

For import, rely on operator quiescence because legacy age has no shared Rust writer lock. Compare the source identity, namespace inventory and blob observations before committing to detect source changes during import. Validate all blobs and re-encrypt their entries in a private stage. The destination lock and no-clobber publication govern competing Rust writers. All source access is read-only. A reader always observes either the absent destination or the complete published snapshot.

### Exact catalog binding

The host revalidates each authorization request against the current user registration, then derives the credential address using a versioned, domain-separated hash of length-delimited canonical tuple components. Include the platform's lossless canonical user-root representation to distinguish user registries. Use the same address derivation for the management routes and the transport adapter. The opaque address fits existing backend key limits. Put catalog values in a dedicated keyring service or the isolated catalog age store, so ordinary legacy IDs and encrypted legacy imports cannot supply catalog authorization. Shared legacy age has no catalog write authority. The registered reference never enters secret-value resolution as a generic legacy credential or environment binding.

The address prevents source changes from reusing old tokens without operator provisioning. Keeping a stable address for an identical tuple permits re-registration to recover the previous credential. An operator can remove the value with `ix secrets rm <namespace/key>` while the binding is registered. The transport consumes the token only after the host verifies the complete tuple and obtains the matching value. Supported HTTPS reads refuse all redirects and keep authorization inside the transport adapter.

Private catalog snapshots bind the registered source ID, publisher, credential reference and a digest of the canonical HTTPS locator without storing the locator. An older snapshot containing a private locator is a cache miss. The existing public snapshot format remains readable.

### Verification

Use traced public API tests with counting and fault-injecting port implementations, temp directories, synthetic credentials and a process/network recorder. Validate the checked-in public npm fixture and an isolated multi-namespace fixture through the real age adapter. Assert source bytes, permissions, publication state, reference boundaries and unchanged records after injected failures. Exercise the keyring mapping in provisioned per-platform test stores using the pinned npm binding in both directions. Drive PTY input, assembled routes, and the two-output-stream contract through the native binary. Tests use no real user keyring, private catalog, installed downstream CLI, or live secret.

The pure decisions in `crates/ix-secrets/src/policy.rs` have finite proofs in `crates/ix-secrets/verification`. The Kani harness compiles that exact source. It has no loops, so no unwinding bound applies.

| Decision | Proved domain | Evidence outside the proof |
|---|---|---|
| Initial and recorded backend selection | All three modes, probe and validation success or failure with any 64-bit error identity, and every recorded result shape | Session tests count real probe and operation calls through a fake keyring. |
| Age write authority | All eight combinations of selection, recorded writer and mutation. `shared-age.fsl` states the same truth table independently. | Session and age tests exercise the record and runtime `PATH` guard, compare store bytes and check for an absent root. |
| Catalog authorization | Present or absent registration and private reference, with any 32-bit values standing for the user root, source ID, publisher, endpoint and reference | Host tests read the actual registry, extract the private reference and count credential operations for absent, stale and unequal registrations. |

The proofs do not cover filesystem, keyring, D-Bus, network or operating-system behavior.

## Risks

| Risk | Owner and decision point |
|---|---|
| The kit's Windows target is explicit and could differ from the npm binding. Linux collection or attribute mapping and macOS access policy also need platform evidence. | Secrets implementation owner verifies the actual item in [FR-079](../functional/secrets/FR-079-os-keyring-coexistence.md) before declaring platform parity. |
| Filesystem authority checks and atomic publication primitives differ across platforms. | Secrets implementation owner verifies owner-only access, alias refusal and interruption on supported targets before enabling writes there. |
| A concurrently active npm writer can defeat assertions of a coherent cross-file import snapshot when its changes are unobservable between reads. | The operator quiesces legacy writers through import. The implementation checks for observed changes and refuses publication on mismatch. |
| Existing catalog references can be ambiguous for native management if two private registrations use the same name. | Host binding rejects ambiguous management. The catalog and secrets integration verifies the exact typed registry and provider port during the wiring stage. |

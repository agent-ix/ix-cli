---
id: ADR-002
title: "Deliver opt-in operation telemetry locally"
type: ADR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-001"
    type: relates_to
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-087"
    type: realizes_requirement
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-088"
    type: realizes_requirement
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-089"
    type: realizes_requirement
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-090"
    type: realizes_requirement
---

# Deliver opt-in operation telemetry locally

## Status

Accepted for implementation. [AGE-2341](https://linear.app/agent-ix/issue/AGE-2341)

## Context

The native host already selects canonical operations, renders separate result and diagnostic streams, and resolves credentials in the providers that consume them. It needs opt-in observations that preserve those boundaries. The credential acceptance gap is an assembled-host proof under an injected failure that contains secret material before sanitization. [Rust host architecture](./ADR-001-rust-ix-host.md) · [AGE-2367](https://linear.app/agent-ix/issue/AGE-2367)

## Decision

### Consent and invocation lifecycle

The host reads inherited `IX_TELEMETRY` once as a native string. This is an explicit per-process operator override. Resolve one telemetry root from inherited `XDG_CONFIG_HOME` or, if unset or empty, inherited `HOME`. A selected relative value or missing absolute home produces no root. This authority lookup does not consult the account database or resolve a path against the working directory. When the override is absent, accept a YAML boolean `true` at `telemetry.enabled` only when `rust-state/confirmed-core.json` confirms the exact revision of `config.yaml`. Use the config crate's 1 MiB read limit for both files. A missing root disables file-backed consent and local publication. Exact inherited `true` still authorizes a root-independent injected exporter. [Consent contract](../functional/host/FR-087-operator-telemetry-consent.md)

On Linux and macOS, walk the absolute path using directory handles and no-follow opens. Require traversed directories to be owned by the effective user or root and disallow group or other write access, except on sticky directories such as `/tmp` where each next directory also passes those checks. Require the selected `ix` directory to be owned by the effective user and non-writable by group or others. Check both open files for a single link, a regular file type, effective-user ownership and owner-only access before reading. Require the confirmation record to have mode `0600`. Open candidates without blocking on a FIFO. Check that the opened files stayed stable throughout the paired read. A platform adapter adds the checks that mode bits cannot express. Windows and other targets have no file-backed authority or shipped local sink.

The Rust writer stamps a fresh YAML comment on every settings revision that carries confirmations. The confirmation record binds its settings to the digest and modification time of the staged YAML, then the writer publishes the YAML. The comment differentiates writes that serialize the same settings and ensures the npm serializer drops the Rust revision. An interrupted publication or a later change to the settings bytes leaves a record that cannot match those settings. [Confirmation contract](../functional/host/FR-204-take-over-shared-state.md)

On Linux, consent, the local sink and the age backend share one filesystem admission rule in `ix-secrets`. It admits the ext family, Btrfs and tmpfs. It refuses XFS and OverlayFS anywhere on the path, so a home directory on either one has no file-backed consent and no local record. [Filesystem admission rationale](../assurance/AD-002-ix-secrets.md)

On macOS, the adapter admits APFS and HFS. It reads the access control list of every traversed directory and opened file and refuses any entry that allows access, because such an entry can grant what the mode bits deny. Entries that only deny access, such as the system's protection of the home directory, are accepted. The list is read by the handle's current path, and the adapter confirms that the path still names the opened object. Name lookup may be case-insensitive: the adapter uses fixed names and checks the object it opened.

| Invocation state | Transition and effect |
|---|---|
| Ineligible, offline or disabled | No operation timer, event, delivery worker or exporter initialization. A disabling environment value bypasses root inspection. When the file is the only potential authority, the CLI permits at most 50 ms for an initial read-only check and treats expiration as disabled. |
| Authorized on entry | Start a monotonic timer before dispatch. Keep the original authority and hold at most one observation in memory. |
| Completion | Determine the final process outcome, including a stream write failure, and start the 50 ms delivery window. The worker rechecks the original authority immediately before exporter admission and reopens the file-backed source so removal, replacement and permission changes are observable. |
| Withdrawal observed before admission | Drop the observation and close the invocation's delivery opportunity. The library also accepts explicit withdrawal from its trusted caller. |
| Export admitted | Attempt delivery once within the remaining window. A later invocation starts with a fresh consent decision and can publish only its own observation. |
| Export failed or window expired | The caller ends its telemetry wait and returns the predetermined status with the command streams intact. Expiry forfeits the pending observation. |

The inherited override stays in force for that process. An operator can change it for the next invocation. File changes take effect at the next authority check. A completed local record stays until the operator removes it or a later authorized invocation replaces it. [Delivery contract](../functional/host/FR-089-consent-bound-telemetry-delivery.md)

### Shared event and export API

Place `OperationEvent`, the closed operation and duration types, the consent-bound event API and the exporter interface in public workspace crate `ix-telemetry`. Keep config roots, parser, worker lifetime and filesystem adapters in the native host. The library takes a trusted caller's consent decision and recheck, a monotonic measurement and the final typed outcome. Exporters receive the shared event alone. The shared crate owns the operation catalog. A new entry is a reviewed change to that catalog. [Event contract](../functional/host/FR-088-allowlisted-operation-events.md)

| Serialized field | Values |
|---|---|
| `operation` | `config`, `secrets`, `marketplace_sources`, `marketplace_search`, `marketplace_refresh`, `marketplace_index`, `update`, `doctor`, `elements`, `module_authoring`, `module_lifecycle`, `module_authority`, `module_command`, `local_deployment`, `local_cluster`, `local_ephemeral`, `local_identity`, `tunnel` and `flow_verify`. Source add, list and remove share `marketplace_sources`. `search` and `marketplace search` share `marketplace_search`. The refresh command and searches with `--refresh` use `marketplace_refresh`. `module new`, `validate`, `test` and `package` share `module_authoring`. `install`, `link`, `uninstall`, `rollback`, `modules` and `modules repair`, `pin` and `unpin` share `module_lifecycle`. `modules authority`, `grant` and `revoke` share `module_authority`. A command contributed by an installed module uses `module_command` without the module's name. `local init`, `up`, `halt`, `list` and `refresh` share `local_deployment`, `local status` and `local cluster` share `local_cluster`, `local ephemeral run` and `cleanup` share `local_ephemeral`, and `local auth` and `local admin-reset` share `local_identity`. Standalone workflow verification uses `flow_verify`. |
| `duration_bucket` | `under_10ms`, `10_to_99ms`, `100_to_999ms`, `1_to_9s`, `10s_or_more`. Boundaries are 10 ms, 100 ms, 1 s and 10 s, with each exact boundary in the higher bucket. |
| `outcome` | The stable `ix-cli-kit::Outcome` spellings `ok`, `partial`, `refused`, `invalid` and `internal`. Observe the final status after rendering. A route that ends with another status, such as a passthrough child's own exit code, produces no event. Nor does a failure status of the command that `local ephemeral run` starts, even where its number matches an outcome. |

The native host maps canonical selections to identifiers once and suppresses every invocation that selects offline execution. For a standalone consumer, `ix-flow verify <run-id>` supplies its own trusted consent decision, starts a scoped measurement for `FlowVerify`, and completes it with the typed outcome of verification. After rechecking consent it can submit the event to its own exporter. The run ID, workflow definition and state directory stay with the verifier.

A module that implements the [`ix-module`](https://github.com/agent-ix/ix-module) structured protocol uses the same types. It measures `ModuleCommand` and completes the measurement with the `TerminalReport` it sends to the host. The library reads the report status alone, and the host maps structured reports to outcomes with the same function. The module owns its consent decision and exporter: the structured protocol carries neither, and the host's environment allowlist is unchanged. Integration fixtures in `ix-telemetry` exercise both consumer flows through the published API with an in-memory sink.

A caller-supplied exporter reports a typed result from one bounded attempt, without retries or independent work that outlives the caller. SDK consumers arrange execution and time limits for their own exporter. Native IX independently enforces its CLI deadline for both shipped and injected exporters.

### CLI shutdown

After fixing command output and status, the host uses one in-process worker for consent revalidation, initialization and delivery. The calling thread waits for a terminal result only for the time remaining in a single 50 ms monotonic budget. Worker creation failure, a closed completion channel or any failure result ends the wait immediately. At expiry the calling thread returns its predetermined status without joining the worker. The worker has no command streams, command locks or child processes. The operating system controls process termination and reaping. On Linux, uninterruptible kernel I/O can delay both after the calling thread returns.

The worker checks expiry before exporter initialization, before entering export and again at publication admission. Work that has passed a check can finish that step, including a rename already admitted when the deadline expires. An expired worker cannot start the next step. A controlled clock verifies the caller's wait budget. In a separate subprocess fixture, an interruptible barrier stalls the worker at exporter initialization and before the shipped sink publishes. The fixture observes process exit without releasing the barrier. [Delivery contract](../functional/host/FR-089-consent-bound-telemetry-delivery.md)

### Shipped local exporter

Publish to `<default telemetry root>/telemetry/operation.json` if the selected root is available. Create missing directories through the verified path only after admission. Restrict the telemetry directory to the effective user with mode `0700` and its regular files to `0600` and one link. Open and validate relative to verified directory handles, and refuse unsafe existing entries.

Serialize at most 256 bytes before opening the destination. Take a nonblocking, handle-relative writer lock, write one fixed `operation.pending` file and publish it by same-directory atomic rename. The lock serializes concurrent writes. A contending invocation drops its event. Normal readers open `operation.json` only. A crash or timed-out worker before rename can leave the prior published record plus one private staging file with up to 256 bytes of partial or complete event data. A disabled run performs no cleanup. The next authorized writer discards the abandoned stage under the lock before preparing its own event. The operator can also remove the stage. Test the on-disk state immediately after interruption and before any later authorized write.

### Verification boundaries

Drive the production parser, dispatcher, credential adapter, diagnostics and delivery boundary through the assembled host. For the credential route, inject a synthetic backend reply containing distinguishable credential and diagnostic sentinels before the adapter's existing typed conversion. A private test driver or isolated backend service can supply the reply. Assert that the backend provided the tainted reply and that the enabled exporter received the expected failure event. Compare human and JSON diagnostics, result bytes and exit status with disabled, revoked and failed delivery. Read the local sink's record as a second observation of serialization. [Credential redaction contract](../functional/host/FR-090-credential-failure-telemetry-redaction.md)

For private catalog redaction, drive `marketplace refresh` through the assembled native host with the provisioned source-bound credential and loopback TLS fixture. Confirm one request to the exact registered endpoint with the exact synthetic authorization header. Respond with HTTP 403 and a distinct body sentinel. Assert `catalog_fetch_failed`, status `refused` and the `marketplace_refresh` event with outcome `refused` before checking outputs for authorization, locator, publisher and response body. The diagnostic may report the registered source ID under the catalog provenance contract. The event excludes that ID. Compare the selected source's prior snapshot byte for byte and repeat from a cold cache to confirm no publication. Existing valid cache records can contain their declared source and publisher metadata. [Private catalog authorization](../functional/secrets/FR-083-source-bound-catalog-credentials.md) · [Catalog provenance](../functional/catalog/FR-073-catalog-search-and-cache.md)

## Consequences

The host can record which approved operation family ran, its duration range and its final outcome. The local destination retains one published event and may retain one private stage after interruption. The native host and future SDK consumers can use the same event type and inject an exporter under their own trusted composition.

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

Proposed for design review. [AGE-2341](https://linear.app/agent-ix/issue/AGE-2341)

## Context

The native host already selects canonical operations, renders separate result and diagnostic streams, and resolves credentials in the providers that consume them. It needs opt-in observations that preserve those boundaries. The credential acceptance gap is an assembled-host proof under an injected failure that contains secret material before sanitization. [Rust host architecture](./ADR-001-rust-ix-host.md) · [AGE-2367](https://linear.app/agent-ix/issue/AGE-2367)

## Decision

### Consent and invocation lifecycle

The host reads inherited `IX_TELEMETRY` once as a native string. This is an explicit per-process operator override. When the variable is absent, resolve the default user file independently of invocation roots and read its top-level `telemetry.enabled` YAML boolean. `core` denotes the namespace of `config.yaml`. Use the config crate's default path conventions and file size bound of 1 MiB. Relative roots disable file-backed consent. [Consent contract](../functional/host/FR-087-operator-telemetry-consent.md)

For Linux and macOS, walk the absolute path using directory handles and no-follow opens. Require traversed directories to be owned by the effective user or root and disallow group or other write access, except on sticky directories such as `/tmp` where each next directory also passes those checks. Require the selected `ix` directory to be owned by the effective user and non-writable by group or others. Check the open consent file for a single link, a regular file type, effective-user ownership and owner-only access before reading. Account for platform access controls that can grant extra rights beyond mode bits. Open candidates without blocking on a FIFO. A filesystem adapter that cannot establish these protections has no file-backed authority.

| Invocation state | Transition and effect |
|---|---|
| Ineligible, offline or disabled | No timer, event or exporter initialization. Resolving file-backed consent is read-only. |
| Authorized on entry | Start a monotonic timer before dispatch. Keep the original authority and hold at most one observation in memory. |
| Completion | Resolve the final process outcome, including a stream write failure, and check the original authority immediately before exporter admission. Reopen the file-backed source so removal, replacement and permission changes are observable. |
| Withdrawal observed before admission | Drop the observation and close the invocation's delivery opportunity. The library also accepts explicit withdrawal from its trusted caller. |
| Export admitted | Attempt delivery once. An in-progress attempt may finish. A later invocation starts with a fresh consent decision and cannot replay observations. |

The inherited override stays in force for that process. An operator can change it for the next invocation. File changes take effect at the next authority check. A completed local record stays until the operator removes it or a later authorized invocation replaces it. [Delivery contract](../functional/host/FR-089-consent-bound-telemetry-delivery.md)

### Shared event and export API

Place `OperationEvent`, the closed operation and duration types, the invocation delivery logic and the exporter interface in public workspace crate `ix-telemetry`. Keep config roots, parser and filesystem adapters in the host and config boundary. The library takes a trusted caller's consent decision and recheck, a monotonic measurement and the final typed outcome. Exporters receive the shared event alone. The proposed public contract is the basis for later SDK wiring. [Event contract](../functional/host/FR-088-allowlisted-operation-events.md)

| Serialized field | Values |
|---|---|
| `operation` | `config`, `secrets`, `marketplace_sources`, `marketplace_search`, `marketplace_refresh`, `marketplace_index`. Source add, list and remove share `marketplace_sources`. `search` and `marketplace search` share `marketplace_search`. The refresh command and searches with `--refresh` use `marketplace_refresh`. |
| `duration_bucket` | `under_10ms`, `10_to_99ms`, `100_to_999ms`, `1_to_9s`, `10s_or_more`. Boundaries are 10 ms, 100 ms, 1 s and 10 s, with each exact boundary in the higher bucket. |
| `outcome` | The stable `ix-cli-kit::Outcome` spellings `ok`, `partial`, `refused`, `invalid` and `internal`. Observe the final status after rendering. The initial allowlist covers native routes with this outcome vocabulary. |

Map the canonical selection to the event identifier once. Apply offline gating to routes that accept `--offline`. Tests use lazily constructed recording or failing exporters through the host's ordinary execution and diagnostics boundary. A caller-supplied exporter must return from a single bounded attempt and report a typed disposition. The API calls the exporter directly without a worker, retry loop or timer around caller code.

### Shipped local exporter

Publish to `<default user config root>/telemetry/operation.json`. Create missing directories through the verified path only after admission. Restrict the telemetry directory to the effective user with mode `0700` and its regular files to `0600` and one link. Open and validate relative to verified directory handles, and refuse unsafe existing entries. This target is fixed and independent of the command's configuration root.

Serialize the bounded event before opening the destination. Take a nonblocking, handle-relative writer lock, write one fixed staging file and publish it with an atomic rename within the same directory. The lock serializes concurrent writes. A contending invocation drops its event. A failed preparation preserves the prior complete record. A later authorized writer may clear an abandoned staging file under the lock and can publish only its own event. Local filesystem calls run synchronously and are subject to the filesystem's syscall behavior. Any initialization or write failure remains local to telemetry.

### Verification boundaries

Drive the production parser, dispatcher, credential adapter, diagnostics and delivery boundary through the assembled host. For the credential route, inject a synthetic backend reply containing distinguishable credential and diagnostic sentinels before the adapter's existing typed conversion. A private test driver or isolated backend service can supply the reply. Assert that the backend provided the tainted reply and that the enabled exporter received the expected failure event. Compare human and JSON diagnostics, result bytes and exit status with disabled, revoked and failed delivery. Read the local sink's record as a second observation of serialization. [Credential redaction contract](../functional/host/FR-090-credential-failure-telemetry-redaction.md)

Use the isolated private catalog fixture to exercise a provisioned synthetic authorization and private locator through a failing native invocation. Check the typed diagnostic, expected transport effects and cache state before scanning streams, event and cache for sentinels. The catalog registration view follows its existing output contract. [Private catalog authorization](../functional/secrets/FR-083-source-bound-catalog-credentials.md)

## Consequences

The host can record which approved operation family ran, its duration range and its final outcome. Local retention is one event. The host and future SDK consumers can share the same Rust event type and inject an exporter under their own trusted composition. Network delivery and changes to downstream installs are outside this delivery.

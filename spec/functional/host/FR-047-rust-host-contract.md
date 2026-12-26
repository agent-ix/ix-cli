---
type: FR
id: FR-047
title: "Rust IX host contract"
---

## Description

The Rust IX host shall compose the shipped IX command surface and explicitly activated extensions using [ADR-001](../../architecture/ADR-001-rust-ix-host.md). The ADR specifies ownership, migration behavior, provider resolution and module trust.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-047-AC-1 | The Rust binary is independently runnable alongside the npm entrypoint. Its base route inventory and alias targets match the pinned compatibility fixtures, with service login and flow available only through their enabled providers. | bdd-spec-by-example |
| FR-047-AC-2 | Help, version, completion and unrelated local commands work with an absent or invalid optional installation. An unknown command returns the kit's reserved command-not-found status, an invalid known invocation returns the kit's Invalid outcome, and an inactive reserved provider prints its name and activation instructions with Refused. | bdd-spec-by-example |
| FR-047-AC-3 | Rust reads and atomically edits legacy YAML using the configured root, scalar precedence and compatible lock. It preserves untouched namespaces and schema-permitted extra keys. A targeted edit that encounters an unknown key in a strict namespace reports the field and leaves the original file byte-for-byte intact. | bdd-spec-by-example |
| FR-047-AC-4 | Rust reads baseline keyring entries on each supported platform, and baseline age blobs on the targets and filesystems that [FR-080](../secrets/FR-080-shared-age-store.md) admits. Elsewhere, including XFS and OverlayFS, age access is refused with a typed diagnostic that names the cause and the store is left unchanged. Without a [takeover](./FR-204-take-over-shared-state.md), Rust refuses mutations of shared age stores, and writes age data only to an explicitly selected Rust-owned store. Explicit import validates a legacy snapshot and preserves all source files. Backend failures and missing entries are distinct and diagnostics omit credential values. | bdd-spec-by-example |
| FR-047-AC-5 | Human rendering follows the shared theme and prompt policy. Redirected results carry no terminal control sequences. Config and secrets diagnostics appear on stderr and machine-output stdout remains parseable. | integration-testing |
| FR-047-AC-6 | Before operator opt-in and when revocation is observed before exporter admission, the telemetry exporter receives zero events. Project settings and invalid consent values cannot enable telemetry. After opt-in, exported events exclude argument, path and secret sentinels. Exporter failure leaves CLI status and streams intact. The calling thread stops waiting at the delivery deadline without joining a stalled worker. | e2e-testing |
| FR-047-AC-7 | Manifest admission rejects unsupported versions, unsafe paths, reserved routes, legacy storage names and conflicting declarations without spawning an executable or writing storage. Distinct qualified IDs derive distinct storage namespaces. Help and completion use static metadata from the admitted manifest. | bdd-spec-by-example |
| FR-047-AC-8 | Passthrough preserves remaining argv, streams and permitted child status. Structured mode streams progress and emits a result only after a version-compatible completed exchange. If the child or its pipes remain open past the completion deadline, the host emits a protocol error without a final payload and terminates the child and its descendants. | bdd-spec-by-example |
| FR-047-AC-9 | The broker accepts only an operation from the current verified receipt matching a grant, approved audience and typed parameters. Denial precedes secret lookup. The host sends no brokered credential bytes in arguments, environment or frames and returns only projected result fields. Replacing the active receipt invalidates previous grants. | negative-abuse-testing |
| FR-047-AC-10 | Catalog results provide source and publisher identity. A lock request alone cannot activate code. A validated activation atomically publishes the pinned receipt bindings. Trust, ambiguity and compatibility rejections and interruption before publication preserve the previous active set. Interruption after durable publication preserves the new complete set. A remaining publication intent blocks affected operations until recovery. | bdd-spec-by-example |
| FR-047-AC-11 | Installing or listing a server, profile or element has no deployment, application or scaffolding side effects. An explicit selection resolves the verified pinned contribution. | bdd-spec-by-example |
| FR-047-AC-12 | Host, first-party Rust libraries and public module contract package metadata identify AGPL-3.0-or-later. Any separately distributed first-party SDK package also identifies AGPL-3.0-or-later. The npm launcher for the Rust binary and downstream install definitions remain. FR-206 withdraws the requirement to maintain the separate TypeScript app after its rollback window. | inspection |
| FR-047-AC-13 | Rust update accepts `--check`, rejects explicit `--registry` for the first Rust distribution, and dispatches Cargo only for a confirmed Cargo-owned binary. Standalone and unowned Rust invocations return successful manual reports. A sibling legacy npm package receives no Rust update calls or writes. | bdd-spec-by-example |
| FR-047-AC-14 | Rust help lists the shipped `local cluster` routes and `local init` bootstrap flags. `local cluster up` returns command-not-found with a hint to use `local init`, which dispatches the shipped bootstrap operation. | bdd-spec-by-example |

## Dependencies

- [ADR-001](../../architecture/ADR-001-rust-ix-host.md)
- [Module installation, activation and recovery](../modules/index.md)
- [Local command requirements](../local/index.md)
- [Core schema and service login requirements](../core/index.md)
- [Element requirements](../elements/index.md)
- [CLI rendering and confirmation requirements](../../non-functional/local/index.md)

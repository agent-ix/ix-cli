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
| FR-047-AC-1 | The Rust binary is independently runnable alongside the npm entrypoint. Its base route inventory and alias targets match the pinned compatibility fixtures, with service login and flow available only through their enabled providers. | Binary command replay with optional providers enabled and disabled |
| FR-047-AC-2 | Help, version, completion and unrelated local commands work with an absent or invalid optional installation. An unknown root returns 5, an invalid known invocation returns 3, and an invocation of an inactive reserved provider reports how to enable it and returns 2. | Isolated binary invocations with process, network and write spies |
| FR-047-AC-3 | The config root and scalar precedence follow the ADR. Rust reads seeded legacy YAML, preserves unknown namespaces and keys on targeted edits, and publishes validated updates atomically under the compatible lock. | Legacy-root fixtures with competing layers, concurrent writers and interrupted edits |
| FR-047-AC-4 | Rust reads baseline keyring entries and age blobs and the baseline reads Rust writes. Missing entries, locked or pinned backends, and corrupt encrypted data are distinguished without silent credential loss or output disclosure. | Bidirectional backend fixtures, backend failure injection and redaction checks |
| FR-047-AC-5 | Human rendering follows the shared theme and prompt policy. Redirected results carry no terminal control sequences. Config and secrets diagnostics appear on stderr and machine-output stdout remains parseable. | Terminal snapshots and separated stdout/stderr assertions |
| FR-047-AC-6 | Before opt-in and after revocation, no telemetry event reaches an exporter. After opt-in, a typed event excludes argument, path and secret sentinels and an exporter failure leaves CLI status and streams intact. | Recording and failing exporters with consent transitions |
| FR-047-AC-7 | Manifest validation and registration reject unsupported versions, unsafe paths, reserved routes and conflicting contributions without starting an executable. Help and completion can use the admitted manifest alone. | Manifest conformance and zero-spawn fixture tests |
| FR-047-AC-8 | Passthrough preserves remaining argv, streams and permitted child status. Structured mode streams progress and emits a result only after a version-compatible completed exchange. On malformed protocol, timeout or interrupt, the host reports the cause and reaps the child and its descendants. | Synthetic executable fixtures for both modes and their failure cases |
| FR-047-AC-9 | Credential operations require a declared capability, a scoped grant and a configured provider. Denial happens before lookup and a sentinel credential reaches neither the child process nor any output stream. | Spy provider and captured process environment and frames |
| FR-047-AC-10 | Catalog results provide source and publisher identity. A lock request alone cannot activate code. A validated install atomically activates its pinned receipt, and untrusted, ambiguous, incompatible or interrupted operations leave the previous activation intact. | Offline and conflicting catalogs, digest mismatch, failed activation and rollback fixtures |
| FR-047-AC-11 | Installing or listing a server, profile or element has no deployment, application or scaffolding side effects. An explicit selection resolves the verified pinned contribution. | Integration fixtures for all three contribution kinds |
| FR-047-AC-12 | Host, first-party Rust libraries and module SDK package metadata identify AGPL-3.0-or-later. The implementation diff preserves the npm entrypoint and downstream install definitions. | Package metadata and release diff inspection |

## Dependencies

- [ADR-001](../../architecture/ADR-001-rust-ix-host.md)
- [Local command requirements](../local/index.md)
- [Core schema and service login requirements](../core/index.md)
- [Element requirements](../elements/index.md)
- [CLI rendering and confirmation requirements](../../non-functional/local/index.md)

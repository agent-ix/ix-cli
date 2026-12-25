---
id: FR-078
title: "Resolve declared credentials"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-020"
    type: requires
---

## Description

The Rust secrets provider shall resolve each declared credential using the invocation's supplied overrides and selected backend.

## Behavior

- The provider shall distinguish a validated legacy `plugin.secret` ID from a catalog reference. Each legacy ID has two lowercase ASCII components matching `[a-z][a-z0-9-]*`. The declaration supplies the exact environment binding, if any. The caller shall reject unknown command IDs before terminal interaction or backend access. Built-in domain providers supply typed declarations for entries within their scopes.
- When a consumer supplies an explicit credential, the provider shall return it as `explicit`. Otherwise, a bound nonblank UTF-8 environment value wins as `env` and retains its original bytes. Empty or whitespace-only values count as absent. If a bound value is present but has invalid encoding, then the provider shall return `secret_environment_invalid`. Both overrides resolve without backend access. Each domain owns its additional environment aliases and prompt policy.
- When an operation requires storage, the provider shall select one backend lazily from the validated `core.secretsBackend` setting. In `auto`, an initial usable keyring selects `keyring`. A failed initial capability probe selects the configured age store and records the typed keyring reason. Pinned `keyring` and pinned `age-file` contact only their selected backend. Readiness and operation failures of either pinned backend retain their typed cause.
- While a backend is selected, the provider shall retain it for the invocation through misses and operation failures. A missing entry in a readable backend has source `unset`. The provider shall distinguish missing, locked, unavailable, invalid, permission-denied, corrupt, and failed operations in its typed results. Help, version, completion and commands with no credential dependency require zero backend probes.
- The provider shall make secret values available only through the authorized consuming operation's typed value. Presence, source and backend diagnostics contain only metadata. Secret values, raw provider diagnostics and environment contents are excluded from formatted errors, reports, serialized output and telemetry. [FR-051-AC-5](../host/FR-051-settings-credentials-and-observability.md) owns the telemetry evidence through its allowlisted event fields.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-078-AC-1 | Explicit input and a nonblank declared environment value each win in order with zero backend calls. Empty, whitespace-only and undeclared environment values leave backend resolution eligible. Invalid encoding returns the typed error with zero calls. | Test |
| FR-078-AC-2 | A counting backend shows one initial keyring probe for storage operations in `auto`. A failed initial probe supplies the fallback reason. Pinned modes make zero calls to the unselected backend. | Test |
| FR-078-AC-3 | A successful probe followed by a miss, lock or other operation failure keeps the same backend and yields distinct outcomes. The other backend receives zero calls. | Test |
| FR-078-AC-4 | Help, version, completion and a non-secret route start with failing backend fixtures and complete with zero probes. | Test |
| FR-078-AC-5 | The provider's source metadata, credential debug representation and typed error text omit the synthetic secret sentinel. | Test |
| FR-078-AC-6 | Assembled-host stdout, stderr and enabled telemetry omit the synthetic secret sentinel and raw backend failure content when reporting a credential operation, on success and on failure. The failure cases inject a secret-bearing backend error before sanitization. See [the failure-path fixture contract](../host/FR-090-credential-failure-telemetry-redaction.md). | Test |
| FR-078-AC-7 | Every initial selection follows the configured mode and the backend-availability result. A pinned age selection performs zero keyring probes. A failed pinned keyring probe returns its failure without validating age. Auto carries the failed initial keyring reason if age validates, or returns the age validation failure. | Test |
| FR-078-AC-8 | Once an invocation has recorded a backend decision, every subsequent selection returns that decision, including an initial failure. It performs zero backend probes or age validation. | Test |

## Dependencies

- [Invocation settings, credentials and observation](../host/FR-051-settings-credentials-and-observability.md)
- [Core schema and environment bindings](../core/FR-020-core-plugin-schema.md)

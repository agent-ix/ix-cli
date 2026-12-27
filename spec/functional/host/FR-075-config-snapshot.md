---
id: FR-075
title: "Resolve invocation configuration with provenance"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
---

## Description

The Rust host shall make the configuration snapshot and its origins available through `ix-config` to commands that need settings.

## Behavior

- The host shall resolve the selected configuration root once from `--config-root`, nonempty `IX_CONFIG_ROOT`, nonempty `XDG_CONFIG_HOME` plus `ix`, then the platform home plus `.config/ix`. It shall resolve cache to `cache` within an explicitly selected root, or use nonempty `XDG_CACHE_HOME` plus `ix` and the home fallback `.cache/ix`. Relative paths resolve against the invocation working directory. Root resolution performs no writes.
- `ix-config` shall use `config.yaml` for `core` and `config.d/<namespace>.yaml` for each other registered namespace. Core, local and update are registered by the base distribution. Configuration owners admit schemas and environment bindings through their namespace declaration. Namespace names use a lowercase ASCII letter followed by at most 63 lowercase ASCII letters, digits or hyphens.
- An invocation shall merge configured values in order of increasing precedence from user YAML, project YAML under the invocation cwd's `.ix`, nonempty declared environment values, and explicit setting flags. Nested maps merge by key. Scalar, list and null values replace earlier values. `--no-project-config` excludes project reads and discovery. Each resolved leaf carries the winning origin. A composite lookup can carry multiple contributing origins.
- When the invocation validates the merged configuration, the schema shall apply defaults to absent fields. A supplied record, including an empty record, supplies its own key set. The schema defaults a record's child fields where its declared value schema has defaults.
- A read shall record missing, valid, or failed file states independently. Malformed, unreadable and over-permissioned files contribute no values and record sanitized incidents. If the merged namespace fails schema validation, the snapshot falls back to its schema defaults and records the invalid field and input layer. Unrelated namespaces remain usable.
- Before a `local` or `tunnel` command starts, the host shall name on standard error each `local` or `clusters` settings file that contributes no values because of such an incident, with the reason. `config get` shall do the same for the files of the requested namespace. The command then continues without that file. The result on standard output is unchanged, and the host reads no other settings file for this warning.
- An empty or null file contributes no values and remains diagnosable because it contains no mapping. A YAML mapping with a repeated key is malformed.
- The config routes shall use the registered binding table. Local deployment consumers apply their documented ingress-specific overrides when binding runtime settings. A nonempty `IX_INTERNAL_BASE_DOMAIN` takes precedence over the trimmed, nonempty comma-separated entries of `IX_INTERNAL_BASE_DOMAINS`. Local runtime binding retains the existing external-host and public-URL rules. Core login metadata carries host, expiry, scope or audience. Tokens and other credential bytes remain in the secrets provider. Telemetry consent follows the operator-only rules of [FR-051](./FR-051-settings-credentials-and-observability.md)
- The host shall not apply the baseline's boolean coercion, which reads every nonempty text as true, to `core.telemetry.enabled`, `core.updateCheck.enabled` or `local.domain.enableExternal`. When an operator sets one of them, alone or within its parent mapping, the host shall accept only `true` or `false` and store that YAML boolean. The host shall refuse any other value and leave the file unchanged. Resolved settings shall report a stored value that is not a YAML boolean, and a nonempty bound environment value other than exact `true`, as `false`. When an edit to another setting rewrites the file, the host shall write such a stored value as `false`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-075-AC-1 | A seeded invocation selects the expected config, cache and project roots for each flag, environment and home case. Resolving an absent root creates no directory. | Test |
| FR-075-AC-2 | Nested user and project YAML merge by leaf. Nonempty bound environment and explicit flags take precedence. The snapshot returns the effective values and their origins. The no-project flag excludes project files, including malformed files. | Test |
| FR-075-AC-3 | A malformed YAML layer records a typed file incident and leaves the healthy layer usable. A merged schema error produces defaults for the failing namespace. The other namespace retains its effective settings. | Test |
| FR-075-AC-4 | Core and local fixtures from the pinned npm baseline resolve the documented defaults, coerced values, optional metadata, and namespace-specific environment bindings. A supplied `auth.clientAudienceAllowlist` record contains the configured keys and origins. The built-in record appears when the field is absent. Local runtime input applies singular ingress precedence and rejects an invalid domain. | Test |
| FR-075-AC-5 | Only registered schemas and their declared configuration keys contribute values. Credentials in files or undeclared environment variables never enter a configuration snapshot or diagnostic value. | Test |
| FR-075-AC-6 | For each of the three exact boolean settings, `config set` with `true` or `false` stores that YAML boolean. `0`, `1`, `no`, `off`, `TRUE`, empty text, and a quoted boolean or number within the parent mapping fail and leave the file bytes unchanged. A stored quoted `true`, quoted `false` or nonzero number resolves to false and becomes false when another key is set. Bound environment values `false`, `0` and `1` resolve to false. After `updateCheck.enabled` is set to `false`, an eligible command makes zero source calls. After `domain.enableExternal` is set to `false` with an external domain configured, a deployment sends no external host setting to Helm. | Test |
| FR-075-AC-7 | With a settings file that other users can read, `config get` returns the default, writes one warning that names the file and the reason `unsafe_permissions`, and exits zero. After the file is owner-only, the same command returns the stored value without a warning. | Test |
| FR-075-AC-8 | With a `local` settings file that other users can read, `local status` names that file with the reason `unsafe_permissions`. The host does not name or open the `core` settings file for this. | Test |

## Dependencies

- [Application settings ownership](../../assurance/AD-001-ix-application.md)
- [Pinned executable and coexistence fixtures](../../integration/IT-001-host-and-state-coexistence.md)
- [Core settings declarations](../core/FR-020-core-plugin-schema.md)

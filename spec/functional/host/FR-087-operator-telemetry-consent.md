---
id: FR-087
title: "Authorize telemetry through operator consent"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
---

# FR-087: Authorize telemetry through operator consent

## Description

The Rust host shall admit telemetry only under explicit operator consent.

## Behavior

- When an eligible operation is selected, the host shall resolve consent before reading project settings or activating providers.
- When inherited `IX_TELEMETRY` is present, the host shall enable consent only for exact `true`. Exact `false`, empty input, other spellings and invalid encoding disable consent for that invocation.
- The host shall select one default root for both file-backed consent and the shipped local sink. A nonempty absolute inherited `XDG_CONFIG_HOME` selects `$XDG_CONFIG_HOME/ix`. If XDG is unset or empty, a nonempty absolute inherited `HOME` selects `$HOME/.config/ix`. A relative value at the selected tier or the absence of both inputs yields no root. The host does not look up an operating-system account home or consult the current directory, project settings, `--config-root` or `IX_CONFIG_ROOT`.
- When inherited `IX_TELEMETRY` is absent, the host shall admit only a YAML boolean `true` at `telemetry.enabled` in the selected root's `config.yaml`. Without a root, the shipped sink is unavailable. Exact inherited `true` still authorizes an injected exporter with no dependency on that root.
- When resolving file-backed consent, the host shall verify the path and open file against the process UID reported by `geteuid` or the corresponding platform identity before reading. Failure to verify ownership, access, file type or link safety disables consent. A filesystem that [credential storage](../secrets/FR-080-shared-age-store.md) refuses, including XFS and OverlayFS, cannot be verified. Absent, unreadable, oversized, ambiguous or invalid documents and missing fields disable consent.
- The `telemetry.enabled` setting shall not use legacy boolean coercion. When an operator sets it, alone or within the `telemetry` mapping, the host shall accept only `true` or `false` and store that YAML boolean. The host shall refuse any other value and leave the file unchanged. When an edit to another setting rewrites the file, the host shall write a consent value that is not a YAML boolean as `false`. Resolved settings shall report such a value, and any nonempty `IX_TELEMETRY` other than exact `true`, as `false`.
- While consent is disabled, the host shall perform zero operation timing, event creation, exporter initialization, delivery, or telemetry writes. A disabling inherited value and ineligible or offline routes bypass user root inspection. When the file is the only possible authority, the initial read-only check has a 50 ms deadline and expires to disabled.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-087-AC-1 | Absent consent, project-only true, and true in either config-root override produce zero timing calls, events, exporter initializations, deliveries and telemetry writes. Eligible commands retain the same status and streams. | Test |
| FR-087-AC-2 | With no environment override, owner-verified YAML boolean true in each default-root fixture enables delivery. Boolean false, a quoted true, an absent key, duplicate consent keys, invalid YAML and an oversized file each produce zero exporter initializations and deliveries. | Test |
| FR-087-AC-3 | Exact inherited `true` enables consent with an absent file and overrides a verified false file. `false`, empty, alternate case, surrounding whitespace and invalid encoding each disable consent even with a verified true file. | Test |
| FR-087-AC-4 | On targets with protected filesystem support, an alternate owner, unsafe mode, symlink in the path or at the file, hard link or special file each fails closed without reading candidate file contents. A target or filesystem that cannot establish the required protections fails closed for file-backed consent. | Test |
| FR-087-AC-5 | An absolute XDG root works with `HOME` absent. Empty XDG falls back to absolute `HOME`. With both variables absent or empty, a true fixture in the account home is ignored. Relative XDG with an absolute `HOME`, and relative `HOME` with XDG absent, each yield no root even when the corresponding current-directory or fallback candidate contains true. Exact inherited `true` with no root authorizes one recording-exporter attempt and creates no local telemetry files. Consent and the shipped sink use the same selected root. | Test |
| FR-087-AC-6 | A disabling inherited value avoids every root inspection. When the read-only authority check stalls, it expires to disabled with zero operation measurements, deliveries or telemetry writes. A result arriving after expiry gives no authority to the invocation. | Test |
| FR-087-AC-7 | After `config set telemetry.enabled true`, an eligible command writes a record. After `config set telemetry.enabled false`, neither that command nor a later eligible command writes one, and the file holds YAML boolean false. Setting `0`, `1`, `no`, `off`, `TRUE`, empty text, or a quoted boolean within the parent mapping fails and leaves the file bytes unchanged. Setting another key in a file whose consent value is a quoted `true`, a quoted `false` or a nonzero number leaves consent disabled. Resolved settings report `IX_TELEMETRY` values `false` and `0` as false. | Test |

## Dependencies

- [Rust host contract](./FR-047-rust-host-contract.md)
- [Invocation settings and observation](./FR-051-settings-credentials-and-observability.md)
- [Telemetry design](../../architecture/ADR-002-opt-in-telemetry.md)

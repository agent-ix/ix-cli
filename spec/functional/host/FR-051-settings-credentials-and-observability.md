---
id: FR-051
title: "Invocation settings, credentials and observation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
---

## Description

The host shall bind one validated settings snapshot and credential backend selection per invocation. The terminal and telemetry consume typed observations of the invocation.

## Behavior

Resolve config-root flag, environment and XDG defaults once, then apply the documented user, project, environment and flag precedence. `--no-project-config` excludes project settings before resolving values. Track an origin for each value used by config and doctor, and expose only safe diagnostic metadata. Resolve legacy special cases from the parity fixtures. A settings change transitions `Read → Validate → Commit` under the namespace writer lock. Release the lock before unrelated external I/O.

Credential references resolve through registered secret declarations and supported environment, keyring and age inputs. Keep missing values, locked stores and corrupt ciphertext distinguishable. Legacy age reads and isolated Rust writes follow ADR-001. An explicit import stages validated ciphertext before publishing the Rust-owned store. A shared-store mutation ends before any domain side effect that needs that write.

The invocation owns one terminal session. Its progression is `Plain | Interactive → Reporting → Finished`. Resolve capabilities per stream. Interactive prompts and raw input require both terminal stdin and terminal stderr. A redirected stdout still permits that interaction. Stdout pipe output stays plain, and stderr progress uses plain transitions when stderr is a pipe or machine output is requested. A live stderr region can yield to a prompt and resume from the most recent semantic snapshot. Interruption, input failure and write failure restore terminal modes. Results follow the kit stream conventions and the terminal requirements in AGE-2338.

Telemetry starts disabled. The host evaluates operator consent independently of the invocation config root. A consent-bound exporter accepts one typed observation per eligible invocation. Withdrawal before exporter admission discards the observation. Offline mode suppresses exporter initialization. The host preserves the command status and streams on exporter failure and bounds the calling thread's post-command wait for telemetry. [Consent](./FR-087-operator-telemetry-consent.md) · [Event contract](./FR-088-allowlisted-operation-events.md) · [Delivery](./FR-089-consent-bound-telemetry-delivery.md)

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-051-AC-1 | For seeded file and environment fixtures, the result reports each resolved setting and its origin consistently across config and doctor. Adding `--no-project-config` removes project values without altering files. | bdd-spec-by-example |
| FR-051-AC-2 | A rejected YAML edit preserves the prior file. Concurrent successful edits to separate permitted keys within one namespace retain both edits under the compatible legacy lock. | deterministic-simulation |
| FR-051-AC-3 | A shared age write or failed isolated import aborts before any consuming operation mutates resources. Valid isolated import preserves the legacy identity and ciphertext and exposes selected values only to an authorized provider. | negative-abuse-testing |
| FR-051-AC-4 | A PTY fixture regains its original terminal mode and cursor after progress, prompt, interruption and output failure. With terminal stdin and stderr and piped stdout, prompts still work and stdout is plain. Piped stderr receives plain transitions and an invocation without terminal stdin and stderr cannot enter raw input. | integration-testing |
| FR-051-AC-5 | With project-only consent, invalid consent, consent withdrawn before admission or offline mode, exporter initializations and deliveries are zero. An authorized local export contains only allowed event fields. Failure or a stall preserves command status and streams. A reported failure ends the calling thread's wait immediately, and an ongoing stall ends the wait at the delivery deadline. | bdd-spec-by-example |

## Dependencies

- [Host configuration, credentials and terminal contract](./FR-047-rust-host-contract.md)
- [Core configuration](../core/FR-020-core-plugin-schema.md)
- [Terminal policy](../../non-functional/local/NFR-001-output-via-ix-ui-cli.md)

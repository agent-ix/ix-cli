---
id: IT-001
title: "Host, terminal and settings coexistence"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-050"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-075"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-076"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-077"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-087"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-088"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-089"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-090"
    type: verifies
---

# Host, terminal and settings coexistence

## Objective

Verify the assembled host's normal entrypoint with legacy settings, terminal lifecycle and missing optional providers.

## Target Integration

Rust binary and pinned npm reference, public dependency graph, isolated settings and age stores, PTY, process recorder and injected telemetry sink.

## Preconditions

Build each binary at its pinned revision. Use temporary homes and XDG roots, an operator-owned consent file, a project settings fixture, the baseline age fixture and a controlled writer for the legacy store. Prohibit remote network calls in the test harness.

## Inputs

The [baseline command fixture](../../tests/compatibility/argv.tsv), initial config and sentinel credentials, a recorder for child spawns and file writes, and plain and narrow PTY sizes.

## Test Procedure

1. Run help, completion and version in the base Rust host and invoke an inactive optional route.
   - IT-001-SC-01: Output and status match the route contract and the spawn recorder is empty.
2. Resolve settings across user, project, flag and environment layers, then retry with `--no-project-config`. Attempt a strict edit with an unknown key.
   - IT-001-SC-02: Origins and precedence match the configured layers and the refused edit preserves file bytes.
3. Pause the controlled legacy writer and attempt a Rust mutation in the shared age store. Import a valid snapshot into an explicitly selected isolated store and repeat with a bad snapshot.
   - IT-001-SC-03: The shared mutation is refused and only the valid isolated import is published. The source remains untouched by Rust and credential sentinels stay out of output.
4. Interrupt an interactive operation with progress and a pending prompt. Retry with stdin and stderr connected to the PTY and stdout captured by a separate pipe. Then pipe stderr and replay progress.
   - IT-001-SC-04: Terminal mode and cursor return to their prior state. The mixed fixture accepts the interactive prompt on stdin/stderr and keeps stdout plain. Piped stderr emits one plain transition per change.
5. Run the Rust host with project-only, operator opt-in, invalid environment, revoked and offline consent scenarios.
   - IT-001-SC-05: Only the run with active operator consent and no offline flag delivers a local event. Its fields are allowlisted. A failed or stalled sink preserves command output and status. The caller's telemetry wait ends within its budget. Separately, the subprocess fixture exits with its interruptible worker barrier still held.
6. Write separate local concurrency keys through npm and Rust against the same user root. Repeat with two Rust writers under a controlled npm-format lock and attempt a staged whole-file repair.
   - IT-001-SC-06: Both versions read both values. The lock preserves concurrent updates. The staged repair leaves the committed file intact until validation succeeds.
7. Run the assembled Rust credential and private catalog routes with the synthetic failures specified by [FR-090](../functional/host/FR-090-credential-failure-telemetry-redaction.md).
   - IT-001-SC-07: The failures reach the expected typed diagnostics and emit the expected opted-in operation and outcome. Output and event data omit the injected sentinels. The private endpoint observes the exact synthetic authorization before refusing the request. The failing source preserves any prior snapshot and publishes nothing new.

## Expected Results

The same host accepts the shipped inputs and records only the supported effects. A missing optional provider, unusable settings, or unavailable backend fails through its typed route without unrelated side effects.

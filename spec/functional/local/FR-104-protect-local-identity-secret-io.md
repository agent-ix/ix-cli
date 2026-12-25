---
id: FR-104
title: "Protect identity credentials at process and terminal boundaries"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-048"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
  - target: "ix://agent-ix/auth/FR-008"
    type: requires
---
# FR-104: Protect identity credentials at process and terminal boundaries

## Description

The Rust host SHALL keep local identity credential material in protected provider input, response, publication and explicit delivery paths.

## Behavior

Session secrets, temporary credentials, token-bearing URLs and internal bearer headers are protected values. Read the documented stdin credential forms with a bound and an explicit mode. Generate passwords with the existing system secure-random interface. Invoke only typed, allowlisted commands and request codecs with bounded buffers and deadlines, without shell or code interpolation. Do not inject secrets into subprocess arguments or environment. The existing `accept-invite` positional token is accepted once at the public CLI boundary and excluded from downstream arguments, parser diagnostics, completions and telemetry.

Render diagnostics as fixed route and stage text with safe error codes. Treat provider messages, response bodies and unknown fields as untrusted. Render allowed result fields through `ix-ui` with control characters escaped. Deliver administrator temporary credentials and invite/reset links once in the final successful result. Deliver a generated acceptance or rotation password once on stderr after success and only on `--show-generated`. Use the Secret, owner-only file or requested vault for other credential custody. A cancelled, failed, partially committed or unknown operation never discloses plaintext credentials to the terminal.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-104-AC-1 | Sentinels in provider payloads, headers, error bodies, transport failure and output fields appear zero times in provider argv, credentials environment, diagnostics, logs, trace and intermediate frames. Approved result sinks contain only the expected permitted secret once. | Test |
| FR-104-AC-2 | Empty, oversized or incomplete protected input, invalid output, control bytes and cancellation produce bounded behavior, typed errors and no later writes. Interrupted and unknown writes report their confirmed state without rendering a success secret. | Test |
| FR-104-AC-3 | Piped and PTY invocation preserve the host stream and color rules. The success route writes one result, runtime refusal is nonzero, invalid syntax returns the parser code, and valid absent social-provider show exits zero. | Test |

## Dependencies

- [Terminal rendering](../host/FR-048-terminal-rendering.md) supplies the output and stream contracts.
- [Local identity reconciliation](./FR-055-identity-and-tunnel-reconciliation.md) defines credential redaction and explicit delivery requirements.

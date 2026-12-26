---
id: FR-082
title: "Manage credentials through the native commands"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-081"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
---

## Description

The native host shall expose `ix secrets list`, `which`, `set`, `rm`, and the explicit `age import` operation using the shared terminal and credential provider.

## Behavior

- `list` shall report declared legacy IDs in stable order, their source and the selected backend and any fallback reason. `which <id>` shall report `env`, `keyring`, `age-file` or `unset`, with the fallback reason when fallback was used. These commands expose metadata and request zero credential writes. An environment-resolved `which` shall read no credential store.
- `set <id>` shall accept credential bytes only through the shared masked prompt on terminal stdin and stderr. An extra positional argument is invalid. A nonterminal invocation, cancellation, empty value, nonblank declared environment override or refused write authority shall prevent storage. The host shall validate the ID and preflight overrides and authority before prompting.
- Storage during an active override is reserved to domain operations whose requirement says so, such as [forced registry credential reconfiguration](../local/FR-067-cluster-default-services-and-admin.md). `set` keeps its refusal.
- The shared masked prompt shall keep its input in a bounded buffer that clears deleted bytes before reuse and clears the remaining bytes when the operation exits without transferring ownership. Input errors, output errors, terminal restoration failures and cancellation shall release the protected buffer. Debug output shall omit masked input events and values.
- `rm <id>` shall remove the stored entry or report an idempotent no-op on a writable backend. If a declared environment override still resolves the credential after removal, then the native command reports that override. With `--strict` it returns `Outcome::Refused` after the deletion. With the default option it returns success with the notice. A shared-age write-authority refusal occurs before this removal path.
- `age import` shall require the invocation's isolated age selection. The selected config root identifies the shared source and the isolated destination. Command help shall instruct the operator to stop npm writers before the import. It accepts zero credential bytes or arbitrary source or destination paths in arguments.
- When a command fails, the host shall write one sanitized diagnostic through the shared stderr session, leave stdout empty and return the mapped kit outcome. Invalid syntax, malformed IDs and invalid selectors map to `Invalid`. A denied operation or an unavailable prerequisite maps to `Refused`. An unexpected operation failure or unconfirmed publication maps to `Internal`. The diagnostic identifies the safe recovery action where one is known.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-082-AC-1 | Through the assembled `ix` binary, synthetic fixtures report the expected ordered list, backend, fallback reason and `which` source. Unavailable and corrupt fixtures produce a typed failure, one stderr diagnostic and empty stdout, with zero changes to stored data. | Test |
| FR-082-AC-2 | A PTY test exercises a masked set against isolated age, then confirms the value through the provider. Cancellation, terminal loss, empty input, an effective override, denied write authority and an extra argument all preserve storage. The recognizable input sentinel is absent from output and diagnostics. | Test |
| FR-082-AC-3 | Through the assembled binary, writable `rm` removes a fixture even with the bound override still set. Both modes report `env`, and `--strict` returns `Refused` with empty stdout. On shared age without a takeover, both modes refuse before removal. | Test |
| FR-082-AC-4 | Through the assembled binary, explicit isolated import succeeds with a validated fixture. Missing isolated selection and failed validation produce one sanitized diagnostic on stderr, empty stdout and no published destination. | Test |
| FR-082-AC-5 | A synthetic masked prompt erases the full UTF-8 byte sequence of a deleted grapheme before reusing its buffer. Cancellation and injected input and output failures return no submitted value. Input event debug output and prompt output omit the synthetic sentinel. | Test |

## Dependencies

- [Legacy command replay and Rust stream policy](../../../docs/compatibility.md)
- [Host dispatch lifecycle](../host/FR-049-host-dispatch-lifecycle.md)

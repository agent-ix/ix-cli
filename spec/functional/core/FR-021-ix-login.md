---
id: FR-021
title: "ix login <host> — service-first device login"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/stakeholder/StR-001"
    type: "implements"
    cardinality: "N:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-020"
    type: "requires"
    cardinality: "1:1"
---

## Moved under [FR-206](../host/FR-206-retire-typescript-packages.md)

FR-170 and FR-171 own service discovery, browser prompts and device login. FR-172 owns credential boundaries. The npm wrapper and its UI imports are withdrawn because this route runs in the admitted auth module.

The following text is the archived npm contract. Its IDs remain available to
the rollback fixtures. It imposes no build or test dependency on the old workspace.

## Description

`ix login <host>` authenticates the user to an Agent IX service via the OAuth
2.0 Device Authorization Grant and stores a host-keyed, audience-scoped token
bundle. This command is **IX wiring over the generic engine**: the discovery
client (`ix://agent-ix/ix-cli-core/FR-015`), device-flow runner
(`ix://agent-ix/ix-cli-core/FR-016`), and host-keyed token store
(`ix://agent-ix/ix-cli-core/FR-017`) all live in ix-cli-core. This command
supplies the IX OAuth client id, renders the verification prompt through
`@agent-ix/ix-ui-cli`, and persists the bundle through the IX `core` plugin's
`SecretsService` + `core.auth.hosts` config metadata ([FR-020](./FR-020-core-plugin-schema.md)).

`<host>` is whatever the user passes (e.g. `filament.dev.ix`); there is no
hard-coded IX service. Discovery is read from
`<host>/.well-known/agentix-service.json`.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-021-AC-1 | `ix login <host>` fetches the service discovery document for `<host>`, runs the device flow, and on approval persists the access token, refresh token, and `{expiresAt, audience, scope}` metadata keyed by `<host>`. | Test |
| FR-021-AC-2 | The verification URI and user code are rendered prominently via `@agent-ix/ix-ui-cli` (no raw `console.log`). The browser is opened best-effort; `--no-browser` suppresses the attempt and the URL is shown for manual entry. | Test |
| FR-021-AC-3 | A denied approval (`access_denied`) and an expired device code (`expired_token`) each render a clear failure Listing and exit non-zero. | Test |
| FR-021-AC-4 | Plain-HTTP discovery is refused for non-`.dev.ix` hosts unless `--insecure` is passed; `*.dev.ix` hosts are allowed over HTTP (delegated to `ix://agent-ix/ix-cli-core/NFR-005`). | Test |
| FR-021-AC-5 | The stored token value is never echoed to the terminal and never written to config metadata (only the secrets backend holds it — `ix://agent-ix/ix-cli-core/NFR-006`). | Test |


- **FR-021-AC-1**: `ix login <host>` fetches the service discovery document for
  `<host>`, runs the device flow, and on approval persists the access token,
  refresh token, and `{expiresAt, audience, scope}` metadata keyed by `<host>`.
- **FR-021-AC-2**: The verification URI and user code are rendered prominently
  via `@agent-ix/ix-ui-cli` (no raw `console.log`). The browser is opened
  best-effort; `--no-browser` suppresses the attempt and the URL is shown for
  manual entry.
- **FR-021-AC-3**: A denied approval (`access_denied`) and an expired device
  code (`expired_token`) each render a clear failure Listing and exit non-zero.
- **FR-021-AC-4**: Plain-HTTP discovery is refused for non-`.dev.ix` hosts
  unless `--insecure` is passed; `*.dev.ix` hosts are allowed over HTTP
  (delegated to `ix://agent-ix/ix-cli-core/NFR-005`).
- **FR-021-AC-5**: The stored token value is never echoed to the terminal and
  never written to config metadata (only the secrets backend holds it —
  `ix://agent-ix/ix-cli-core/NFR-006`).

## Implementation Notes

- `apps/ix/src/commands/login.tsx`; engine wiring in
  `apps/ix/src/auth-engine.ts` (`ixTokenStore()`, `CoreConfigTokenMetaStore`).
- IX OAuth client id: `ix-cli` (`IX_DEVICE_CLIENT_ID`).
- Secret ids are `core.auth-access-token-<slug>` /
  `core.auth-refresh-token-<slug>` where `<slug>` is the slugified host.

## Dependencies

- **implements**: ix-cli/spec/stakeholder/[StR-001](../../stakeholder/StR-001-unified-cli-entry-point.md)
- **requires**: ix-cli/spec/functional/core/[FR-020](./FR-020-core-plugin-schema.md)
- **calls**: ix-cli-core/spec/functional/FR-015
- **calls**: ix-cli-core/spec/functional/FR-016
- **calls**: ix-cli-core/spec/functional/FR-017

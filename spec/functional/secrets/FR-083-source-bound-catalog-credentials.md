---
id: FR-083
title: "Resolve authorization for an exact private catalog source"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-082"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
---

## Description

The Rust host shall release catalog authorization only to the fetch adapter for the exact operator-registered private HTTPS source bound to the credential.

## Behavior

- When private HTTPS authorization is requested, the host shall match the source against the selected user registry before accessing credentials. The match covers the canonical user root, source ID, permitted publisher, canonical HTTPS endpoint including its path and port, and the exact `CatalogCredentialRef`. Only the operator registration establishes the binding. A catalog response, project file, manifest or ambient environment has zero authority to establish or change it.
- The host shall derive a separate credential address for that complete tuple. Other bindings and legacy credentials are ineligible at that address. A changed endpoint, publisher, reference, source ID or user root requires a populated entry for the new tuple. A retained entry for a removed tuple is ineligible while unregistered. An explicit registration of the identical tuple can make its retained entry eligible again.
- The native secrets commands shall accept a registered `namespace/key` reference for source-bound management. When `set`, `which` or `rm` receives a catalog reference, the host shall use the registry to find a single matching private binding in that user root. Zero matches or more than one match return a typed refusal before credential I/O. `set` and `rm` use the same storage address as fetch. Marketplace registration and listing accept only reference metadata. Catalog secret input follows the same masked prompt requirements as legacy input.
- When an online fetch uses private authorization, the host shall wrap the stored value for one request to the exact registered HTTPS endpoint. Authorization input is a nonblank HTTP header value of at most 16 KiB. A missing reference, denied binding, unreadable backend, absent entry or invalid header shall yield `catalog_credential_unavailable` before any request. Public, official, Git and local sources, registration and cached offline search make zero credential lookups. A failed lookup, refused redirect or downstream HTTP error does not trigger another authentication source or an unauthenticated retry.
- The host shall retain only the reference in registry and cache records. Reports, diagnostics and telemetry for credential failure shall omit authorization bytes, private endpoint and publisher or locator details. The explicit operator-facing registration view is governed by the catalog sources contract. [FR-051-AC-5](../host/FR-051-settings-credentials-and-observability.md) owns the telemetry evidence through its allowlisted event fields.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-083-AC-1 | An assembled-binary test provisions a synthetic private credential with the masked prompt and records exactly one request with that authorization to the registered endpoint. Substituting each tuple component independently or unregistering the source yields zero credential-bearing requests and cannot read the original value. | Test |
| FR-083-AC-2 | An approved source with absent, denied, locked or invalid authorization fails before any network request and returns a sanitized `catalog_credential_unavailable` diagnostic. An ambiguous reference is refused by the native management route before credential access. | Test |
| FR-083-AC-3 | A transport fixture records no forwarded authorization on redirects and no retry on refusal. Public, official, Git, local, registration listing and offline search fixtures record zero credential lookups. The sentinel authorization and private locator are absent from failure output, enabled telemetry and cached catalog content. See [the assembled failure fixture contract](../host/FR-090-credential-failure-telemetry-redaction.md). | Test |
| FR-083-AC-4 | At the storage boundary, changing any component of a bound catalog address yields a distinct entry. A legacy credential with the same reference spelling, an ambient override and an imported legacy value are each ineligible for catalog resolution. | Test |
| FR-083-AC-5 | Every authorized catalog lookup has both an exact match in the current user registry and a matching reference from that private registration. Absent, stale or unequal inputs yield refusal before credential I/O, including after an earlier lookup in the same invocation opened the credential session. | Test |

## Dependencies

- [Host provider boundary](../../architecture/ADR-001-rust-ix-host.md#providers-and-executable-boundary)
- [Secrets crate and catalog adapter](../../assurance/AD-002-ix-secrets.md)

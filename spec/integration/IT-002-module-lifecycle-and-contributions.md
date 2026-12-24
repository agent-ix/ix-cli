---
id: IT-002
title: "Module lifecycle and contribution integration"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: verifies
---

# Module lifecycle and contribution integration

## Objective

Verify source, installation, route and broker ownership from a catalog through explicit use and recovery.

## Target Integration

The assembled host and canonical module validator, local catalog/artifact stores, executable fixtures, a credential provider spy and fixture services for optional login and flow.

## Preconditions

Use two independent installation scopes, a seeded active generation, an offline cache and a synthetic catalog with overlapping names and an approved pinned template. Use only nonproduction artifacts and credentials.

## Inputs

Valid, invalid and interrupted module packages, a local development link, passthrough and structured fixture tools, a profile/bundle, a repository template and a fixture device-flow service.

## Test Procedure

1. Resolve the catalog twice with input ordering reversed. Search offline and request a missing verified asset.
   - IT-002-SC-01: Equivalent requests produce the same lock. Ambiguity or missing bytes returns a typed failure without execution.
2. Inject interruption before activation commit and after durable activation before result delivery. Simulate an uncertain publication and reopen the scope. Roll back, edit a linked source and explicitly re-link it.
   - IT-002-SC-02: Before commit the old set remains active, and after durable commit the new complete set remains active. An uncertain result uses the authoritative reference without replay. Rollback creates a fresh activation. The linked executable keeps its approved bytes until re-link commits a separately approved and verified snapshot.
3. Request static help without spawning a tool. Exercise passthrough and structured execution, including a cancellation, a descendant holding a pipe and a disallowed service audience.
   - IT-002-SC-03: Native arguments and the bounded framed exchange match their contracts. Cleanup is bounded, and the broker projects only declared output for the permitted audience.
4. Install and list a pinned profile, bundle, template and server. Attempt explicit use with a stale or wrong-scope receipt, then scaffold with the current scope and cached template with Git and remote publication disabled.
   - IT-002-SC-04: Install/list has no cluster or project effects. The stale or wrong-scope use creates no stages and makes no credential or deployment calls. The authorized project appears once at its verified destination.
5. Enable optional login and flow using their fixtures. Authenticate two hosts, clear one and run the flow adapter with native arguments.
   - IT-002-SC-05: Clearing one host preserves the other. Flow preserves its child status, and the fixtures leave real downstream installs untouched.
6. Start a structured child and let one broker operation cross its authorized dispatch boundary. Keep the child alive and revoke its grant before allowing its next request.
   - IT-002-SC-06: Revocation commits without waiting for child exit. The child still has its pinned artifact. The next operation is denied with zero secret lookups or provider dispatches for that request.

## Expected Results

Discovery has no authority to launch. Each activated contribution has one approved scope and receipt. Recovery preserves the last committed generation and a replaced or revoked grant cannot authorize a new operation.

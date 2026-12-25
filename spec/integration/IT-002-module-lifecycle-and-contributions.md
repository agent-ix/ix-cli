---
id: IT-002
title: "Module lifecycle and contribution integration"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-063"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/authoring/FR-137"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/authoring/FR-138"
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
2. Inject interruption after receipt commit and before recording the activation intent, then after durable activation but before result delivery. Fail reference durability after replacement and try to use the affected scope from a fresh process before explicit recovery. Roll back, edit a linked source and explicitly re-link it. Try to remove a pinned dependency, then uninstall after removing all dependant receipts.
   - IT-002-SC-02: Before activation the old set remains active and the new receipt is listable as inactive. After durable activation the new complete set remains active. The surviving intent blocks use until recovery confirms the authoritative reference's durability and clears the intent without replay. Rollback creates a fresh activation. The linked executable keeps its approved bytes until re-link commits a separately approved and verified snapshot. The blocked uninstall preserves the original set. The allowed uninstall removes the selected receipts and bindings without choosing a fallback version. See [activation and removal](../functional/modules/FR-062-publish-module-activations.md) and [publication recovery](../functional/modules/FR-063-recover-module-publication.md).
3. Request static help without spawning a tool. Exercise passthrough and structured execution, including a cancellation, a descendant holding a pipe and a disallowed service audience.
   - IT-002-SC-03: Native arguments and the bounded framed exchange match their contracts. Cleanup is bounded, and the broker projects only declared output for the permitted audience.
4. Install and list a pinned profile, bundle, template and server. Attempt explicit use with a stale or wrong-scope receipt, then scaffold with the current scope and cached template with Git and remote publication disabled.
   - IT-002-SC-04: Install/list has no cluster or project effects. The stale or wrong-scope use creates no stages and makes no credential or deployment calls. The authorized project appears once at its verified destination.
5. Enable optional login and flow using their fixtures. Authenticate two hosts, clear one and run the flow adapter with native arguments.
   - IT-002-SC-05: Clearing one host preserves the other. Flow preserves its child status, and the fixtures leave real downstream installs untouched.
6. Start a structured child and let one broker operation cross its authorized dispatch boundary. Keep the child alive and revoke only its grant before allowing its next request. In a separate case, revoke artifact trust while one launch and one broker request wait at final authorization, then release them. Reopen both authority stores after revocation, restore trust, and reopen both stores again before explicit reactivation.
   - IT-002-SC-06: Grant revocation commits with the child and started operation alive and the artifact still pinned. The started operation can finish. The next request returns `capability_denied` without an additional secret lookup or provider dispatch. Artifact trust revocation hides affected contributions from static discovery and returns `trust_denied` for both waiting attempts before spawn or lookup. The restored trust does not re-enable the old activation or grant after restart. Explicit reactivation publishes a fresh ID and requires a fresh matching grant. See [operation authorization and revocation](../functional/modules/FR-064-authorize-module-use.md).
7. Reopen the stored scope with an unsupported or malformed receipt record in one fixture. In another fixture, present a project lock without explicit approval and then approve that exact lock.
   - IT-002-SC-07: Invalid receipt state yields `state_invalid` for the affected contribution and zero child starts. The unapproved project lock yields `approval_required` and no new generation. Explicit approval permits activation in only that scope. See [scoped receipts](../functional/modules/FR-060-scoped-module-receipts.md) and [activation guards](../functional/modules/FR-062-publish-module-activations.md).
8. In one root, activate a route in an approved project, then request the same route in the user scope from outside the project. In fresh state reverse the order, first activating the user route and then requesting the project route.
   - IT-002-SC-08: In both orders, the second activation returns `activation_rejected`. The project registry contains only the first owner for that route. See [cross-scope activation](../functional/modules/FR-062-publish-module-activations.md).
9. Author an executable module and a declarative module. Validate, test and package both into one directory, register that directory as a local marketplace and install both from it. Repeat with invalid directories, invalid packages and a package changed after publication.
   - IT-002-SC-09: The authoring commands start only declared fixture cases and write nothing outside the output directory. The installed executable runs from the packaged bytes, and the declarative server stays unstarted. Each invalid input returns its typed refusal with no package, index change or receipt. See [module authoring](../functional/authoring/index.md).

## Expected Results

Discovery has no authority to launch. Each activated contribution has one approved scope and receipt. Recovery preserves the last committed generation and a replaced or revoked grant cannot authorize a new operation.

---
type: index
title: "Rust Host"
description: "Requirements for the Rust IX host."
---

# Rust Host

## Contents

* [FR-047 Rust IX host contract](./FR-047-rust-host-contract.md)
* [FR-048 Shared Rust terminal rendering](./FR-048-terminal-rendering.md)
* [FR-049 Rust IX host dispatch lifecycle](./FR-049-host-dispatch-lifecycle.md)
* [FR-050 IX composition and build topology](./FR-050-composition-and-build.md)
* [FR-051 Invocation settings, credentials and observation](./FR-051-settings-credentials-and-observability.md)
* [FR-052 Module discovery and host integration](./FR-052-module-contribution-integration.md)
* [FR-057 Native candidates, update ownership and parity evidence](./FR-057-distribution-update-and-parity.md)
* [FR-075 Resolve invocation configuration with provenance](./FR-075-config-snapshot.md)
* [FR-076 Publish validated namespace edits atomically](./FR-076-config-transactions.md)
* [FR-077 Run configuration commands through the native host](./FR-077-config-routes.md)
* [FR-087 Authorize telemetry through operator consent](./FR-087-operator-telemetry-consent.md)
* [FR-088 Project operations into allowlisted telemetry events](./FR-088-allowlisted-operation-events.md)
* [FR-089 Deliver telemetry only while consent is active](./FR-089-consent-bound-telemetry-delivery.md)
* [FR-090 Keep credential failure material out of host observations](./FR-090-credential-failure-telemetry-redaction.md)
* [FR-139 Prove the update owner of the running binary](./FR-139-prove-update-owner.md)
* [FR-140 Check and update through the confirmed owner](./FR-140-update-through-owner.md)
* [FR-141 Restore the previous binary after a failed update](./FR-141-restore-previous-binary.md)
* [FR-142 Show cached update notices and install only by opt-in](./FR-142-cached-update-notices.md)
* [FR-143 Diagnose the environment for a command surface](./FR-143-environment-doctor.md)
* [FR-204 Take over shared state](./FR-204-take-over-shared-state.md) - Writer takeover at switch-over.
* [FR-205 Deliver through npm](./FR-205-deliver-through-npm.md) - The npm package installs the Rust binary.
* [FR-206 Retire TypeScript packages](./FR-206-retire-typescript-packages.md) - Retirement of the npm packages.
* [FR-207 Emit typed lifecycle events](./FR-207-emit-lifecycle-events.md)
* [FR-213 Recover an interrupted self-update](./FR-213-recover-interrupted-update.md)
* [FR-214 Stage and roll back a native candidate](./FR-214-stage-native-candidate.md)

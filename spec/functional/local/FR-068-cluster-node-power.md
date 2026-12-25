---
id: FR-068
title: "Pause and resume the selected kind nodes"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-009"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-036"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
---

## Description

The cluster power controller SHALL change the power state of the selected kind cluster's existing member nodes while retaining its volumes, release state and ingress settings.

## Behavior

When `ix local cluster stop` or `ix local cluster start` is invoked, the controller SHALL discover the exact member set from the bound kind provider and resolve those members to stable Docker container IDs before issuing effects. A missing cluster produces a failed listing with an init hint and exit 1. An unavailable provider produces a distinct failure and exit 1.

The controller SHALL request Docker stop or start for each verified member that requires the transition and report every node's terminal result as `Stopped`, `Running`, `Failed`, `Skipped` or `Unknown`. A member already in the requested state counts as that state. Docker refusal is a failed transition. An effect with unavailable follow-up observation is unknown. After an ordinary provider failure, each further mutation requires fresh membership verification. Changed or invalid target evidence stops further effects. A partial outcome from ordinary provider errors produces a degraded listing with the observed results and legacy exit 0.

When cancellation interrupts a power operation, the controller SHALL stop scheduling effects and report previously verified results. An interrupted in-flight effect is unknown. Members without a verified result or dispatched effect are skipped. The host interruption outcome is exit 130. The commands have no create, delete, reinstall or volume removal effect.

When the node start requests finish, the controller SHALL verify the selected Kubernetes API endpoint and trust binding before polling its readiness. The readiness poll uses a 60-second total deadline and a two-second retry interval. Docker publishes the API port before the restarted API server listens behind it, so an accepted TCP connection is no evidence of a serving API. The following observations allow another poll:

- The connection is refused, times out, or is closed or reset before a TLS session is verified.
- The request receives no response within its share of the poll interval or the remaining deadline.
- The TLS-verified API answers the authenticated readiness request with HTTP 500.
- The TLS-verified API answers it with HTTP 403. A restarted API server denies every principal, also an administrator, until it has loaded its authorization rules.

Only HTTP 200 with the expected payload establishes readiness. If that deadline expires and the last readiness request was answered with HTTP 403, then start SHALL report the denial as a failure with all observed node results. If it expires after another retryable observation, then start SHALL report that the API is pending with the shipped warning and exit 0. Failed target verification, a certificate or TLS protocol error, HTTP 401, unsupported authentication or a malformed readiness reply terminates start with the failure and all observed node results.

The readiness request SHALL use the endpoint, trust bundle and principal from the verified context without proxies, redirects or ambient credentials. An inline bearer token or an inline client certificate and key pair authorizes the request. File-backed tokens, exec and auth-provider plugins, impersonation, basic authentication and mixed or absent credentials fail before sending the readiness request. The credential appears only in the authenticated TLS session.

Where `tunnel.autoStart` is enabled and the target API is ready, start SHALL invoke optional [tunnel reconciliation](./FR-055-identity-and-tunnel-reconciliation.md) using the same target and without asking for credentials. A missing credential yields a skip and an optional reconciliation error yields a warning. These optional outcomes preserve the cluster start result. When the API stays pending, auto-start is disabled or the invocation is offline, the controller SHALL make zero tunnel provider calls.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-068-AC-1 | On a cluster with several members, repeated stop and repeated start reach the same requested power state and yield one resulting row per member. A neighboring container receives zero operations. Container start and stop on the selected members are the only provider effects. | Test |
| FR-068-AC-2 | On an absent target or failed discovery, no node mutation occurs and the failure distinguishes absence from provider failure. | Test |
| FR-068-AC-3 | A Docker refusal or a failed post-transition observation retains previously verified rows and allows remaining nodes to proceed after fresh membership verification. The report distinguishes failed and unknown results, preserves legacy exit 0 and retry addresses only members still needing transition. Replaced or invalid member evidence stops further effects. | Test |
| FR-068-AC-4 | With a stale current context, the wait follows the selected target and principal. Verified HTTP 403 or 500 followed by HTTP 200 and the expected payload reaches readiness. An endpoint that accepts a connection and closes it before TLS completes, or stays silent, is polled again and reaches readiness once it serves. An endpoint that stays unreachable, closes every connection before TLS completes, stays silent or returns HTTP 500 throughout the deadline warns and exits 0. HTTP 403 to the last request within the deadline, HTTP 401, an untrusted certificate or other TLS protocol error, unsupported authentication, redirects, a malformed reply or an unclassified provider failure produces a nonzero outcome with the observed node rows. The tunnel hook requires confirmed readiness. | Test |
| FR-068-AC-5 | A ready target with auto-start enabled triggers the bound optional hook once. Missing credentials or a hook error leaves the cluster start result successful. With auto-start disabled, there is no hook output or invocation. An installation without an admitted tunnel provider reports a typed refusal as the warning and exits 0. | Test |
| FR-068-AC-6 | Interruption after a verified transition and during a later effect retains the verified row, reports the in-flight row as unknown, skips later members without issuing effects and returns exit 130. | Test |

## Dependencies

[IT-003-SC-06](../../integration/IT-003-local-environment-lifecycle.md) observes that live release, ingress and PVC data survive repeated stops and starts. [FR-055-AC-7](./FR-055-identity-and-tunnel-reconciliation.md) owns the tunnel provider behind the hook.

The npm start and stop runners under `packages/local/src/commands/` report individual Docker errors but label the overall listing as passed and count all nodes as started or stopped. Rust preserves the exit status and reports degraded counts from observed nodes. `cluster-start.tsx` uses ambient `kubectl get ns`; the Rust readiness probe follows the verified target.

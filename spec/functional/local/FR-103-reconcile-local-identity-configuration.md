---
id: FR-103
title: "Reconcile identity settings and their credential references"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-095"
    type: requires
  - target: "ix://agent-ix/identity/FR-024"
    type: requires
---
# FR-103: Reconcile identity settings and their credential references

## Description

The local identity controller SHALL preserve identity email, social, registration and password-reset commands, with explicit observation of configuration and rollout effects.

## Behavior

Read and write the owned settings in `auth/identity-config` and `auth/identity-secrets`. Distinguish observed missing data from authorization or decoding failures. Read old dotted keys and current environment keys, preferring a valid current value when both exist. Preserve unrelated entries. Render only redacted read projections. Require operation-specific Kubernetes rights for configuration. A mutation SHALL require the deployment's single [identity container](./FR-097-recover-the-local-administrator.md), selected by its declared settings sources under whatever name the chart gives it.

Email enable validates SMTP host, port, username, sender and STARTTLS setting. Accept the password only through `--smtp-password-stdin`. Missing new input retains an existing credential when valid for the effective configuration. Reject a missing required credential before mutation. Email disable preserves the invariant that email-mode reset requires enabled email.

`ix local auth config email test <to>` belongs to the elevated settings surface. It SHALL validate the recipient before provider selection or cluster access. With a valid recipient, the host SHALL require the selected elevated Kubernetes principal, verify that `auth/deployment/identity` has observed its current generation, and select one ready pod owned by that revision's ReplicaSet. The selected pod SHALL contain the single identity settings container identified by its declared ConfigMap and Secret sources. The host SHALL bind one port-forward to `127.0.0.1`, then make one HTTP POST with `{"to":"<recipient>"}` to the pod-local `/internal/email/test` endpoint on port 8000. The request SHALL use no ambient proxy, follow no redirects and accept only a 2xx response. Cancellation SHALL close the local request and stop/reap the port-forward before returning. It SHALL not use the routine operator grant or expose the route through a public endpoint. A provider without this endpoint, a refused authority check or failed request returns a typed failure without printing provider response text. It SHALL make no settings changes. This endpoint is an integration and fixture contract until a backend release supplies it.

Registration admits `closed`, `invite_only`, `admin_approved` and `self_service`. Password reset admits `cli_only`, `email` and `disabled`. Social providers admit OIDC with issuer or OAuth2 with the required endpoint URLs. Validate provider IDs, secret-key uniqueness, URL and mode combinations, plus auto-link `email_match` or `never`. Social add preserves the currently referenced credential when no replacement is supplied. Adding a provider with no current reference requires fresh credential input. Social add and remove set the enabled flag from the resulting provider set. Missing provider on show is a successful absence result.

The controller SHALL condition writes on the resource versions and serialize Rust mutations for the verified target. Publish new credential data before a new reference. Helm, npm and external Kubernetes writers can restore references without changing the Secret version. Therefore shared settings operations SHALL preserve credential keys when removing or migrating references, including superseded dotted keys. A `CredentialCleanup` result reports retained keys as deferred cleanup without printing their values. A subsequent invocation SHALL preserve those keys even when a fresh snapshot shows no matching reference. Physical removal needs a provider-enforced writer boundary that can prove no live references under the same transaction or fence. The current providers do not supply that boundary.

Reconcile and observe the deployment with the requested positive rollout timeout (default 120 seconds). A partial apply, unresolved write or rollout failure returns the last confirmed stage. If observation detects a later writer restored the removed reference, then the controller SHALL report a conflict and retain the secret key. Retry re-reads values and rollout state, preserves already committed or independently changed keys and does not restart a rollout already applying the same configuration.

When a settings mutation writes or retains a credential reference, the controller SHALL bind the selected Secret key and value to the confirmed Secret resource version. Check that binding before applying the reference, before requesting rollout and after observed rollout. A replacement, disappearance or version conflict cannot be reported as success. Keep the bound values in protected memory and retain unrelated settings and credentials.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-103-AC-1 | Email enable, disable and show preserve protected SMTP input, address validation and redacted output. Invalid port, missing credential or disabled email with email reset mode causes no invalid persisted configuration. Email test returns `identity_invalid` for an invalid recipient before cluster access. With a valid recipient, a non-elevated principal or missing port-forward authority is refused before the email request. The host requires the Deployment to have observed its current generation and matches the live pod, its declared settings sources and selected settings container to the current Deployment revision. It sends exactly one JSON POST to the pod-local loopback email-test route, follows no redirect and accepts only 2xx. A missing or ambiguous target, failed request or cancellation returns typed failure with no settings writes and no provider response text in output; cancellation also closes the request and reaps the port-forward before returning. | Test |
| FR-103-AC-2 | Registration and reset set/show round-trip all documented modes. Invalid values and selecting email reset without enabled email perform zero writes. | Test |
| FR-103-AC-3 | Social add, update, list, show and removal preserve unrelated or legacy values and redact credentials. Invalid provider shape or normalized key collision fails before writing. Removing the last provider disables social login. | Test |
| FR-103-AC-4 | Denied or malformed reads prevent writes. A conflict, failure between writes, or timeout reports the last confirmed stage. Retry observes resource versions and deployment generation, preserving unrelated concurrent values and skipping an already requested rollout. | Test |
| FR-103-AC-5 | After social removal writes its ConfigMap change, an external writer restores the reference without changing the Secret version. The restored reference still resolves, and observing it reports conflict. Removal and a fresh retry issue zero Secret-key deletions, and a completed reference removal reports deferred cleanup. | Test |
| FR-103-AC-6 | An external writer replaces or removes the selected credential after publication or while rollout runs. Each case returns conflict or unresolved with no success result. Before a rollout request, observed drift prevents that request. Unrelated keys survive. | Test |
| FR-103-AC-7 | The released chart's `fastapi` container, beside a sidecar, admits a settings mutation. No container or two containers declaring both settings sources refuse it. | Test |

## Dependencies

- [Identity namespace contract](./auth.md) supplies resource placement and rollout transport.
- [Operation authority](./FR-095-bind-local-identity-authority.md) supplies the Kubernetes and service preflight contract.

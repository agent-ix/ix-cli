---
id: FR-070
title: "Reconcile the selected cluster's wildcard TLS certificates"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-010"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-037"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
---

## Description

When `ix local cluster refresh-cert` is invoked, the controller SHALL reconcile the selected kind cluster's two managed LAN leaf certificates to its configured suffixes.

## Inputs

`CertificateRefreshMode` is `Apply` by default and `IfNeeded` with `--if-needed`. The desired DNS SAN set contains one `*.<host>` entry per effective configured LAN suffix. The configuration precedence and canonical first suffix come from [the ingress config contract](./FR-037-multi-host-ingress-config.md). External and Cloudflare hostnames are separate inputs and cannot implicitly expand the LAN SAN set.

| Certificate key | Issued Secret key |
|---|---|
| `default/ix-dev-wildcard-cert` | `default/ix-dev-wildcard-tls` |
| `ingress-nginx/ix-tls` | `ingress-nginx/ix-tls` |

## Behavior

In `Apply` mode, the controller SHALL submit both desired Certificate resources using `ix-local-issuer`. An apply of already-current configuration can converge without a new serial or key. In `IfNeeded` mode, the controller SHALL skip writes only if both Certificates are ready and their issued leaf SAN sets each cover every requested wildcard. Extra SANs are allowed on that no-write path. Bare names do not cover wildcard SANs. An authoritative missing or stale Certificate or Secret triggers reconciliation. The controller SHALL distinguish other read errors, malformed payloads and unmanaged resource conflicts from absence.

When reconciliation needs writes, the controller SHALL apply only the two managed Certificates and await evidence that each requested resource is ready for the current intent and its issued Secret covers the requested SANs. An older Ready condition or pre-existing Secret lacking a newly requested wildcard cannot satisfy readiness. Wait within the configured positive certificate deadline (default 120 seconds). A deadline, a rejected apply or an unproven result yields a named failure. Cancellation shall stop new effects and preserve the result of any completed apply for an observation-led retry.

The controller SHALL report applied or already covered and list the issued ingress DNS SANs. The controller SHALL leave issuers, the CA, ingress controller patches, trust stores and unrelated resources untouched. The certificate controller owns publication of issued Secrets. Shared bootstrap and deployment callers pass the same cluster target when invoking certificate reconciliation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-070-AC-1 | For two configured LAN suffixes in default mode, both named Certificates use the selected issuer and SAN set. Both issued Secrets confirm coverage before success. Neighboring Certificates, CA data, ingress configuration and trust stores have zero writes. | Test |
| FR-070-AC-2 | `--if-needed` given both issued leaf certificates covering the requested wildcard set makes zero writes, even with extra SANs. If only ingress is current, the wildcard remains eligible for reconciliation. A bare host fails the wildcard coverage check. | Test |
| FR-070-AC-3 | A delayed old Ready condition with an old SAN set, denied read or malformed response cannot yield success as already covered. A stale issuance does not pass readiness and a timeout identifies the outstanding Certificates. | Test |
| FR-070-AC-4 | After cancellation or failure after the first apply, the next `--if-needed` invocation detects incomplete state, converges both Certificates and verifies their current coverage without CA or trust changes. | Test |

## Dependencies

In npm, `cluster-cert.ts` reapplies the two resources in default mode, gates conditional mode from the ingress Secret alone, and polls the Ready condition without checking actual new SANs. Rust adds checks for both issued leaves and current intent so partial refresh and stale readiness cannot masquerade as completion.

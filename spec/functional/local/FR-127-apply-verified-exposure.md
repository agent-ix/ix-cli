---
id: FR-127
title: "Apply only the selected entry's tunnel exposure"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-011"
    type: satisfies
---
# FR-127: Apply only the selected entry's tunnel exposure

## Description

When explicit exposure is admitted, the controller SHALL mutate only the selected release's owned tunnel projection.

## Behavior

An umbrella exposes its declared entry subchart through `<entry>.ix-service.ingress`, and a service through `ix-service.ingress`. Missing or unsupported chart metadata refuses the operation. Resolve the exact installed version and current values from the existing deployment provider. Reuse them to build a minimal overlay. Preserve LAN-facing settings, unrelated hosts, sibling values and other owners' tunnel settings. Resolve every explicit or derived host to a validated fully qualified name and require current `RoutingAdmission` binding the routing profile revision, release key, entry path and exact hostname. Apply this admission at every route mutation, including replacements after a domain change and Helm deployment overlays. A missing, revoked, changed or out-of-scope profile causes zero route writes and preserves existing intent and applied projection. The provider must verify that admitted hosts reach the intended entry and that opted-out siblings stay private.

The owned projection contains only the values and rendered hosts that the exposure adds.

| Desired host | Values in the overlay | Rendered host |
|---|---|---|
| Derived from the base domain | The domain in `global.tunnelBaseDomains` and `exposeOnTunnel: true` on the entry | The entry's full name under the domain |
| Explicit hostname | The hostname in `extraHosts` on the entry | The hostname |

An explicit hostname sets no toggle, so it does not also publish the derived name. The entry's full name is its `fullnameOverride`, or the release name when no override is set. The overlay carries only the keys in this table that the old or new projection owns, with complete lists for the list keys. A value that is already present without recorded ownership is a conflict. A sibling toggle counts as on unless its value is false, null, zero or an empty string, as in a Helm template. Turning on the toggle while another tunnel domain is present, or adding a domain while a sibling has the toggle on, would publish an unadmitted host and is a conflict. The same hostname, a matching wildcard or a default rule on any other Ingress is a conflict. A disabled entry ingress is refused.

Read the routing admission again immediately before the durable write. A changed profile revision refuses.

Persist `PendingExposure` before calling Helm. It stores the last verified owned projection, including observed absence for a first exposure, and the exact proposed owned delta with the release, entry and chart facts needed to distinguish them. Keep the last verified projection when the outcome is unresolved. Activate the proposed intent only after Helm and observed routing confirm it. A restart observes and classifies the owned projection as prior, proposed, mixed or unknown and makes zero route writes for pending application. An explicit retry requires current admission and a conclusive prior or proposed observation. It may confirm the already-present proposed projection or publish a newly verified plan based on the observed projection. Mixed or unknown evidence retains the marker and requires conclusive readback before retry.

Helm stores a failed upgrade as the newest revision, and `--reuse-values` still starts from the last deployed one. Plan from the values and the chart of the revision that Helm reuses, or from the failed revision when none was deployed. A route that is in place there and is observed needs no write. A write requires that the failed revision has the same chart and differs only in the entry's tunnel values, because the upgrade would otherwise discard another failed change. Any other failed revision refuses before a durable write. A mixed observation and this refusal both name a Helm rollback as the next step.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-127-AC-1 | Service and umbrella fixtures produce the exact intended ingress patch. Missing entry metadata and observed host conflicts cause zero Helm writes. | Test |
| FR-127-AC-2 | Explicit and derived names reach only the selected entry and preserve unrelated values. An unauthorized name or a changed or unavailable profile causes zero route writes and preserves any active intent. | Test |
| FR-127-AC-3 | After uncertain Helm outcome or final state publication on first exposure or replacement, restart distinguishes the recorded prior, proposed and mixed or unknown projections with zero route writes and retains the last verified projection. | Test |
| FR-127-AC-4 | Explicit retry after current admission can confirm an observed proposed projection without a Helm write or plan from the conclusively observed prior projection. Mixed or unknown observations refuse with zero writes and leave pending evidence intact. | Test |
| FR-127-AC-5 | After a failed application upgrade, a served route causes zero writes, and a missing route refuses with zero writes and keeps the application values. A failed exposure revision can be retried and removed. After a partly applied one, a Helm rollback makes both possible. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.

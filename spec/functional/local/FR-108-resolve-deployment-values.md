---
id: FR-108
title: "Resolve deployment values and overrides"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-046"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-037"
    type: requires
---

# Resolve deployment values and overrides

## Description

When IX validates deployable values, IX shall preserve Helm's value precedence
and the source or image behavior of each override.

## Behavior

Apply chart defaults first, then explicitly applied profile defaults, then the
source app repository overlay, then operator site values, then IX-computed
settings. An explicit option wins over its corresponding configured or
contributed default before serialization. Keep Helm's file and set semantics.
Send any file arguments before computed settings. Use string-valued overrides
for image tags and other legacy string fields without allowing field or
argument injection. Use `<config-root>/values.d/<requested-name>.yaml` for site
values and read every selected file before obtaining charts or running effects.
Accept an absent file. Reject unreadable files and YAML that does not decode to
a mapping. A YAML input that IX decodes from a values file, a packaged chart or a
rendered chart may expand, with every alias resolved, to at most 100,000 nodes and
8 MiB of text. Refuse a larger one before building it. Read an unquoted scalar of
a values file or a rendered chart the way Helm and Kubernetes read it: `yes`, `no`,
`on`, `off`, `y` and `n` are booleans, `0755` is octal, an underscore separates
digits, and `1.0` is the integer 1. A quoted scalar stays a string and a number stays
a number in the file that Helm receives. Refuse a text in which IX cannot locate the
scalars, so that none keeps another meaning. Perform Helm chart and
schema validation using the final values before mutation.

Choose the source app overlay from `values-<profile>.yaml`, `values-local.yaml`
or `values.yaml`, in that order. For each source app child, project `global`
and flatten the child's named mapping, with child keys winning within that
projection. Pass the repository projection before the site's projection. An
image chart or a standalone source chart receives its site mapping unprojected.
Display the applied file path once and keep its content out of ordinary reports.

Send `global.imageTag` for source mode using explicit `--tag` or its captured
configured tag. Send an image umbrella's explicit tag as `global.imageTag` and
an image service's explicit tag as `ix-service.image.tag`. Only image mode
forces `Always` when the explicit tag is absent or is `latest`. For an umbrella,
target that override at the applicable child values. Project global ingress and
host mounts, auth-service settings and the tunnel overlay at their existing key
paths. Apply tunnel intent only to its bound release and, for an umbrella,
its validated entry subchart. A missing or ambiguous entry cannot broaden the
scope of a tunnel override.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-108-AC-1 | Distinct sentinel values in chart defaults, explicit profile defaults, source repository overlay, site values and IX overrides yield the expected rendered value at each layer. Source child projections include `global` and their own mapping, and absent site values add no values file. | Test |
| FR-108-AC-2 | A malformed site file on the second requested release reports its path before either chart is acquired. A mapping that violates the chart's value schema refuses the whole plan before mutation. Reports display only the applied site path. | Test |
| FR-108-AC-3 | Source, service image and umbrella image fixtures preserve the specified tag keys, `Always` policy, ingress domains, mounts and auth-service scope. A delimiter in a string override is rejected or remains literal and cannot change a second key. An umbrella with a bound tunnel intent changes only its entry chart's ingress values. | Test |
| FR-108-AC-4 | A site value `off`, `0755`, `1_000` or `1.0` reaches the chart as `false`, 493, 1000 or 1, and the same text in quotes reaches it as a string. A site value `0.00005` reaches it as a number. A values file whose scalars IX cannot locate is refused. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Operator site values](./FR-046-site-values-per-app.md)
- [Ingress domain and tunnel keys](./FR-037-multi-host-ingress-config.md)

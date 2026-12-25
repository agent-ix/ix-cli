---
id: FR-170
title: "Admit a module's deployment definition"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-117"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: satisfies
---

# Admit a module's deployment definition

## Description

When a module artifact contains `ix-deploy.toml`, IX shall admit it as the
exact source of the module's server charts and profile defaults.

## Behavior

The module contract names servers, profiles and bundles. It has no field for a
chart or for default values. A module supplies both in an optional
`ix-deploy.toml` at the artifact root, next to `ix-module.toml`. The artifact
digest covers the file and everything it names.

```toml
schema = 1

[[servers]]
name = "api"
chart = "charts/api-1.2.0.tgz"
digest = "sha256:<64 lowercase hexadecimal digits>"

[[profiles]]
name = "development"

[[profiles.values]]
module = "example/services"
server = "api"
file = "defaults/api.yaml"
```

| Entry | Meaning |
|---|---|
| `servers` | The packaged Helm chart of one server that this module declares, with the digest of the chart archive. |
| `profiles` | Default chart values that one profile of this module gives to its own server members. `module` and `server` name the member. |

A bundle has no defaults of its own. It uses those of the profiles it contains.
Defaults are public content of the artifact and never hold a credential. A
credential is declared by reference in the chart's `ix-local.secrets.yaml`.

The definition is valid when all of these conditions hold.

- The file is a regular file of at most 256 KiB of UTF-8 TOML with `schema = 1`
  and no unknown field.
- Each server and each profile exists in the manifest and appears once.
- Each defaults entry names a server member of its profile, and names it once.
- Each path has portable relative components, crosses no symlink and names a
  regular file of at most 8 MiB in the artifact.
- The chart archive has the declared digest.

`ix install`, `ix link`, `ix module validate` and `ix module package` check the
definition. An invalid one returns `admission_rejected` with the reason
`invalid_deployment_definition`, and nothing is installed or packaged. The
check starts no process and contacts no cluster. It does not interpret the
chart or the values. The [deployment plan](../local/FR-171-plan-installed-profiles.md)
does that, and checks the definition again.

A server without an entry stays installable. It has no chart to deploy.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-170-AC-1 | A module with a valid definition installs and packages. Its server resolves to the declared chart path and digest, and its profile resolves to the declared defaults file for each named member, including a member in another module. A module without the file installs as before. | Test |
| FR-170-AC-2 | An unknown field, another schema number, an undeclared or repeated server or profile, a defaults entry for a contribution that is not a server member of the profile, and a repeated entry each return `admission_rejected` with `invalid_deployment_definition`. | Test |
| FR-170-AC-3 | An absolute path, a path with `..`, a symlink, a directory, a missing file, an oversized file and a chart with another digest each return the same refusal. | Test |
| FR-170-AC-4 | `ix install` with an invalid definition leaves the scope without a new receipt. `ix module validate` and `ix module package` report the same code and reason, and no package is written. | Test |

## Dependencies

- [Candidate verification and admission](./FR-061-verify-and-admit-module-candidates.md)
- [Profile and bundle membership](./FR-117-admit-locked-contributions.md)
- [Author validation](../authoring/FR-136-validate-module-candidate.md)
- [Typed deployment plan](../local/FR-105-typed-deployment-plan.md)

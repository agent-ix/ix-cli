---
id: FR-046
title: "Operator Site Values — Optional Per-App Values File Applied by ix local up"
type: FR
object: configuration
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-031"
    type: "extends"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-037"
    type: "extends"
    cardinality: "1:1"
---

## Description

Charts ship with empty site defaults (scrape targets, URLs and similar
operator-owned settings). `ix local up <app>` SHALL read an optional
operator-owned site values file for the app and pass it to Helm, in image mode
and in source mode.

### File location

The file is `values.d/<app>.yaml` inside the ix config root: the directory
that holds `config.d/local.yaml`, resolved by the same config-root resolution
as the persisted `local` plugin config (`$XDG_CONFIG_HOME/ix/`, falling back
to `~/.config/ix/`, or the runtime config-root override). `<app>` is the name
given to `ix local up`. The file is optional; no other location is read.

A named cluster with its own host data has its own `values.d` directory, which
[FR-184](./FR-184-cluster-host-ports.md) defines.

### Shape

The file is a YAML mapping in the shape of the app's umbrella chart values:
`global` at top level and each child chart's settings under the child's name.
For a single-service release the file is in the shape of that service's chart
values.

### Image mode

- Umbrella release: the file is passed with `-f` to the single umbrella
  `helm upgrade --install`.
- Single-service release: the file is passed with `-f` to that service's
  `helm upgrade --install`.

### Source mode

Each child release receives a generated values file holding the file's
`global` key plus the mapping under the key named after the child. It is
appended to the child's values files after the repo's profile overlay slice,
so a later `-f` wins and the operator's value overrides the repo's overlay.
A child with neither key receives no site file. A single-service source
install receives the site file unchanged, after the chart's own values file.

### Precedence

Values `ix` computes from `ix config` (`global.internalBaseDomain`,
`global.extraBaseDomains`, tunnel toggles, host mounts, `global.imageTag` and
the image-tag and pull-policy settings) are passed with `--set` and
`--set-string`. Helm applies `--set` values after every `-f` file, so these
keep precedence over the site file. The `-f` arguments are emitted before the
`--set` arguments.

### Absent and invalid files

- With no file present, the Helm arguments are exactly those emitted without
  this requirement.
- A file that cannot be read, is not valid YAML, or is not a YAML mapping
  fails `ix local up` before any chart pull, secret application or install,
  with an error that names the file.

### Several names and cluster bring-up

`ix local up <a> <b>` and `ix local cluster up` read the site values file of
every deployable they will install before the first one is installed, so an
invalid file for any of them fails the run before any pull or install.

### Output

In a human-readable preview, `ix local up` shows `Site values: <path>` for
each planned release that uses the file. After a live deployment, the final
human-readable report shows that line once per distinct file used by a release
that converged or was unchanged. A file used only by failed, blocked or
unstarted releases contributes no line. With no file, the line is absent.

`ix local init` keeps the line in its preflight display. JSON output keeps its
existing schema.

## Configuration

| Name | Scope | Type | Default | Description |
|---|---|---|---|---|
| `values.d/<app>.yaml` | runtime | YAML mapping file under the ix config root | (absent) | Operator-owned site values for `<app>`; umbrella shape for apps, chart shape for single services. Absent means no change to the Helm arguments. |

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-046-AC-1 | The site values file path for app `<app>` is `values.d/<app>.yaml` under the ix config root that also holds `config.d/local.yaml`, honoring `XDG_CONFIG_HOME`. | Test |
| FR-046-AC-2 | In image mode for an umbrella app with a site values file, the single `helm upgrade --install` carries `-f <file>` before every `--set` and `--set-string` argument. | Test |
| FR-046-AC-3 | In image mode for a single service with a site values file, its `helm upgrade --install` carries `-f <file>` before every `--set` and `--set-string` argument. | Test |
| FR-046-AC-4 | In source mode for an app, each child release's values files end with a generated file holding the site file's `global` key plus the mapping under the key named after the child, after the repo overlay slice; a child absent from the file and without `global` receives none. | Test |
| FR-046-AC-5 | With no site values file, the Helm arguments in image and source mode are identical to those emitted without this requirement. | Test |
| FR-046-AC-6 | A site values file that is unreadable, invalid YAML, or not a mapping makes `ix local up` fail before any pull, secret application or install, and the error names the file. | Test |
| FR-046-AC-7 | When a site values file is applied, the `ix local up` output contains one line `Site values: <path>`; with no file the line is absent. | Test |

- **FR-046-AC-1**: The site values file path for app `<app>` is
  `values.d/<app>.yaml` under the ix config root that also holds
  `config.d/local.yaml`, honoring `XDG_CONFIG_HOME`.
- **FR-046-AC-2**: In image mode for an umbrella app with a site values file,
  the single `helm upgrade --install` carries `-f <file>` before every `--set`
  and `--set-string` argument.
- **FR-046-AC-3**: In image mode for a single service with a site values file,
  its `helm upgrade --install` carries `-f <file>` before every `--set` and
  `--set-string` argument.
- **FR-046-AC-4**: In source mode for an app, each child release's values
  files end with a generated file holding the site file's `global` key plus
  the mapping under the key named after the child, after the repo overlay slice; a child absent from the file
  and without `global` receives none.
- **FR-046-AC-5**: With no site values file, the Helm arguments in image and
  source mode are identical to those emitted without this requirement.
- **FR-046-AC-6**: A site values file that is unreadable, invalid YAML, or not
  a mapping makes `ix local up` fail before any pull, secret application or
  install, and the error names the file.
- **FR-046-AC-7**: When a site values file is applied, the `ix local up`
  output contains one line `Site values: <path>`; with no file the line is
  absent.

## Constraints

- **FR-046-CON-1**: The site values file is operator-owned and never written
  by `ix`.
- **FR-046-CON-2**: Values `ix` sets from `ix config` MUST keep precedence over
  the site values file (see Precedence).

## Dependencies

- **extends**: ix-cli/spec/functional/local/[FR-031](./FR-031-umbrella-install.md)
- **extends**: ix-cli/spec/functional/local/[FR-037](./FR-037-multi-host-ingress-config.md)

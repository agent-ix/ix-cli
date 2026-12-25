---
id: FR-148
title: "Create module and element repositories from built-in templates"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-147"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-013"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
---

# Create module and element repositories from built-in templates

## Description

When the operator starts an IX module repository or a new element, the elements
controller shall render a template built into IX through the scaffold path of
FR-147, without a network request, a cache or an external renderer.

## Behavior

### Module repository

`ix elements init ix-module <name>` creates a Rust repository for one module.
The module ID is `<org>/<slug>`, where the slug is the npm slug of the name.
The artifact directory is `module/`. It holds `ix-module.toml` with one
passthrough command whose root is the slug and whose executable is
`bin/ix-<slug>`, and a host requirement that accepts the running IX version. The
README gives the build command that installs the executable in the artifact
directory and the command that links it.

The generated manifest is read with the public `ix-module` contract before
publication. An organization or name that is not a valid module identity, and a
command root that the host reserves, are refused. This template creates a
repository. Module package creation, validation and packaging belong to the
module authoring commands.

### Element repository

`ix elements new <name>` creates `<name>-cookiecutter`, a cookiecutter template
repository with `cookiecutter.json`, `spec/`, `hooks/` and
`{{ cookiecutter.project_slug }}/`. The element type uses lowercase ASCII
letters, digits and single hyphens and starts with a letter. A `-cookiecutter` suffix
on the argument is accepted once. `spec/spec.md` declares
`component_type: template` and `template_for: [<name>]`. The output passes the
template validation of FR-146.

The command accepts the `--org`, `--output-dir`, `--no-git` and `--no-github`
switches of `init`. After it creates the GitHub repository, it adds the topic
with `gh repo edit <org>/<directory> --add-topic ix-element`. The completion
line tells the operator to add the organization as a tap unless that tap or
that repository is configured.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-148-AC-1 | `init ix-module` succeeds offline with no `cookiecutter`, cache or tap file. The generated crate builds with its documented command, and the artifact directory passes `ix-module` admission for the generated identity and the running host version. The built command runs. | Test |
| FR-148-AC-2 | An invalid module identity and a host-reserved command root are refused with an empty output directory. | Test |
| FR-148-AC-3 | `new` produces the required layout and frontmatter. The result passes template validation and, when committed and selected as an element, scaffolds a project. | Test |
| FR-148-AC-4 | `new` creates the repository and then adds the `ix-element` topic. The `--no-git` and `--no-github` switches skip the calls they name. The tap instruction appears only when the organization is not configured. | Test |

## Dependencies

- [npm authoring requirements](./FR-013-elements-new.md)
- [Shared module contract](https://github.com/agent-ix/ix-module/blob/main/spec/functional/FR-001-module-manifest.md)
- [Module lifecycle commands](../modules/FR-115-module-lifecycle-commands.md)

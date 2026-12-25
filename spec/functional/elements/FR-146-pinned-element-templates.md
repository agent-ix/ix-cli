---
id: FR-146
title: "Pin, cache and validate element templates"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-145"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: requires
---

# Pin, cache and validate element templates

## Description

When an element is selected for scaffolding, the elements controller shall
resolve the element to one repository revision, read exactly that revision and
validate the template before staging a project directory.

## Behavior

### Selection

A selector containing `/` names a marketplace contribution as
`<publisher>/<module>:<element>`. Any other selector is an element type. A
built-in template takes its type first. Otherwise the first tap in tap order
that supplies the type wins, as in npm IX. A tap that cannot be read stops the
selection, so a later tap never replaces an unread earlier one. An unknown type
is refused.

Every repository-backed selection is the shared `ElementContribution` from the
public `ix-module` contract. It holds the repository, a full commit ID and an
optional template directory. A tap selection resolves the repository's default
branch to a commit each time it is used online. With `--offline`, it uses the
commit from the last successful online use. A use is successful when the
template passes validation and renders a valid project. A later failure to
publish, commit or create the remote does not change that. An unsuccessful use
keeps the earlier commit for offline use.

The full commit ID names a commit itself. The object ID of an annotated tag is
refused on every use, and a cached copy of the tag does not change that.

### Marketplace contributions

A marketplace element is available when its module is installed and active in
the selected scope. `--project` selects the installation scope of the current
project. The user scope is the default. The controller selects the exact scope, receipt and
activation and reads the declaration from the verified artifact under a current
receipt lease. Fetching runs without a lease. A new lease on the same binding
is required before staging starts, and the artifact stays pinned until the
project is published. Installing and activating a module trusts the template
hooks of its elements. A missing, inactive, stale, untrusted or wrong-scope
binding returns its lifecycle code and stages nothing.

### Template cache

Templates are cached as bare Git repositories, one for each complete repository
URL, under `elements/templates/` in the cache root. A cached commit is used
without a network request. Offline use of an uncached commit is refused.
Acquisition uses the operator's Git credentials, because element repositories
can be private, and never prompts on the terminal. Reading files from the cache
ignores operator and system Git configuration, runs no Git hook or filter, and
writes the exact committed files to a private directory.

### Validation

A template root contains a regular `cookiecutter.json` holding a JSON object
that declares `project_name`, and exactly one directory whose name is a
cookiecutter expression. A symbolic link in the template must resolve inside
the template root. A violation is refused before the renderer runs.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-146-AC-1 | Online selection pins the current commit and materializes its exact files. With the origin deleted, `--offline` scaffolds the same commit from cache. An uncached template or commit is refused offline. | Test |
| FR-146-AC-2 | Two owners with the same repository name keep separate cached templates. The first tap in order supplies a shared type. A failed earlier tap stops the selection. | Test |
| FR-146-AC-3 | A missing or malformed `cookiecutter.json`, a missing `project_name`, no project directory, two project directories, and an absolute, escaping or dangling link are each refused before the renderer runs, with an empty output directory. | Test |
| FR-146-AC-4 | An active marketplace element scaffolds its declared revision and directory from cache. A module that is removed or replaced while the template is fetched, a binding from another scope, an inactive module and revoked trust each return their lifecycle code with zero stages and zero renderer starts. | Test |
| FR-146-AC-5 | Repository hooks, filters and the operator's Git configuration have no effect on materialized files. | Test |
| FR-146-AC-6 | After one successful online use, an online use of a newer commit that fails validation or rendering leaves `--offline` on the earlier commit. | Test |
| FR-146-AC-7 | The object ID of an annotated tag is refused with the same error on the first online use, on a repeated use and on a later offline use. | Test |

## Dependencies

- [Receipt leases](../modules/FR-064-authorize-module-use.md)
- [Contribution handoff](../host/FR-052-module-contribution-integration.md)
- [Shared element contract](https://github.com/agent-ix/ix-module/blob/main/spec/functional/FR-001-module-manifest.md)

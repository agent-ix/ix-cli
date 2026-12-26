---
id: FR-013
title: "ix elements new"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/stakeholder/StR-001"
    type: "implements"
    cardinality: "N:1"
---

## Moved under [FR-206](../host/FR-206-retire-typescript-packages.md)

FR-148 owns built-in scaffolds and collision refusal.

Source paths, test runners and framework class names below describe the pinned
[npm baseline](../../../docs/compatibility.md). The named successors govern the
native host. Keep the observable behavior except for documented differences.

## Description

`ix elements new <name>` scaffolds a new element type: a cookiecutter repo with correct `spec/spec.md` frontmatter and the `ix-element` GitHub topic set.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-013-AC-1 | Creates a new repo from a meta-template (`element-cookiecutter-cookiecutter`) with directory structure: `spec/`, `hooks/`, `{{ cookiecutter.project_slug }}/`. | Test |
| FR-013-AC-2 | `spec/spec.md` is initialised with `component_type: template` and `template_for: [<name>]` in YAML frontmatter. | Test |
| FR-013-AC-3 | Sets `ix-element` GitHub topic via `gh repo edit --add-topic ix-element`. | Test |
| FR-013-AC-4 | Instructs user to add their org as a tap if not already present. | Test |


- **FR-013-AC-1**: Creates a new repo from a meta-template (`element-cookiecutter-cookiecutter`) with directory structure: `spec/`, `hooks/`, `{{ cookiecutter.project_slug }}/`.
- **FR-013-AC-2**: `spec/spec.md` is initialised with `component_type: template` and `template_for: [<name>]` in YAML frontmatter.
- **FR-013-AC-3**: Sets `ix-element` GitHub topic via `gh repo edit --add-topic ix-element`.
- **FR-013-AC-4**: Instructs user to add their org as a tap if not already present.

## Implementation Notes

- Requires a `element-cookiecutter-cookiecutter` meta-template (tracked as future work — current implementation prints manual steps).
- Once the meta-template exists, this command follows the same clone → cookiecutter → git → gh flow as `ix elements init`.

## Dependencies

- **implements**: ix-cli/spec/stakeholder/[StR-001](../../stakeholder/StR-001-unified-cli-entry-point.md)

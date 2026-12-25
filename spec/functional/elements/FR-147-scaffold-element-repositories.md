---
id: FR-147
title: "Scaffold a repository without replacing existing work"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-146"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-011"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
---

# Scaffold a repository without replacing existing work

## Description

When the operator initializes a repository from an element, the elements
controller shall render it in a private staging directory and publish one
validated project directory to an unoccupied destination.

## Behavior

`ix elements init <type> <name>` keeps the npm arguments and switches. The
output directory defaults to the working directory and is created if absent. A
project name with a path separator, a `..` sequence, a brace, a control
character, or no ASCII letter or digit is refused. `cookiecutter` evaluates the
name as a Jinja template, so a name that contains an opening delimiter set by
the template's `_jinja2_env_vars` is refused too. The expected directory is the npm slug of the
name.

States and transitions are as follows.

| State | Next | Failure result |
|---|---|---|
| Requested | Staged, after the name, selector, template and expected destination are accepted | Nothing is written to the output directory |
| Staged | Published, after the output is validated | The staging directory is removed and nothing is published |
| Published | Committed, unless `--no-git` | The project stays. The diagnostic names its path and the step that failed |
| Committed | Remote, unless `--no-github` | The project and its commit stay. The diagnostic names its path and the step that failed |

Staging happens in a private `.ix-elements-*` directory inside the output
directory, so publication is one rename on one filesystem. A repository-backed
template is rendered by the installed `cookiecutter` with `--no-input`,
`project_name=<name>` and `org=<org>`. Renderer output goes to stderr.

Template hooks are programs from the template repository. They run in the staging
directory with the operator's rights and are not isolated. The operator trusts
them by adding the tap ([FR-144](./FR-144-element-tap-sources.md)) or by
installing the module. The renderer and its hooks receive only the variables that
[FR-049](../host/FR-049-host-dispatch-lifecycle.md) allows a module child. They
receive no token variable from the caller's environment.

Every program that IX starts for a scaffold works on the new project. IX removes
the variables that select a Git repository, such as `GIT_DIR` and
`GIT_WORK_TREE`, from the environment of `git`, `gh` and `cookiecutter`.

Valid output is exactly one directory, which is not a link and whose name uses
ASCII letters, digits, `_`, `.` and `-`, starts with a letter, digit or `_`.
The template chooses that name, so the destination is checked again for the
generated name. Publication claims the destination exclusively. An existing
file, directory or link is never replaced, including one created after the
first check.

After publication, IX runs `git init -b main`, `git add -A` and a commit with
the message `feat: scaffold from <template> (<type>)`. A project whose template
already created a repository keeps it. IX then runs `gh repo create
<org>/<directory> --private --source=. --remote=origin --push`. `--no-git`
skips both steps. `--no-github` skips the second. A program that is missing at
either step is a failure of that step, because the project is already published. A retry for an occupied
destination reports the path and whether a Git repository is present there, and
changes nothing.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-147-AC-1 | A successful run publishes only the generated directory with its files and executable modes, and leaves no staging directory. A missing output directory is created. | Test |
| FR-147-AC-2 | Names with separators, `..`, braces, control characters or no usable character, a name with a delimiter declared by the template, and a GitHub organization outside ASCII letters, digits and `-`, are refused before staging. | Test |
| FR-147-AC-3 | An existing file, directory, empty directory or dangling link at the destination is refused with its content unchanged, both before staging and when it appears during rendering. The retry diagnostic reports the path and Git state. | Test |
| FR-147-AC-4 | A renderer failure, two generated directories, a generated link and a generated file each leave the output directory unchanged. | Test |
| FR-147-AC-5 | Default switches run the commit and the exact `gh` call. `--no-github` runs only the commit. `--no-git` runs neither. `--org` reaches the renderer and the `gh` call. | Test |
| FR-147-AC-6 | A failed commit or `gh` call keeps the published project, exits nonzero, and reports the path and the failed step. A tool missing before publication returns a typed prerequisite error that names it and publishes nothing. A tool missing after publication is a failed step with the Partial outcome, and the message names the tool and the project path. | Test |
| FR-147-AC-7 | With `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE` set for another repository, `git`, `gh` and the renderer receive none of them, and that repository is unchanged. | Test |
| FR-147-AC-8 | The renderer receives `PATH` and `HOME` and none of the token variables that discovery accepts. | Test |

## Dependencies

- [npm initialization requirements](./FR-011-elements-init.md)
- [Template selection and validation](./FR-146-pinned-element-templates.md)
- [Child environment](../host/FR-049-host-dispatch-lifecycle.md)

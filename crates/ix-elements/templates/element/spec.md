---
type: master-requirements
name: {name}-cookiecutter
org: {organization}
component_type: template
relationships: []
template_for:
  - {name}
---

# Master Requirements Specification

## Purpose

This repository is the cookiecutter template that `ix elements init {name}` uses to create a repository.

## Scope

In scope are the template variables, the generated files and the generation hooks. The later behavior of a generated repository is out of scope.

## System Overview

`cookiecutter.json` declares the variables. IX passes `project_name` and `org`, and cookiecutter renders the project directory.

## Requirements Architecture

Functional requirements in `spec/functional/` define the generated files and hooks.

## References

- [Cookiecutter](https://cookiecutter.readthedocs.io/)

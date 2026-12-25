# {name}-cookiecutter

Element template for `ix elements init {name} <project>`.

- `cookiecutter.json` declares the template variables. IX passes `project_name`
  and `org`.
- `{{{{ cookiecutter.project_slug }}}}/` holds the generated repository.
- `hooks/` holds optional generation hooks.
- `spec/` holds the template requirements.

IX discovers this repository through the `ix-element` GitHub topic when
`github.com/{organization}` is a configured element tap. IX uses the committed
default branch.

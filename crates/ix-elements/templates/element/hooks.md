# Generation hooks

Cookiecutter runs `pre_gen_project` before it writes the project and
`post_gen_project` after. Each hook is a script in this directory and runs in the
generated directory. IX moves that directory to its destination after the hooks
finish, so a hook must not store its absolute path.

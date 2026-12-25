# {slug}

The `{organization}/{slug}` module adds the `ix {slug}` command to IX.

`module/` is the module artifact. It holds the manifest `ix-module.toml` and the
executable. Build the executable and link the artifact with these commands.

```sh
cargo install --path . --root module --no-track --force
ix link module
ix {slug}
```

Edit `src/main.rs` to change the command. Declare further commands and
contributions in `module/ix-module.toml`, using the
[IX module contract](https://github.com/agent-ix/ix-module).

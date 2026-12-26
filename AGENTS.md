# ix-cli

See [CLAUDE.md](CLAUDE.md) for the engineering contracts.

## Commands

Run Cargo at the repository root. Use the current ticket on shared hosts.
For example, to check the retained distribution and launcher:

```text
ix-build run --ticket AGE-2382 --class point -- cargo test --locked -p ix-dist --test retirement --test candidate -j 4 -- --test-threads=4
```

`make check-local-report` checks the published report schema. Replay uses the
[separate pinned baseline](docs/compatibility.md). Keep the switch and rollback
procedure in [Switch from npm](docs/switch-from-npm.md).

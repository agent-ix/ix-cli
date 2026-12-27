# ix-cli

The Cargo workspace builds the Rust host in `crates/ix`. Cluster, deployment and
exposure logic live in `ix-cluster`, `ix-deploy` and `ix-tunnel`. `ix-elements`
owns tap discovery and scaffolding. `ix-dist` packages the native archives and
the npm launcher. Preserve the rollback readers and the independent replay
under `tests/compatibility`.

## Commands

Run Cargo at the repository root. Use the current ticket on shared hosts.
For example, to check the retained distribution and launcher:

```text
ix-build run --ticket AGE-2382 --class point -- cargo test --locked -p ix-dist --test retirement --test candidate -j 4 -- --test-threads=4
```

`make check-local-report` checks the published report schema. Replay uses the
[separate pinned baseline](docs/compatibility.md). Keep the switch and rollback
procedure in [Switch from npm](docs/switch-from-npm.md).

## Engineering contracts

- For every change, including tests, documentation, and tooling, apply `/rust-style` and `/specify` alongside these repository rules.
- Apply these standards to every change, including tests, documentation, and tooling.
- Define behavior through typed contracts. Use domain types that make invalid or ambiguous values difficult to represent; avoid unvalidated `any`, stringly typed state, and duplicate interface shapes.
- State the invariants a change relies on and preserve them at module boundaries. Validate caller-controlled data and return explicit, typed failures instead of relying on incidental exceptions or malformed state.
- For stateful behavior, define the states, allowed transitions, and outcomes for failure and recovery. Keep stateless behavior stateless; do not add state machinery without a stateful requirement.
- Specify and test success, invalid input, failure, boundary, and recovery behavior where applicable. Tests should assert observable behavior and setup should not mask the failure they are intended to catch.
- Keep requirements, implementation, and tests traceable. Add or update the owning spec before implementing new behavior, link tests to requirement criteria using the repository's established trace convention, and use implementation tags where supported. Do not hand-edit generated test matrices.
- Documentation and tooling changes must describe and enforce the same contracts as the implementation; do not create a second source of truth.

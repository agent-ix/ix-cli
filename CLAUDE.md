# ix-cli

The `make` commands below apply to the legacy npm workspace only and run recursively across npm packages unless noted. The standalone Rust compatibility replay and its focused test commands are documented in [Compatibility replay usage](docs/compatibility.md#usage) and [examples](docs/compatibility.md#examples).

## Commands

```bash
make build                      # build all packages
make test                       # test all packages
make lint                       # eslint + prettier check all packages
make format                     # prettier format all packages
make install                    # install all workspace dependencies
make update-lock                # update pnpm-lock.yaml
make version                    # show computed version
make info                       # show git info
make check-local-report         # check the local report against its published schema (Rust)
make use-local p=<pkg>          # switch dep to local npm.ix
make use-upstream p=<pkg>       # switch dep back to upstream
```

## Structure

```
packages/    # publishable libraries
apps/        # executable apps (e.g. CLI binaries)
scripts/     # build tooling (build-tools.js, help.js)
```

Each package under `packages/` and `apps/` has its own `package.json`, `tsconfig.json`, and `vite.config.ts`.
Extend the root `tsconfig.json` in each package: `"extends": "../../tsconfig.json"`.

## Engineering contracts

- For every change, including tests, documentation, and tooling, apply `/rust-style` and `/specify` alongside these repository rules.
- Apply these standards to every change, including tests, documentation, and tooling.
- Define behavior through typed contracts. Use domain types that make invalid or ambiguous values difficult to represent; avoid unvalidated `any`, stringly typed state, and duplicate interface shapes.
- State the invariants a change relies on and preserve them at module boundaries. Validate caller-controlled data and return explicit, typed failures instead of relying on incidental exceptions or malformed state.
- For stateful behavior, define the states, allowed transitions, and outcomes for failure and recovery. Keep stateless behavior stateless; do not add state machinery without a stateful requirement.
- Specify and test success, invalid input, failure, boundary, and recovery behavior where applicable. Tests should assert observable behavior and setup should not mask the failure they are intended to catch.
- Keep requirements, implementation, and tests traceable. Add or update the owning spec before implementing new behavior, link tests to requirement criteria using the repository's established trace convention, and use implementation tags where supported. Do not hand-edit generated test matrices.
- Documentation and tooling changes must describe and enforce the same contracts as the implementation; do not create a second source of truth.

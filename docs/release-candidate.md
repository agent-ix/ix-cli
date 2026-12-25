# Native release candidate

A release candidate is one `ix` binary packaged twice, as a native archive and
as a private npm package, with a record of its inputs. The procedure publishes,
tags, signs and uploads nothing. The TypeScript `ix`, public channels and other
tools' installs stay as they are.

Requirements: [packaging](../spec/functional/host/FR-190-package-native-candidate.md),
[verification](../spec/functional/host/FR-191-verify-staged-candidate.md) and
[rollback](../spec/functional/host/FR-192-restore-supported-previous-binary.md).

## Before you start

- Linux or macOS with `git`, `cargo`, `npm` and `strip`. One run produces one
  target: the one of the host that builds it.
- A clean checkout of the revision to release. A binary built from a modified
  tree is refused.
- The revision of the previous Rust build that operators can return to.
- A build directory for each build that no other checkout or revision uses. Leave
  `CARGO_TARGET_DIR` unset for `cargo install`. Cargo judges freshness by file
  times, so a shared directory can reuse code compiled from another checkout.

## Build, pack and verify

```sh
cargo install --git https://github.com/agent-ix/ix-cli --rev <previous-revision> \
  --locked --root <previous-dir> ix
cargo build --release --locked -p ix --bin ix --examples
target/release/examples/release-candidate pack \
  --binary target/release/ix \
  --previous <previous-dir>/bin/ix \
  --out <staging-dir>
target/release/examples/release-candidate verify \
  --candidate <staging-dir> \
  --previous <previous-dir>/bin/ix \
  --modules target/release/examples \
  --legacy <path-to-the-typescript-ix>
```

The staging directory then holds:

| File | Content |
|---|---|
| `ix-<version>-<os>-<arch>.tar.gz` | `ix` and `LICENSE`, in a directory with the archive's name |
| `agent-ix-ix-native-<os>-<cpu>-<version>.tgz` | The same `ix` as a private npm package |
| `candidate.json` | Version, target, source revision, `Cargo.lock` digest, Git dependencies, toolchain, digests, previous build, persistence formats and publication state |
| `verification.json` | Written only when every check passes: digests and the base and activated command inventories |

`--legacy` is optional and confirms that the named executable keeps its bytes.

## Command inventory

The base installation has no optional module. `ix login`, `ix logout`,
`ix whoami` and `ix flow` are added by installing
[`agent-ix/auth` and `agent-ix/flow`](./optional-modules.md). The modules are
not part of the candidate packages. `verification.json` lists both inventories
for the candidate.

## Rollout

1. Record the source-availability and license decision. Pass it to `pack` with
   `--source-availability "<decision record>"`. Without it the record says that
   no decision exists, and the candidate stays private.
2. Run the procedure on each target and keep every staging directory private.
3. Install beside the TypeScript `ix`, in a directory of its own. Never install
   into the global npm prefix or over the existing `ix` on `PATH`.

   ```sh
   mkdir -p <native-dir>
   tar -xzf <staging-dir>/ix-<version>-<os>-<arch>.tar.gz -C <native-dir>
   npm install --offline --ignore-scripts --prefix <npm-dir> <staging-dir>/agent-ix-ix-native-<os>-<cpu>-<version>.tgz
   ```

4. Run the installed binary by its full path, which for the archive is
   `<native-dir>/ix-<version>-<os>-<arch>/ix`. `ix update` reports manual
   instructions for both installs, because neither has a Cargo receipt.
5. Publishing, changing the default `ix` and changing other tools' installs each
   need their own decision. None of them is part of this procedure.

## Rollback

Keep the previous binary and the staging directory while the candidate is
installed.

```sh
target/release/examples/release-candidate rollback \
  --candidate <staging-dir> \
  --install <installed-ix> \
  --previous <previous-dir>/bin/ix \
  --config-root <ix-config-root>
```

The command replaces only the recorded candidate binary, and only with the exact
previous binary that `pack` recorded. First that binary reads the configuration,
module state, marketplace sources and element taps. With tunnel records it also
runs `tunnel status`, which needs the cluster to be reachable. If any of these
fails, the command reports `incompatible_state` and
changes nothing. It checks user scope. Run it from a project directory to check
that project's configuration as well.

After a rollback the npm package metadata still names the candidate. Remove the
`<npm-dir>` prefix to remove the install.

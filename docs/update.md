# Update the Rust `ix` and check its environment

The Rust `ix` updates itself through the package manager that installed it: npm for
the global package `@agent-ix/ix`, or Cargo for
`https://github.com/agent-ix/ix-cli`. For any other installation, it prints the
command to run and changes nothing.

```sh
ix update --check            # report the available version or commit
ix update --check --offline  # report the last cached check of a Cargo installation
ix update                    # update through npm or Cargo
ix doctor                    # check the installation and its external tools
```

## npm installations

`ix update` installs the version behind the `latest` tag on
`https://registry.npmjs.org/` if it is newer than yours. It uses the npm of the same
prefix, or else the first one on `PATH`. It ignores another registry that npm has
for the `@agent-ix` scope. An installation in a project directory is not updated.

`ix` keeps a copy of the package until the new `ix` command runs. If it does not run, `ix`
restores the copy and returns `update_rolled_back`. After an update, the report
shows the command that returns to the previous version.

If npm's global directory belongs to another user, for example root, then `ix update`
returns `update_failed` and changes nothing. Update with the rights of that user.

## Ownership and pins of a Cargo installation

For Cargo, `ix update` compares three facts: the path of the running binary, Cargo's install
root and Cargo's receipt. If they do not agree, the owner is unconfirmed and the
report names the fact that failed.

An installation made with `--rev`, `--tag` or `--branch` is pinned. `ix` never
replaces a pinned binary. To drop the pin, install without a selector:

```sh
cargo install --git https://github.com/agent-ix/ix-cli --locked --force ix
```

## Rollback of a Cargo installation

`ix` keeps the previous binary until the new one reports the commit in Cargo's
receipt. If the new binary fails that check, `ix` restores the previous one and
returns `update_rolled_back`. The receipt then names the rejected commit, so
updates stop until you run the `cargo install` command in the message.

After a successful update, the report shows the command that returns to the
previous commit. That command pins the installation.

## Notices and automatic installation

After a successful command in a terminal, a Cargo installation of `ix` can report a newer
commit. It reads the repository at most once per `updateCheck.intervalHours` and caches
the result. Scripts, CI and `--offline` commands get no check and no notice. An npm
installation checks only when you run `ix update --check`.

| Setting | Default | Effect |
|---|---|---|
| `updateCheck.enabled` | `true` | Check for a newer commit |
| `updateCheck.intervalHours` | `24` | Hours between checks |
| `autoInstall` in `config.d/update.yaml` | `false` | Install a newer commit after a fresh check |

`updateCheck.enabled` accepts only `true` or `false`. `IX_UPDATE_CHECK=false`
disables checks, as does any other value except `true`.
`IX_UPDATE_AUTO_INSTALL=true` enables installation. A project file or another
configuration root cannot enable installation.

## Installed modules

### Marketplace installs

The previous Rust release, `rust-v0.1.0`, cannot read the record of a module that came
from a marketplace. While you can still switch back to it, `ix` refuses these
commands with `rollback_incompatible` and changes nothing:

- `ix install`, with or without `--lock`
- `ix link --dependency-lock`
- `ix modules lock`
- `ix marketplace refresh`, if the catalog withdraws a release

Install a module from its directory with `ix link DIRECTORY`. To move a linked module to
another version, run `ix link` on the directory of that version.

### Update marketplace modules

This section and [Lock exact versions](#lock-exact-versions) apply to a build with the
`catalog-writer` feature, which is for testing in a disposable root. `ix update`
alone updates `ix`. These commands update modules from a marketplace. A linked module
has no newer version.

```sh
ix modules --outdated            # list modules with a newer version
ix update --modules              # update all of them after one approval
ix update agent-ix/quire         # update one module
ix modules pin agent-ix/quire    # keep the installed version
ix modules unpin agent-ix/quire  # let it update again
```

The list contains a newer version only if it works with your other modules and
pins. For example, a bundle needs exact versions of its members, so a member does
not move until the bundle does.

`ix uninstall` of a bundle member also removes the bundle. The other members stay
installed and then update separately.

A module whose newer version needs a newer `ix` keeps its version, and the other
modules update. The warning names the held module, and `ix modules --outdated`
already marks it if the catalog states the requirement. Run `ix update`, then try
again. After an update, `ix` prints the `ix rollback` command that restores the
earlier versions.

Installing from a catalog always needs an approval at a terminal, because you
approve the exact files and their source. The variable `IX_APPROVED_RELEASE` names
only a version and does not replace this approval. An install without a terminal is
refused and changes nothing. `ix link` also always asks.

### Lock exact versions

```sh
ix modules lock agent-ix/quire agent-ix/flow --output ix.lock
ix install --lock ix.lock
```

The lockfile names the exact version and digest of each module and of everything it
needs. Writing it installs nothing. It belongs to one configuration root, and with
`--project` to one project, so another computer cannot use it. Run the first command
again to move the lock to newer versions.

### Catalogs

`ix` reads the official catalog and your registered sources. While the official
catalog has no index, `ix` skips it with a note. A download can also carry modules in
the directory `ix-catalog` beside `ix`. A build with the `catalog-writer` feature
installs them without a network, for example with
`ix install agent-ix/starter --offline`. `IX_OFFICIAL_CATALOG=off` leaves the official
catalog and this directory out.

## Doctor

`ix doctor` accepts the surfaces `update`, `local`, `tunnel`, `elements` and
`marketplace`. It runs only the local version command of each tool that those
surfaces need, and prints a remedy for each problem. Any problem gives the partial
exit status.

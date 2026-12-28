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

`ix update` alone updates `ix`. These commands update modules from a marketplace. To
move a linked module to another version, run `ix link` on the directory of that
version.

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

Installing from a catalog needs an approval at a terminal, because you approve the
exact files and their source. Without a terminal, `ix` can only install
[a module in the download](#install-without-a-terminal) that you approved in advance.
It refuses every other install and changes nothing. `ix link` always asks.

After a later `ix` changes your modules, `rust-v0.1.0` can no longer read them. A
module that `rust-v0.1.0` installed from a catalog is listed as `trust_denied` after
you update `ix`. Run `ix install` again to approve and start it.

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
the directory `ix-catalog` beside `ix`. You can install them without a network, for
example with `ix install agent-ix/starter --offline`. `IX_OFFICIAL_CATALOG=off` leaves
the official catalog and these modules out.

#### Install without a terminal

On an unattended machine, `IX_APPROVED_RELEASE` approves one exact version of a
module that the download carries in `ix-catalog`:

```sh
IX_APPROVED_RELEASE=agent-ix/starter@0.1.0 ix install agent-ix/starter --offline
```

`ix` still prints the plan. It refuses the install and changes nothing if:

- the plan has another version
- `ix-catalog` does not hold every file of the plan with the digest in its index
- a file does not match its digest
- a module of the plan is already installed in another version
- you removed some modules of the set, but not all
- you revoked the trust of a module of the plan after it was installed

You can repeat the command: it changes nothing if the same version is active. It installs
the set again if you removed the whole set. A script that runs this command at each start
therefore undoes such a removal.

A revocation does not count for a module that was never installed, for example because its
first install failed.

The variable never approves modules from a registered source, `ix update --modules` or
`ix link`. To update or repair an installed set, use a terminal.

The variable trusts the `ix-catalog` beside `ix`. Keep `ix` in a directory that other
users cannot write to, so not directly in `/tmp`.

#### Specification modules

The standard download also carries the default specification modules of Quoin, in
`ix-catalog/spec-modules`. `ix quire validate` uses them while you have installed none.
With the small download, the first `ix quire validate` installs them with the Quoin of
the set, which needs a network. `ix quoin module ensure-defaults` does the same at any
time, and from then on Quire uses the installed ones. With `--config-root` or
`IX_CONFIG_ROOT`, both programs use the modules in that directory.

## Doctor

`ix doctor` accepts the surfaces `update`, `local`, `tunnel`, `elements` and
`marketplace`. It runs only the local version command of each tool that those
surfaces need, and prints a remedy for each problem. Any problem gives the partial
exit status.

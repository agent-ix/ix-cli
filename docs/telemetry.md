# Record `ix` operations locally

`ix` can record its last operation in a file on your computer. Telemetry is off
until you turn it on, and `ix` never sends the record over a network. Recording
works on Linux and macOS.

## Turn it on

```sh
ix config set telemetry.enabled true
```

To turn it on for one command, set `IX_TELEMETRY=true` in its environment. This
variable takes precedence over the setting. Any value other than `true` turns
telemetry off for that command.

The setting accepts only `true` or `false`. Turn telemetry on with `ix config set`
or `ix config edit`, because a value that another editor writes needs
confirmation.

`ix` reads the setting only from your user configuration, which is
`$XDG_CONFIG_HOME/ix/config.yaml` or `~/.config/ix/config.yaml`. A project file,
`--config-root` or `IX_CONFIG_ROOT` cannot turn telemetry on.

If you set `IX_CONFIG_ROOT`, `ix config set` changes that other location. Prefix
the command with `env -u IX_CONFIG_ROOT` to turn telemetry on or off.

## Confirm the setting if you used the npm `ix`

The npm `ix config set telemetry.enabled false` stored `true`. A stored `true`
therefore records nothing until you set the value with the Rust `ix`. The same
applies after another program or an editor changes the file. Commands in a
terminal name the setting while it is unconfirmed.

[Confirm three settings](./switch-from-npm.md#confirm-three-settings) covers the
other two settings.

## Read the record

```sh
cat ~/.config/ix/telemetry/operation.json
```

```json
{"operation":"config","duration_bucket":"under_10ms","outcome":"ok"}
```

The record holds the kind of operation, a duration range and the outcome. It
contains no arguments, paths, names or credentials. Each recorded operation
replaces the previous one.

`ix` records every command that does work, including commands that installed
modules add. It does not record help, version or completion. A command with
`--offline` leaves the record unchanged. So does a command that ends with a
status `ix` does not define, and an `ix local ephemeral run` whose own command
fails.

## Turn it off and remove the record

```sh
ix config set telemetry.enabled false
rm -r ~/.config/ix/telemetry
```

Turning telemetry off keeps the last record until you remove the directory.

## Find out why there is no record

A command gives no message when `ix` cannot record it. Check these conditions:

- On Linux, the path to the configuration directory is on ext4, Btrfs or tmpfs.
  `ix` records nothing on XFS, OverlayFS or another filesystem. A container's root
  is often OverlayFS.
- On macOS, the path is on APFS or HFS, and no access control list entry allows
  access to it. `ls -lde` shows the entries of a directory.
- The path contains no symbolic links.
- You or root own each directory on the path, and no group or other user can
  write to it. A shared directory with the sticky bit, such as `/tmp`, is accepted.
- You own `config.yaml` and `rust-state/confirmed-core.json`, and both have
  mode `600`.
- You confirmed the value with `ix config set` after the last change by another
  program. `ix config doctor` names an unconfirmed value.

These commands show the filesystem on Linux and correct the modes:

```sh
findmnt -T ~/.config/ix -o FSTYPE
chmod go-w ~/.config ~/.config/ix
chmod 600 ~/.config/ix/config.yaml ~/.config/ix/rust-state/confirmed-core.json
```

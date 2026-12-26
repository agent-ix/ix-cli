# Switch from the npm `ix`, and back

The Rust `ix` uses the settings, keyring entries and clusters of the npm `ix`
where they are. Only the age store changes hands, and only when you say so. The
npm `ix` is the TypeScript version of `@agent-ix/ix`, up to 0.10.3.

## Take over the age store

Skip this section if your credentials are in the operating-system keyring. The
files `secrets.key` and `secrets.d/*.age` in `~/.config/ix` are the age store.

The Rust `ix` reads the age store but refuses to change it with
`secret_shared_age_read_only`. The npm `ix` writes the same files without a lock,
so two writers can lose a credential.

1. Remove the npm `ix` under every Node version that has it. Where npm installed the
   Rust `ix`, that installation replaced it, so skip this step:

   ```sh
   npm uninstall -g @agent-ix/ix
   ```

2. Take over the store, and confirm that no npm `ix` is in use:

   ```sh
   ix config takeover
   ```

   A script gives the confirmation with `--yes`.

`ix` reads the complete store before it takes over. It then changes the same
files with `ix secrets set` and `ix secrets rm`, in a form that version 0.10.3
reads.

The takeover holds for one configuration directory. If you use
`IX_CONFIG_ROOT` or `--config-root`, repeat the command for each directory.

### If the takeover is refused

The refusal starts with one of these codes:

| Code | Action |
|---|---|
| `secret_typescript_ix_present` | Remove or upgrade the `ix` at the reported path. |
| `secret_age_unavailable` | Choose one of the options below. |
| `secret_permissions_denied` | Remove access by others to the reported path, then repeat. |

The same check runs before each later change to the age store, so an npm `ix`
that you install again blocks those changes. `ix` finds it only on `PATH`. It
cannot find one under another Node version or behind the shim of a version
manager.

`secret_age_unavailable` means that the Rust `ix` cannot protect the files where
they are. This is the case on XFS, OverlayFS and network filesystems. Choose one:

- Enter each credential again with `ix secrets set`, which stores it in the keyring.
- Set the environment variable of the credential, such as `IX_GITHUB_TOKEN`.
- Move the configuration directory to ext4, Btrfs or a local APFS volume.
- Stay on version 0.10.3.

On macOS, an access control list entry can also cause `secret_permissions_denied`.
`ls -le` shows the entries of a file, and `chmod -N` removes them.

## Confirm three settings

The npm `ix config set` stored `true` when you entered `false`. The Rust `ix`
cannot tell which one you meant, so it names each stored `true` until you set it
again:

```sh
ix config set telemetry.enabled false
ix config set updateCheck.enabled false
ix config set local domain.enableExternal false
```

Use `true` for a setting that you want on. Until you confirm them:

- Telemetry is off.
- The update check and the external domain follow the stored `true`.

Each command in a terminal shows the notice on stderr. `ix doctor` and
`ix config doctor` also show it in scripts. If the npm `ix` changes the
file later, the notice returns.

## Return to the npm `ix`

Version 0.10.3 is the last TypeScript version.

1. If you took over the age store, give it back:

   ```sh
   ix config takeover --undo
   ```

2. Remove the Rust `ix` if Cargo installed it:

   ```sh
   cargo uninstall ix
   ```

3. Install the TypeScript version:

   ```sh
   npm install -g @agent-ix/ix@0.10.3
   ```

Settings, credentials and clusters stay in place. Credentials that you stored with
`IX_AGE_STORE=isolated`, and credentials of modules and catalogs, are not available
in version 0.10.3.

A Rust `ix` that stays on the computer refuses to change the age store, also if
you skip the first step.

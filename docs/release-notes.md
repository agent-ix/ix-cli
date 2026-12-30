# Release notes: the first Rust `ix` on npm

`@agent-ix/ix` now installs a native binary. It replaces the TypeScript version,
whose last release is 0.10.3.

## Switch

```sh
npm install -g @agent-ix/ix@latest
```

or, from version 0.10.3:

```sh
ix update --registry https://registry.npmjs.org/
```

If npm has another registry for the `@agent-ix` scope, for example GitHub Packages, both
commands use that registry, which can lack this version. Name npmjs once instead:

```sh
npm install -g --@agent-ix:registry=https://registry.npmjs.org/ @agent-ix/ix@latest
```

A plain `ix update` in version 0.10.3 does not switch. It fails and keeps version
0.10.3.

There are binaries for Linux on x64 and arm64 and for macOS on Apple silicon. macOS on
Intel is not supported: npm installs the package there, but `ix` does not start. On
another platform, use version 0.10.3:

```sh
npm install -g @agent-ix/ix@0.10.3
```

## After the switch

- Settings, keyring entries and clusters stay in place.
- A new cluster other than `platform` has its own host data and site values, also on ports
  80 and 443. If such a cluster already has its own data in `~/.ix/clusters/<name>`, move the
  site values that it needs to `clusters/<name>/values.d` in the `ix` config directory.
  Before, it read the shared `values.d`.
- `ix` still ignores a settings file that other users can read, but now names it. Run
  `chmod 600` on that file.
- `ix config takeover` lets the new version change an existing age store. Without it,
  the store is only read. On XFS, OverlayFS and network filesystems the store is not
  available, so enter those credentials again with `ix secrets set`.
- Set `telemetry.enabled`, `updateCheck.enabled` and `local domain.enableExternal` again
  if `ix` names them. The TypeScript version stored `true` for `false`.
- `ix login`, `ix logout`, `ix whoami` and `ix local auth` are unavailable.
- Scripts can depend on a command that changed. See the
  [differences](compatibility.md#porting-decisions).

[Switch from the npm `ix`, and back](switch-from-npm.md) has the steps and the way back.

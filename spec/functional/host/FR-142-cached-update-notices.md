---
id: FR-142
title: "Show cached update notices and install only by opt-in"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-140"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-141"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-075"
    type: requires
---

# Show cached update notices and install only by opt-in

## Description

When an eligible command succeeds, the Rust host shall report an available update from a cached check and install it only under a separate operator opt-in.

## Behavior

- An eligible command is a built-in route that succeeded while stderr is an interactive terminal with human diagnostics and no machine result.
- The routes `update`, `doctor`, `module test` and every `local` command are not eligible. A module test and a command that reaches the cluster change how the process handles signals, so an interrupt could end the host during an installation or have no effect on a check.
- Automatic work is inactive when the route selected `--offline`, when `CARGO_NET_OFFLINE` is `true`, and in CI. The host is in CI when `CI` is set to anything other than empty, `0` or `false`.
- Automatic checks follow the resolved `core.updateCheck` settings. A nonempty `IX_UPDATE_CHECK` other than exact `true` disables them.
- Only a confirmed, unpinned Cargo installation is checked. The host shall read the head of the official repository at most once per `intervalHours`, with a three second limit, and cache the result in `update-check.json` under the selected cache root.
- The host shall record the attempt before it contacts the source. If that write fails, then it shall skip the check. A failed lookup keeps the earlier candidate and waits for the next interval.
- A cached record applies only to the commit and repository it was made for. For automatic work, a malformed, oversized, future-dated or foreign record is absent. An explicit offline check reports an unreadable record under [FR-213](./FR-213-recover-interrupted-update.md).
- When the applicable candidate differs from the installed commit, the host shall write one `update_available` notice that names both commits and `ix update`.
- The setting `update.autoInstall` in `config.d/update.yaml` defaults to false. The host shall honor it only from the operator's default configuration root or an inherited `IX_UPDATE_AUTO_INSTALL`. A project file, `--config-root` and `IX_CONFIG_ROOT` cannot enable installation.
- Installation also requires that `core.updateCheck` is enabled in the operator's default configuration root. If that file is invalid, then installation is inactive.
- With that opt-in, the host shall install only after a head lookup in the same invocation found a different commit. A cached record never authorizes installation. Installation uses [the confirmed owner](./FR-140-update-through-owner.md) and [verification](./FR-141-restore-previous-binary.md).
- Automatic work shall never change the command's status or stdout. A failed lookup is silent. A failed installation is one warning.
- Automatic work shall start no deployment and change no server or module.

## Configuration

| Name | Type | Default | Environment |
|---|---|---|---|
| `update.autoInstall` | boolean | `false` | `IX_UPDATE_AUTO_INSTALL` |

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-142-AC-1 | The first eligible command makes one source call and shows the notice. A second within the interval shows it with zero source calls. An expired record causes one new call. | Test |
| FR-142-AC-2 | Zero source calls and no notice occur for help, version, completion, module tests, `local` commands, failed commands, piped stderr, JSON diagnostics, machine results, `--offline`, `CARGO_NET_OFFLINE`, CI, a disabled check, a pinned installation and an unconfirmed installation. | Test |
| FR-142-AC-3 | With a failing source, the command keeps its status and stdout, shows nothing, and makes zero source calls within the interval. An unwritable cache causes zero source calls. | Test |
| FR-142-AC-4 | A record that is malformed, future-dated or bound to another commit or repository gives no notice from its contents. | Test |
| FR-142-AC-5 | Without the opt-in, and with it only in a project file or an overridden root, zero manager calls occur. With it in the default root, a fresh lookup installs once and a cached candidate installs nothing. When the default root disables checks, a project file or an overridden root that enables them causes zero manager calls. | Test |
| FR-142-AC-6 | A failed automatic installation leaves the command's status and stdout unchanged, keeps the previous binary and emits one warning. | Test |

## Dependencies

- [Core update check settings](../core/FR-020-core-plugin-schema.md)
- [Invocation configuration](./FR-075-config-snapshot.md)

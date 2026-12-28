---
type: reference
---

# IX command compatibility baseline

This compatibility baseline records the npm `ix` command surface at `091ba35d93d3d7b74d9e5813a2f8df3a31171c9c`. Use the observed arguments, streams, exits and state changes to verify the Rust migration.

This inventory is the migration baseline. It does not describe first-release
availability. The [parity report](./parity-report.md) gives the result of each
route in the Rust host. The first Rust release has no configured live identity backend,
so `ix local auth` and the optional `agent-ix/auth` module are unavailable.

The built binary exposes 63 command paths. The [parity plan](https://linear.app/agent-ix/document/ix-command-parity-baseline-and-migration-decisions-850b35e80c96) lists 59 of them. The same Vite build also emits `login`, `logout`, `update` and `whoami`. The [argv fixture](../tests/compatibility/argv.tsv) records each command's usage and complete help flag spellings, including short forms and required options. `--config-root` and `--no-project-config` appear in every help result. Their effects depend on how each command enters `BaseCommand`.

## Compatibility matrix

Each command's `--help` writes to stdout and exits `0`. Listings generally use stdout, including failure listings. oclif `this.error` uses stderr and generally exits `1`. Successful handlers return `0` unless indicated.

| Command                                  | npm behavior and output                                                      | Persistent state or external effect                                 | Rust delivery          |
| ---------------------------------------- | ---------------------------------------------------------------------------- | ------------------------------------------------------------------- | ---------------------- |
| ix config doctor                         | Listing of valid, invalid and unregistered files. Invalid exits `1`.         | Reads config files and validation incidents.                        | AGE-2339               |
| ix config edit                           | Launches `$VISUAL`, `$EDITOR` or `vi`, then validates. Failure exits `1`.    | Ensures and edits a plugin YAML file.                               | AGE-2339               |
| ix config get                            | Value or unset listing. Unknown plugin on stdout, exit `1`.                  | Reads resolved plugin config.                                       | AGE-2339               |
| ix config set                            | Listing after schema coercion. Invalid input logs to stdout, exit `1`.       | Writes validated plugin YAML.                                       | AGE-2339               |
| ix down                                  | Alias of `local halt`, including `-y` and `--src`.                           | Service release teardown.                                           | AGE-2352               |
| ix elements init                         | Scaffolding listing. Failure exits `1`.                                      | Clones template, creates project, optionally commits and publishes. | AGE-2355               |
| ix elements list                         | Listing grouped by tap. Failure exits `1`.                                   | Reads or refreshes per-tap discovery cache.                         | AGE-2355               |
| ix elements new                          | Template creation listing. Failure exits `1`.                                | Scaffolds template repository and sets its GitHub topic.            | AGE-2355               |
| ix elements tap add                      | Listing. Duplicate succeeds. Invalid URL exits `1`.                          | Appends to tap YAML and invalidates affected cache.                 | AGE-2355, migrate taps |
| ix elements tap list                     | Listing labels `github.com/agent-ix` as `(root)`.                            | Reads tap YAML or uses root default.                                | AGE-2355, migrate taps |
| ix elements tap remove                   | Listing. Removing the root exits `1`.                                        | Removes tap and invalidates affected cache.                         | AGE-2355, migrate taps |
| ix list                                  | Alias of `local list`.                                                       | Reads or refreshes deployable registry cache.                       | AGE-2352               |
| ix local admin-reset                     | Same reset-admin runner and `--user` option as local auth.                   | Re-seeds administrator temporary credential.                        | AGE-2353 · [FR-097](../spec/functional/local/FR-097-recover-the-local-administrator.md) |
| ix local auth accept-invite              | Listing. Handler failure exits `1`.                                          | Consumes an invite and sets the user's password.                    | AGE-2353 · [FR-099](../spec/functional/local/FR-099-claim-or-create-local-users.md) |
| ix local auth config email disable       | Listing. Handler failure exits `1`.                                          | Updates identity config and rolls out identity.                     | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config email enable        | Listing. Handler failure exits `1`.                                          | Updates SMTP config and credential, then rolls out identity.        | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config email show          | Listing of email settings with password redacted.                            | Reads identity config.                                              | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config email test          | Listing with recipient. Handler failure exits `1`.                           | Sends a test email via identity.                                    | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config password-reset set  | Listing of selected mode. Handler failure exits `1`.                         | Updates password-reset mode and rolls out identity.                 | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config password-reset show | Listing of current mode. Handler failure exits `1`.                          | Reads identity config.                                              | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config registration set    | Listing of selected mode. Handler failure exits `1`.                         | Updates registration mode and rolls out identity.                   | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config registration show   | Listing of current mode. Handler failure exits `1`.                          | Reads identity config.                                              | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config social add          | Listing of provider ID. Handler failure exits `1`.                           | Sets provider config and credential, then rolls out identity.       | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config social list         | Listing of configured providers. Handler failure exits `1`.                  | Reads identity config.                                              | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config social remove       | Listing of removed provider. Handler failure exits `1`.                      | Removes provider config and credential, then rolls out identity.    | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth config social show         | Listing of one provider. Unknown ID reports absence, exit `0`.               | Reads identity config and reports secret presence.                  | AGE-2353 · [FR-103](../spec/functional/local/FR-103-reconcile-local-identity-configuration.md) |
| ix local auth create-user                | Listing. Handler failure exits `1`.                                          | Creates identity and may save generated credentials to a vault.     | AGE-2353 · [FR-099](../spec/functional/local/FR-099-claim-or-create-local-users.md) |
| ix local auth invite                     | Listing with invite URL. Handler failure exits `1`.                          | Creates or refreshes the invite record.                             | AGE-2353 · [FR-098](../spec/functional/local/FR-098-invite-and-revoke-local-users.md) |
| ix local auth kubeconfig issue           | Listing of destination. Failure exits `1`.                                   | Writes scoped kubeconfig with mode `0600`.                          | AGE-2353 · [FR-102](../spec/functional/local/FR-102-issue-target-bound-operator-kubeconfig.md) |
| ix local auth reset-admin                | Reset listing. Handler failure exits `1`.                                    | Re-seeds administrator temporary credential.                        | AGE-2353 · [FR-097](../spec/functional/local/FR-097-recover-the-local-administrator.md) |
| ix local auth reset-user                 | Listing with reset URL. Handler failure exits `1`.                           | Issues identity reset token.                                        | AGE-2353 · [FR-100](../spec/functional/local/FR-100-reset-and-rotate-local-user-passwords.md) |
| ix local auth rotate-password            | Listing. Generated password disclosure requires explicit option.             | Rotates password and clears `must_rotate`.                          | AGE-2353 · [FR-100](../spec/functional/local/FR-100-reset-and-rotate-local-user-passwords.md) |
| ix local auth tenant add                 | Listing of membership. Handler failure exits `1`.                            | Adds tenant membership.                                             | AGE-2353 · [FR-101](../spec/functional/local/FR-101-administer-local-tenant-membership.md) |
| ix local auth tenant list                | Listing of memberships. Handler failure exits `1`.                           | Reads identity tenant memberships.                                  | AGE-2353 · [FR-101](../spec/functional/local/FR-101-administer-local-tenant-membership.md) |
| ix local auth tenant remove              | Listing of result. Handler failure exits `1`.                                | Soft-deletes tenant membership.                                     | AGE-2353 · [FR-101](../spec/functional/local/FR-101-administer-local-tenant-membership.md) |
| ix local auth tenant set-default         | Listing of result. Handler failure exits `1`.                                | Changes default tenant membership.                                  | AGE-2353 · [FR-101](../spec/functional/local/FR-101-administer-local-tenant-membership.md) |
| ix local auth uninvite                   | Listing of result. Handler failure exits `1`.                                | Revokes outstanding invites.                                        | AGE-2353 · [FR-098](../spec/functional/local/FR-098-invite-and-revoke-local-users.md) |
| ix local cluster down                    | Two confirmations. Decline or absent cluster succeeds. `-y` bypasses both.   | Deletes the configured kind cluster.                                | AGE-2349               |
| ix local cluster refresh-cert            | Certificate listing. Handler failure exits `1`.                              | Reissues wildcard and ingress TLS certificates.                     | AGE-2349               |
| ix local cluster start                   | Node listing. API wait timeout warns and returns `0`.                        | Starts kind node containers and may restart tunnel.                 | AGE-2349               |
| ix local cluster status                  | Node and unhealthy-pod listing, or `--json`. Only a failed read exits `1`.   | Reads Kubernetes status.                                            | AGE-2349               |
| ix local cluster stop                    | Node listing. Missing cluster exits `1`.                                     | Stops kind node containers and preserves volumes.                   | AGE-2349               |
| ix local halt                            | `all` previews releases and prompts. Mixed names exit `1` on stderr.         | Uninstalls releases and cleans PVCs, or calls source teardown.      | AGE-2352               |
| ix local init                            | PhaseTable and next-step listing. Handler failure exits `1`.                 | Creates kind cluster, deploys services, optionally seeds admin.     | AGE-2349               |
| ix local list                            | Registry listing. Invalid `--role` exits `2` on stderr.                      | Reads or refreshes OCI discovery cache.                             | AGE-2352               |
| ix local refresh                         | Listing of new and changed charts. Handler failure exits `1`.                | Forces registry cache refresh.                                      | AGE-2352               |
| ix local status                          | Same as `ix local cluster status`. Only a failed read exits `1`.             | Reads Kubernetes status.                                            | AGE-2352               |
| ix local up                              | PhaseTable. Image-mode `all` exits `1` on stdout. `--src` selects source.    | Deploys releases with site values and optional tunnel exposure.     | AGE-2352               |
| ix login                                 | Device approval listing. Denied or refused login exits `1`.                  | Stores per-host token secrets and metadata.                         | Optional auth          |
| ix logout                                | Listing. Empty login state returns `0`.                                      | Removes one or all stored host tokens and metadata.                 | Optional auth          |
| ix secrets list                          | Listing of secret IDs, source and backend. Handler failure exits `1`.        | Reads secret metadata.                                              | AGE-2340               |
| ix secrets rm                            | Listing. `--strict` with env override exits `1`.                             | Removes backend value while leaving environment resolution intact.  | AGE-2340               |
| ix secrets set                           | Masked entry and listing. Handler failure exits `1`.                         | Writes value to the chosen secret backend.                          | AGE-2340               |
| ix secrets which                         | Listing of source. Invalid ID logs to stdout and exits `1`.                  | Reads secret environment and backend presence.                      | AGE-2340               |
| ix tunnel domain                         | Domain listing. Invalid domain renders failure and exits `1`.                | Updates `tunnel.baseDomain` only on a valid set.                    | AGE-2354 · [FR-121](../spec/functional/local/FR-121-configure-tunnel-domain.md) |
| ix tunnel down                           | Listing. Missing release succeeds.                                           | Uninstalls cloudflared release.                                     | AGE-2354 · [FR-124](../spec/functional/local/FR-124-stop-selected-tunnel.md) |
| ix tunnel expose                         | Listing of derived or overridden hostname. Handler failure exits `1`.        | Upgrades release ingress and stores exposure intent.                | AGE-2354 · [FR-127](../spec/functional/local/FR-127-apply-verified-exposure.md) |
| ix tunnel status                         | Listing of cloudflared deployment and exposed hosts.                         | Reads Helm release, deployment and ingress.                         | AGE-2354 · [FR-125](../spec/functional/local/FR-125-observe-tunnel-status.md) |
| ix tunnel unexpose                       | Listing of removed exposure. Handler failure exits `1`.                      | Removes release ingress overlay and stored exposure intent.         | AGE-2354 · [FR-128](../spec/functional/local/FR-128-remove-tunnel-exposure-durably.md) |
| ix tunnel up                             | A failed reconciliation row still exits `0`.                                 | Installs cloudflared and reapplies exposure intent.                 | AGE-2354 · [FR-123](../spec/functional/local/FR-123-reconcile-cloudflared-workload.md) |
| ix up                                    | Alias of `local up`, including `-n` and `--src`.                             | Same deployment path as `local up`.                                 | AGE-2352               |
| ix update                                | Listing of registry and version. `--check` skips install. Failure exits `1`. | Queries npm, optionally installs the next version globally.         | Self-update contract   |
| ix whoami                                | Listing of session metadata. Empty or unknown host succeeds.                 | Reads host metadata, displays expiry and audience.                  | Optional auth          |

## Porting decisions

- Keep the 59 planned paths in the compatibility inventory. `local auth` remains an integration target and is unavailable in the first Rust release because no live backend is configured. `login`, `logout` and `whoami` remain the optional service-auth surface under [FR-021](../spec/functional/core/FR-021-ix-login.md), [FR-022](../spec/functional/core/FR-022-ix-whoami.md) and [FR-023](../spec/functional/core/FR-023-ix-logout.md), and are also unavailable in that release.
- Local identity routes bind to the verified cluster and their operation-specific authority. The Rust design preserves explicit one-time results and maps incomplete effects to typed recovery outcomes. Scoped production access depends on an admitted provider for the operation. [Local identity design](../plan/age-2353-local-identity.md), [target authority](../spec/functional/local/FR-095-bind-local-identity-authority.md), [credential I/O](../spec/functional/local/FR-104-protect-local-identity-secret-io.md)
- The dedicated `local init` identity stage runs after readiness. It records whether the administrator was seeded, already present or left with unresolved publication. [Administrator bootstrap](../spec/functional/local/FR-096-seed-local-identity-after-readiness.md)
- Preserve the dispatch from `up`, `down` and `list` to local service commands. `down` follows [FR-035](../spec/functional/local/FR-035-halt-all-image-mode.md). Cluster deletion has its own two-stage confirmation under [FR-006](../spec/functional/local/FR-006-cluster-down.md) and [NFR-002](../spec/non-functional/local/NFR-002-destructive-operation-confirmation.md).
- Keep taps in `elements-taps.yaml` as element repository sources beside marketplace catalogs. Rust IX reads and writes the npm file and discovery cache in place, so no import runs and either host can be restored. The table in [Elements migration](#elements-migration) lists the differences.
- Preserve successful piped values. Move config and secrets diagnostics observed on stdout to stderr in Rust and verify redaction. Use the [ix-cli-kit stream contract](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-003-stream-discipline.md), [color contract](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-005-colour-resolution.md) and [exit taxonomy](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-001-exit-taxonomy.md) for the Rust outcomes. An oclif parser error exits `2`. The replay records legacy outcomes separately from the Rust contracts.
- Preserve the IX terminal layout from [NFR-001](../spec/non-functional/local/NFR-001-output-via-ix-ui-cli.md), including Listing status glyphs, PhaseTable progress and prompts. The piped tap-list fixture records legacy ANSI even with `NO_COLOR=1`. The Rust color contract governs plain piped results.
- Use the [ix-cli-kit self-update contract](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-018-self-update.md) to classify `update` by the Rust binary's installation channel.
- Return nonzero on tunnel reconciliation errors in Rust. The npm implementation exits `0` for per-release failures it catches and reports. An installation failure that propagates still exits `1` in npm. [FR-129-AC-2](../spec/functional/local/FR-129-reconcile-tunnel-on-restart-and-deploy.md#acceptance-criteria)
- Native tunnel planning binds the exact release and its verified cluster, records pending effects, and keeps LAN and public routing separate. `ix tunnel up`, `expose` and automatic start refuse until the operator places a [routing profile](tunnel.md#native-routing-profile). Route removal needs the stored package of the installed chart. Legacy intent requires explicit target resolution. [Tunnel design](../plan/age-2354-local-ingress-and-tunnels.md), [LAN projection](../spec/functional/local/FR-120-project-multi-host-lan-ingress.md), [intent authority](../spec/functional/local/FR-126-bind-tunnel-intent-to-release.md)
- `ix up <app> --expose` refuses before any effect while the distribution admits no connector chart, and refuses source mode. The npm command skips the exposure in source mode and exits `0`. [FR-162](../spec/functional/local/FR-162-present-local-operations.md)
- A structured module may request `ix.local.list`, `ix.local.refresh`, `ix.local.status`, `ix.local.up` and `ix.local.halt` with the audience `ix-local`, after the operator permits each operation with `ix modules grant`. A module cannot start a complete halt or a source build. The npm CLI has no such operations. [FR-163](../spec/functional/local/FR-163-provide-local-operations.md)
- `ix local halt <name>` keeps the persistent volume claims of the namespace, because another release may use them. The npm command deletes every claim in the namespace of a named release. A complete halt deletes the claims in both, whoever owns them. [FR-161](../spec/functional/local/FR-161-halt-local-releases.md)
- `ix local halt` accepts `--namespace`, which the npm command does not have. It selects a service that `up --namespace` deployed, a release of an `oci://` chart and a release that the catalog does not list. A release of another chart with a selected name is refused, and the npm command removes it. [FR-161](../spec/functional/local/FR-161-halt-local-releases.md)
- Source mode refuses `all` for `up` and `halt`. The npm command delegates it to the Makefile of the `local` checkout, which IX cannot bind to the selected cluster. [FR-161](../spec/functional/local/FR-161-halt-local-releases.md)

The diagnostic for a core `cluster.*` key omits the doctor hint from [FR-020-AC-5](../spec/functional/core/FR-020-core-plugin-schema.md#acceptance-criteria). The npm teardown exits `0` after a name mismatch. [FR-006](../spec/functional/local/FR-006-cluster-down.md) specifies a nonzero exit.

## Mismatch record

[mismatches.tsv](../tests/compatibility/mismatches.tsv) has at least one case for each of the 63 commands. Each row has the arguments, the exit status and output streams of npm and Rust, a disposition, the acceptance criterion that decides a difference, and a note.

| Disposition | Meaning |
| --- | --- |
| `same` | Both hosts give the same exit status on the same streams. |
| `differs` | The named criterion requires the Rust result. |
| `unavailable` | The command is present, but the first Rust release has no identity service to complete it. |
| `module` | An optional module supplies the command. |

The replay runs every row on both hosts, each time in an empty home without `docker`, `kind`, `kubectl`, Helm, Git or an editor on `PATH`. It fails when a result differs from its row, a command has no row or a criterion does not exist. The record therefore covers refusals and local results. It does not compare effects on a cluster or the text of a message. A row names the criterion for its exit status and streams. The same command can differ in other behavior that another criterion defines.

Most rows move a failure from stdout to stderr. These change the exit status from success to failure, so a script can notice them:

- `local cluster down` when `kind` cannot run.
- `local auth config` `show` and `list` commands, and `tunnel status`, when the cluster cannot be read.
- `secrets rm` on the shared age store before a takeover.
- `logout` and `whoami` without the optional `agent-ix/auth` module.
- `elements new` without Git.

The [parity report](./parity-report.md) describes the other differences of each command and gives the results of the cluster, terminal, migration, offline and synthetic program suites. The replay prints the median startup time of ten runs of both hosts with `--nocapture`.

## Settings the npm `ix` stored as true

The baseline reads any nonempty text as true for three settings. A user who
typed `false` there has `true` in the file, and nothing records what was typed.
Rust IX names each such value until the operator sets it again, under
[FR-204](../spec/functional/host/FR-204-take-over-shared-state.md).

| Setting | Effect of an unconfirmed `true` |
| --- | --- |
| `telemetry.enabled` | None. [Telemetry](./telemetry.md) stays off. |
| `updateCheck.enabled` | Rust IX looks for a newer version. |
| `local domain.enableExternal` | Deployments add the external hostname. Without `domain.external`, they are refused. |

[Confirm three settings](./switch-from-npm.md#confirm-three-settings) lists the commands.

## Elements migration

An npm tap list and its fresh discovery records work in Rust IX unchanged, under [FR-144](../spec/functional/elements/FR-144-element-tap-sources.md) and [FR-145](../spec/functional/elements/FR-145-element-listing.md). These behaviors differ.

| npm behavior | Rust behavior |
| --- | --- |
| Tap names `.` and `..` are accepted. | They are refused. |
| An invalid tap entry fails during discovery. | Discovery names the entry. `tap list` shows it and `tap remove` removes it. |
| A write drops other keys in the tap file. | Other keys are kept. Comments are lost, as in npm. |
| An expired discovery record is deleted. | It is kept for `--offline`. |
| `list` fails when one tap fails. | The other sources are listed, with a diagnostic and exit `1`. |
| Templates are cloned to `elements/repos/<name>` and pulled. Two owners with one repository name share a clone. | Commits are cached under `elements/templates/` for each repository URL. The npm clones are not read or removed. |
| `cookiecutter` writes directly into the output directory. | It writes to a staging directory. One project directory is published, and an occupied destination is refused. |
| Hooks run in the final directory. | Hooks run in the staging directory, so a hook must not store its absolute path. |
| `cookiecutter` and its hooks inherit every variable, including tokens. | They receive only the variables that [FR-049](../spec/functional/host/FR-049-host-dispatch-lifecycle.md) allows a module child. Proxy, `SSH_AUTH_SOCK` and `COOKIECUTTER_CONFIG` variables are withheld. |
| Project names are normalized to a slug, including names with separators. | Names with a separator, `..`, a brace or a control character are refused. |
| `new` prints manual steps. | It creates a template repository, under [FR-148](../spec/functional/elements/FR-148-built-in-repository-templates.md). |

To move a tap element into a marketplace module, declare it as an element in `ix-module.toml` with its repository and full commit ID. It is then selected as `<publisher>/<module>:<element>`, and the tap can be removed.

## Paths absent from the npm build

These names appear in the specifications, README or migration plan.

| Path                                     | Baseline                                                                      | Migration classification                                                                                                                                                        |
| ---------------------------------------- | ----------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `local cluster up`                       | Help is absent, exit `2`. `local init` calls cluster bootstrap.               | Spec-only spelling in [FR-004](../spec/functional/local/FR-004-cluster-subcommand-group.md) and [FR-005](../spec/functional/local/FR-005-cluster-up.md). Preserve `local init`. |
| `local auth kubeconfig rotate`           | Help is absent, exit `2`.                                                     | Added in Rust by [FR-045](../spec/functional/local/FR-045-auth-kubeconfig-rotate.md).                                                                                           |
| `workflow`, `flow`                       | Help is absent, exit `2`. The package declares an empty `oclif.plugins` list. | README describes a preinstalled workflow plugin. The migration plan delivers optional `ix flow`.                                                                                |
| `init`, `init admin`, top-level `auth …` | Historical spellings in the migrated command table.                           | [FR-001](../spec/functional/local/FR-001-migrated-commands.md) locates these operations in the `local` tree.                                                                    |

## Persistent state and verification

The default config root is `$XDG_CONFIG_HOME/ix` or `$HOME/.config/ix`. `IX_CONFIG_ROOT` and `--config-root` provide an override. The shared [XDG](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-012-xdg-available-never-imposed.md) and [config-file](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-011-configuration-file-loading.md) contracts allow the host to retain these paths.

- Core uses `config.yaml`. Local uses `config.d/local.yaml`. Config bindings override YAML. Service-auth metadata lives under `auth.hosts`. The config and tunnel replays cover both files, and `init-hook.test.ts` covers schema and backend initialization. [FR-020](../spec/functional/core/FR-020-core-plugin-schema.md)
- Site values live at `values.d/<app>.yaml` alongside `config.d`. Image installs pass `-f` before explicit `--set` flags. Source mode applies `global` and each child's key after the child's repo overlay. `site-values.test.ts` and `site-values-output.test.ts` cover path, precedence, validation and output. [FR-046-AC-1–7](../spec/functional/local/FR-046-site-values-per-app.md#acceptance-criteria)
- The keyring service is `ix-cli`, with account `<plugin>.<name>`. Age uses identity `secrets.key` and plugin file `secrets.d/<plugin>.age`. The env binding wins when populated. The secret replay verifies source precedence, redaction and removal against a legacy blob. Rust reads this age store on Linux ext, Btrfs and tmpfs and on local macOS APFS and HFS+ volumes, and refuses XFS, OverlayFS, Windows and other macOS volumes with `secret_age_unavailable`. Use the keyring, the env binding or the npm entrypoint there. On macOS it also refuses a store with an access control list entry that allows access. On Linux without a usable Secret Service, the npm keyring binding can store a credential in the kernel keyring. Rust uses only Secret Service and does not read the kernel keyring, so it reports such a credential as unset or the keyring as unavailable. Enter the credential again with `ix secrets set`. On macOS a Keychain item admits only the program that stored it, so Rust needs your approval to read an item that npm stored. After npm or Rust `ix` updates a Keychain item, macOS asks again when the other reads it. Without a desktop session, such as over SSH, macOS refuses the read and Rust reports `secret_keyring_locked`. Rust writes this store only after `ix config takeover`, and refuses each write while a TypeScript `ix` is on `PATH`. `IX_AGE_STORE=isolated` selects a separate store, and `ix secrets age import` copies the legacy store into it. [Switch](./switch-from-npm.md), [FR-204](../spec/functional/host/FR-204-take-over-shared-state.md), [FR-080](../spec/functional/secrets/FR-080-shared-age-store.md), [FR-081](../spec/functional/secrets/FR-081-isolated-age-store.md) [Credential identity](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-014-os-credential-store.md), [secret precedence](https://github.com/agent-ix/ix-cli-kit/blob/122327973e992944aa484f878dbbf13b82d1f587/spec/functional/FR-015-secret-source-precedence.md)
- Taps use `elements-taps.yaml`. Discovery and template checkouts use `$XDG_CACHE_HOME/ix/elements` or `$HOME/.cache/ix/elements`. The tap replay, `tap-config.test.ts`, `tap-list.test.ts` and `scaffold.test.ts` cover persisted sources, cache invalidation and scaffolding. [FR-010–FR-013](../spec/functional/elements/index.md)
- The local chart catalog uses `$XDG_CACHE_HOME/ix-local/registry.json` or `$HOME/.cache/ix-local/registry.json`. `refresh-diff.test.ts` and `halt-resolve.test.ts` cover cache identity, chart diffs and release selection. [FR-034](../spec/functional/local/FR-034-refresh-changed-output.md), [FR-035](../spec/functional/local/FR-035-halt-all-image-mode.md)
- Cluster lifecycle operations track configured kind nodes, volumes and managed TLS. Tunnel exposure intent lives in `tunnel.exposed` in local YAML. The focused cluster and tunnel controller tests cover confirmation, pause and resume, and ingress overlays. [FR-006](../spec/functional/local/FR-006-cluster-down.md), [FR-036](../spec/functional/local/FR-036-cluster-stop-start.md), [FR-038](../spec/functional/local/FR-038-cloudflare-tunnel-exposure.md)
- Local identity operations use cluster state. Kubeconfig issue writes a scoped file at `--output`. `auth-kubeconfig-issue.test.ts` covers permissions, overwrite policy and token omission from output and argv. [FR-044](../spec/functional/local/FR-044-auth-kubeconfig-issue.md)

## Usage

Run from the repository root on Linux with Node 22, pnpm 10.33.4, Rust, util-linux `script` and GNU `timeout`. Build the npm reference from an archive of the pinned commit. Build the Rust host with `cargo build -p ix` and point `IX_CANDIDATE` at it. The comparison checks that it accepts every baseline route and flag, that both hosts read each other's settings, and records their startup times. Point `IX_BASELINE_LAUNCHER` at that build's `apps/ix/bin/ix.js`, or use an existing build from the same commit.

```sh
baseline_dir=$(mktemp -d)
git archive 091ba35d93d3d7b74d9e5813a2f8df3a31171c9c | tar -x -C "$baseline_dir"
pnpm --dir "$baseline_dir" install --frozen-lockfile
make -C "$baseline_dir" build
pnpm --dir "$baseline_dir" --filter @agent-ix/ix exec oclif manifest
IX_BASELINE_NODE=$(command -v node) \
IX_BASELINE_LAUNCHER="$baseline_dir/apps/ix/bin/ix.js" \
IX_CANDIDATE="$PWD/target/debug/ix" \
IX_BUILD_PASS_ENV=IX_BASELINE_NODE,IX_BASELINE_LAUNCHER,IX_CANDIDATE \
  ix-build run --ticket AGE-2335 --class point -- \
  cargo test --locked --manifest-path tests/compatibility/Cargo.toml -j 4 -- --test-threads=4
```

The replay uses a temporary home, isolated XDG roots and the `age-file` backend. It verifies help and selected runtime paths with piped streams. A bounded pseudo-terminal run confirms the first cluster teardown prompt, submits a mismatched name to the second prompt and asserts the legacy exit `0` and absence of a `kind` call. The isolated search path contains only an inert `kind` double for that run. The checked-in age identity and blob form a public test pair generated by the pinned `ix secrets set` with a synthetic value.

## Local cluster run

The [kind suite](../crates/ix/tests/local_kind.rs) runs
[IT-003](../spec/integration/IT-003-local-environment-lifecycle.md) against real
clusters. Each test creates its clusters, uses them alone and deletes them. The
suite needs Linux, network access, and Docker, `kind`, `kubectl`, Helm and
`openssl` on `PATH`. The npm scenario needs the pinned npm launcher, in the same
variables as the compatibility replay. `TMPDIR` must be on ext4, Btrfs or tmpfs,
because `ix` keeps its age store on no other Linux filesystem. The nodes of two
clusters use many inotify instances. Set `fs.inotify.max_user_instances` to 512,
because with the usual 128 a node can exit at its start.

```sh
IX_BASELINE_LAUNCHER=/path/to/npm/apps/ix/bin/ix.js \
cargo test --locked -p ix --test local_kind -- --ignored
```

| Scenario | Test |
|---|---|
| SC-01, SC-07 | `an_interrupted_init_and_an_interrupted_refresh_are_finished_by_a_retry` |
| SC-02 | `only_a_valid_plan_with_a_current_receipt_changes_the_target` |
| SC-03 | `a_failed_rollout_keeps_its_neighbour_and_a_retry_finishes_it` |
| SC-04 | `an_interrupted_removal_ends_at_the_next_start_and_a_namesake_stays_private` |
| SC-05 | `an_exposure_of_the_npm_binary_is_removed_for_both_binaries` |
| SC-06 | `source_releases_live_through_up_power_halt_and_teardown` |
| SC-08 | `only_an_exact_confirmation_or_the_bypass_deletes_the_target` |
| SC-09 | `an_init_that_cannot_finish_creates_no_cluster_and_skip_auth_seeds_nobody` |

## Examples

The focused legacy tests replay state transitions whose process dependencies are mocked at the controller boundary. Run these commands from the extracted baseline directory.

```sh
pnpm --filter @agent-ix/ix exec vitest run tests/init-hook.test.ts tests/static-checks.test.ts
pnpm --filter @agent-ix/ix-cli-local exec vitest run tests/cluster-down.test.ts tests/cluster-start.test.ts tests/cluster-stop.test.ts tests/halt-resolve.test.ts tests/refresh-diff.test.ts tests/site-values.test.ts tests/site-values-output.test.ts tests/auth-kubeconfig-issue.test.ts tests/tunnel/expose-overlay.test.ts tests/tunnel/tunnel-config.test.ts
pnpm --filter @agent-ix/ix-cli-elements exec vitest run tests/tap-config.test.ts tests/tap-list.test.ts tests/scaffold.test.ts
```

Live device authorization, a populated OS keyring, real package-manager updates, cluster provisioning and network-backed catalog operations are outside this replay. The matrix identifies their expected effects from the pinned source and requirements.

---
type: reference
---

# Parity of the Rust host with the npm host

This report compares the routes of the Rust `ix` with the npm `ix` that it
replaces. The [compatibility baseline](./compatibility.md) describes the npm
behavior and the porting decisions.

## Compared revisions

| Host | Revision | Build |
|------|----------|-------|
| Rust | `902b41d5d808e0a919e23948ca1c70c19d6c60e3` | Debug profile, default features, Linux x64 |
| npm | `091ba35d93d3d7b74d9e5813a2f8df3a31171c9c` | The pinned baseline of the compatibility replay |

## Routes

The rows are the 63 routes of [argv.tsv](../tests/compatibility/argv.tsv).

- `differs`: the route is present, and the cited criteria require a different
  behavior.
- `unavailable`: the route is present, but the first Rust release cannot
  complete it.
- `module`: an optional module supplies the route.

These differences apply to every route and are not repeated in the rows:

- A failure is on stderr, with empty stdout unless the output is JSON. npm writes
  many failures to stdout.
- An invalid argument exits 3 and a refusal exits 2. npm exits 1 or 2.

The [mismatch record](./compatibility.md#mismatch-record) has the replayed exit
status and output streams of both hosts for each route.

| Route | Result | Criterion | Difference |
|-------|--------|-----------|------------|
| `ix config doctor` | differs | FR-077-AC-3, FR-204-AC-4 | Lists the layers and the origin of every setting. npm lists one line for each file. Names on stderr each stored `true` that npm may have saved for `false`. |
| `ix config edit` | differs | FR-076-AC-3 | The editor gets a staged copy. An invalid or conflicting edit leaves the settings file unchanged. |
| `ix config get` | differs | FR-077-AC-1 | An unknown namespace is reported on stderr with exit status 3. npm reports it on stdout with exit status 1. |
| `ix config set` | differs | FR-077-AC-1, FR-075-AC-6 | An invalid value is refused and reported on stderr. npm stores `maybe` for `updateCheck.enabled`, and stores `true` for `false` in three settings. |
| `ix down` | differs | FR-161-AC-1, FR-161-AC-5, FR-161-AC-8 | A named halt keeps the volume claims of the namespace, and a release of another chart with the selected name is refused. npm deletes the claims and removes that release. A source halt needs named checkouts. |
| `ix elements init` | differs | FR-147-AC-1, FR-147-AC-2, FR-147-AC-3, FR-147-AC-8 | Renders in a staging directory and publishes one project directory. An occupied destination and a name with a separator are refused. The renderer receives no token variables. |
| `ix elements list` | differs | FR-145-AC-5 | A failed tap is a diagnostic beside the results of the other taps. npm shows no results. |
| `ix elements new` | differs | FR-148-AC-3, FR-148-AC-4 | Creates the template repository. npm prints manual steps. |
| `ix elements tap add` | differs | FR-144-AC-2, FR-144-AC-3 | Refuses `.` and `..` as components, which npm accepts, and keeps unknown keys of the file, which npm drops. |
| `ix elements tap list` | differs | FR-144-AC-4, FR-144-AC-6 | Shows an invalid entry that was written by hand. Piped output has no color. |
| `ix elements tap remove` | differs | FR-144-AC-4, FR-144-AC-6 | Can remove an invalid entry. The refusal to remove the root tap is on stderr. npm writes it to stdout. |
| `ix list` | differs | FR-209-AC-5 | `--json` writes the shared local report. An unknown role exits 3. npm exits 2. |
| `ix local admin-reset` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth accept-invite` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config email disable` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config email enable` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config email show` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config email test` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config password-reset set` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config password-reset show` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config registration set` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config registration show` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config social add` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config social list` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config social remove` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth config social show` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth create-user` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth invite` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth kubeconfig issue` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth reset-admin` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth reset-user` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth rotate-password` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth tenant add` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth tenant list` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth tenant remove` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth tenant set-default` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local auth uninvite` | unavailable | FR-095-AC-3 | The first Rust release configures no identity service, so the route fails without a change to the cluster. |
| `ix local cluster down` | differs | FR-069-AC-1, FR-069-AC-3 | A mistyped cluster name and a provider that cannot be read each fail. npm exits 0 and, without a provider, says that the cluster does not exist. |
| `ix local cluster refresh-cert` | differs | FR-070-AC-2, FR-070-AC-3, FR-065-AC-5 | `--if-needed` writes nothing only when the ingress and the wildcard certificate are both ready and cover the hosts. npm checks only the ingress certificate. Success needs the issued host names, and the result names the cluster. |
| `ix local cluster start` | differs | FR-068-AC-3, FR-068-AC-4 | Reports degraded counts from the observed nodes. A denial by the API until the deadline fails. |
| `ix local cluster status` | differs | FR-209-AC-1, FR-209-AC-5 | A running pod that is not ready counts as unhealthy. `--json` writes the shared local report, which has other members than the npm document. |
| `ix local cluster stop` | differs | FR-068-AC-3 | Reports degraded counts from the observed nodes. npm counts every node as stopped. |
| `ix local halt` | differs | FR-161-AC-1, FR-161-AC-5, FR-161-AC-8 | A named halt keeps the volume claims of the namespace, and a release of another chart with the selected name is refused. npm deletes the claims and removes that release. A source halt needs named checkouts. |
| `ix local init` | differs | FR-066-AC-3, FR-066-AC-7 | Resumes a stopped cluster and waits for its API. A missing deployment or identity capability is reported before any effect. |
| `ix local list` | differs | FR-209-AC-5 | `--json` writes the shared local report. An unknown role exits 3. npm exits 2. |
| `ix local refresh` | differs | FR-091-AC-4 | Also reports a new digest under the same version, and separates charts of the same name from different repositories. npm compares the name and version. |
| `ix local status` | differs | FR-209-AC-1, FR-209-AC-5 | A running pod that is not ready counts as unhealthy. `--json` writes the shared local report, which has other members than the npm document. |
| `ix local up` | differs | FR-162-AC-8, FR-160-AC-1 | `--expose` without an admitted connector chart or in source mode is refused before any effect. npm skips the exposure in source mode. Helm reaches the cluster only through the request gate. |
| `ix login` | module | FR-047-AC-2 | The optional module `agent-ix/auth` supplies the route. Without it, `ix` names the module and starts nothing. The module has no identity service in the first release. |
| `ix logout` | module | FR-047-AC-2 | The optional module `agent-ix/auth` supplies the route. Without it, `ix` names the module and starts nothing. The module has no identity service in the first release. |
| `ix secrets list` | differs | FR-082-AC-1, FR-080-AC-7 | A backend that cannot be read is a typed failure on stderr with empty stdout. An age store on XFS or OverlayFS is refused. |
| `ix secrets rm` | differs | FR-082-AC-3, FR-080-AC-3 | Refuses to change a shared age store before `ix config takeover`. `--strict` returns Refused with empty stdout. |
| `ix secrets set` | differs | FR-082-AC-2, FR-080-AC-3 | Refuses to change a shared age store before `ix config takeover`, and refuses before the prompt when an environment override is set. |
| `ix secrets which` | differs | FR-082-AC-1, FR-080-AC-7 | A backend that cannot be read is a typed failure on stderr with empty stdout. An age store on XFS or OverlayFS is refused. |
| `ix tunnel domain` | differs | FR-121-AC-2 | An invalid domain is reported on stderr with empty stdout. npm also writes the failure to stdout. |
| `ix tunnel down` | differs | FR-124-AC-1, FR-124-AC-2 | Verifies the release and its credential before removal, and also removes the unreferenced connector credential. |
| `ix tunnel expose` | differs | FR-123-AC-4, FR-127-AC-1 | Needs a routing profile and a connector chart that the operator approved. npm needs neither. |
| `ix tunnel status` | differs | FR-125-AC-2, FR-125-AC-3 | Lists only recorded or explicit hosts. A failed read is a failure. npm reports that the connector is not installed. |
| `ix tunnel unexpose` | differs | FR-128-AC-1, FR-128-AC-4 | A legacy exposure needs an explicit target before removal. |
| `ix tunnel up` | differs | FR-123-AC-4, FR-129-AC-2 | Needs a routing profile and a connector chart that the operator approved. A release that cannot be exposed makes the command fail. npm reports the row and exits 0. |
| `ix up` | differs | FR-162-AC-8, FR-160-AC-1 | `--expose` without an admitted connector chart or in source mode is refused before any effect. npm skips the exposure in source mode. Helm reaches the cluster only through the request gate. |
| `ix update` | differs | FR-139-AC-1, FR-140-AC-1, FR-205-AC-3 | Updates only through the proven installation owner. `--registry` is refused. npm accepts it. |
| `ix whoami` | module | FR-047-AC-2 | The optional module `agent-ix/auth` supplies the route. Without it, `ix` names the module and starts nothing. The module has no identity service in the first release. |

## Startup time

Median of ten runs of each command in the compatibility replay, on one Linux x64
computer that was also running builds. The other load makes single runs vary.
The Rust host is a debug build. The npm host runs on Node.js.

| Command | npm | Rust |
|---------|-----|------|
| `ix --version` | 241 ms | 3.7 ms |
| `ix config get theme` | 638 ms | 5.2 ms |

## Results by kind

Each row gives the revision that was tested. All runs were on Linux x64.
`passed` applies to the cited tests only.

| Kind | Result | Revision | Tests |
|------|--------|----------|-------|
| Isolated cluster | passed | `0de47fd7` | `source_releases_live_through_up_power_halt_and_teardown`, `shorthand_down_halts_releases_without_deleting_the_cluster` |
| Isolated cluster | passed | `10fceaf6` | `a_throwaway_environment_deploys_runs_and_leaves_nothing` (built with the catalog writer, from the working tree before this commit) |
| PTY | passed | `902b41d5` | `terminal_teardown_rejects_a_mismatched_name` |
| PTY | passed | `0de47fd7` | `a_terminal_takeover_needs_the_operators_confirmation`, `masked_set_keeps_input_off_the_terminal_and_rejects_invalid_mutations` |
| Migration | passed | `902b41d5` | `each_host_reads_the_state_that_the_other_one_wrote`, `legacy_tap_state_and_listing` |
| Migration | passed | `0de47fd7` | `the_npm_binary_and_the_host_share_one_home_across_the_switch`, `the_published_typescript_release_switches_to_the_rust_package_and_back` |
| Offline | passed | `0de47fd7` | `offline_modes_use_only_the_cached_check`, `offline_image_previews_use_only_verified_stored_packages`, `init_scaffolds_a_tap_element_online_and_from_cache` |
| Synthetic executable | passed | `0de47fd7` | `an_update_calls_cargo_once_and_reports_the_return_command`, `tools_receive_no_outer_repository_and_the_renderer_no_token` |

## Not compared

- Effects on a live cluster or account that no test above covers.
- macOS, Linux on Arm and Windows.
- The effects of `ix local auth` and `ix login` on a live identity service.
- The effects of `ix tunnel` on a live Cloudflare account.

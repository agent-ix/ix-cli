# Site values — operator settings for `ix local up`

Charts ship with empty site defaults: scrape targets, URLs and similar
settings belong to the operator. `ix local up <app>` reads them from one
optional file per app.

## File

```
<ix config dir>/values.d/<app>.yaml
```

`<ix config dir>` is the directory that holds `config.d/local.yaml`
(`$XDG_CONFIG_HOME/ix`, by default `~/.config/ix`). `<app>` is the name you
pass to `ix local up`. A [second cluster](local-clusters.md) reads
`<ix config dir>/clusters/<cluster>/values.d/<app>.yaml` instead. The file is optional; without it `ix local up` behaves
as it does without site values.

## Shape

For an app (umbrella chart), put `global` at the top level and each child
chart's settings under the child's name:

```yaml
global:
  siteName: example
prometheus:
  scrapeTargets:
    - host-a.example.test:9100
```

For a single service, write the values of that service's chart.

## How it is applied

| Mode                   | Applied as                                                                                                                        |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| Image, app             | `-f <file>` on the single umbrella install                                                                                        |
| Image, single service  | `-f <file>` on that service's install                                                                                             |
| Source, app            | Each child release receives `global` plus the key named after the child, after the repo's own profile overlay, so your values win |
| Source, single service | `-f <file>` after the chart's own values                                                                                          |

Values `ix` sets from `ix config` (domains, tunnel, host mounts, image tag)
are passed with `--set` and always win over the file.

`ix local up` prints `Site values: <path>` when a file is applied. A file that
cannot be read or is not a YAML mapping stops the command before anything is
pulled or installed, and the error names the file.

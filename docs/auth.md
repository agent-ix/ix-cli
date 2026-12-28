# Manage users in the local cluster

`ix local auth` manages users, invitations, passwords and tenant membership in
the identity service of your local cluster. Run the commands on the computer
that has the kubeconfig of that cluster.

User, invitation and tenant commands need two settings that a new cluster does
not have: [the operator profile](#enable-the-operator-profile) and
[a registration policy](#allow-new-users) that allows new users.

## Create the administrator

```bash
export IX_PUBLIC_BASE_URL=https://cloud.example.dev
ix local init
```

`ix local init` creates the cluster, deploys the default apps and creates the
first administrator. It writes the temporary password to the Secret
`system/admin-bootstrap`. The login URL must use HTTPS. You can also set it as
`domain.publicBaseUrl` in the `ix` configuration. Use `--skip-auth` to create a
cluster without an administrator.

## Enable the operator profile

The `auth` chart installs without the operator account. Until you enable its
operator profile, `kubeconfig issue` reports a missing operator token Secret.
`ix` has no command for this.

Put the values from
[Chart settings](https://github.com/agent-ix/auth/blob/main/docs/operator-lifecycle.md#chart-settings)
in the [site values file](./site-values.md) `values.d/auth.yaml`. They name the
API server's address and the tenants that the operator may manage. The tenant
that `ix local init` creates is named `default`. Then apply them:

```bash
ix local up auth
kubectl rollout restart deployment/identity -n auth
```

## Switch to the operator kubeconfig

```bash
ix local auth kubeconfig issue --output ~/.kube/ix-local.yaml
export KUBECONFIG=~/.kube/ix-local.yaml
```

The operator kubeconfig can manage users and cannot change the cluster. The file
is created with mode `600`, and its directory must exist. `--force` replaces an
existing file. `--context-name` changes the context name from `ix-local`.

Each command accepts one of the two kubeconfigs:

| Commands | Kubeconfig |
|---|---|
| `invite`, `uninvite`, `create-user`, `reset-user`, `tenant` | Operator |
| `accept-invite`, `rotate-password` | Operator |
| `kubeconfig issue`, `kubeconfig rotate`, `reset-admin`, `config`, `ix local init` | Cluster administrator |

With the wrong kubeconfig, the command changes nothing and names the one to use.

## Allow new users

Registration is closed by default, and `ix` then refuses `create-user` and
`invite`. Allow invitations with the cluster administrator kubeconfig:

```bash
ix local auth config registration set invite_only
```

## Add a user

Create a user who can log in at once:

```bash
ix local auth create-user testbot@example.com --tenant <tenant-id>
```

`ix` generates a password unless you pipe one in with `--password-stdin`. If
`agent-browser` is installed, `ix` saves the login there. `--vault-name` selects
the name of that entry, and `--no-save-vault` skips it.

Or invite a person, who then chooses a password:

```bash
ix local auth invite alice@example.com --groups developers --ttl 48
```

Send the printed URL to the person. The invitation is valid for 72 hours, or for
`--ttl` hours from 1 to 168. The new user joins your own primary tenant.
`--username` and `--display-name` set the profile. `ix local auth uninvite
alice@example.com` revokes an invitation that was not accepted.

To accept an invitation without a browser, give the token from the URL:

```bash
ix local auth accept-invite <token> --generate --show-generated
```

Use `--password-stdin` in place of `--generate` to choose the password.

## Change or reset a password

```bash
ix local auth reset-user alice@example.com
```

This prints a reset for the user, valid for one hour, or for `--ttl` hours up to
24. It is refused for administrators.

If you know the current password, replace it directly. The first input line is
the current password, and the second is the new one:

```bash
printf '%s\n' "$CURRENT" "$NEW" | ix local auth rotate-password alice@example.com \
  --current-password-stdin --new-password-stdin
```

`--generate` replaces the second line with a generated password.
`--show-generated` prints it.

Passwords and secrets are read only from piped input, never from an argument.

## Manage tenant membership

```bash
ix local auth tenant list alice@example.com
ix local auth tenant add alice@example.com --tenant <tenant-id> --role admin
ix local auth tenant set-default alice@example.com --tenant <tenant-id>
ix local auth tenant remove alice@example.com --tenant <tenant-id>
```

The roles are `member`, `admin` and `owner`. The default is `member`.
`--is-default` on `tenant add` also makes the tenant the user's default.

## Configure registration and login

These commands need the cluster administrator kubeconfig. Each group has a
`show` command that prints the current setting.

```bash
ix local auth config registration set invite_only
ix local auth config password-reset set email
ix local auth config email enable --smtp-host smtp.example.com --smtp-port 587 \
  --smtp-user mailer --from no-reply@example.com --smtp-password-stdin < smtp-password
ix local auth config social add example --display-name Example --type oidc \
  --issuer https://login.example.com --client-id ix --client-secret-stdin < client-secret
```

- `registration` accepts `closed`, `invite_only`, `admin_approved` and
  `self_service`.
- `password-reset` accepts `cli_only`, `email` and `disabled`.
- `email` also has `disable`.
- `social` also has `list` and `remove <id>`. An `oauth2` provider needs
  `--authorize-url`, `--token-url` and `--userinfo-url`.

Each change restarts the identity service and waits up to 120 seconds for it.
`--rollout-timeout` changes the limit.

## Recover access

### Operator kubeconfig lost

Issue it again with the cluster administrator kubeconfig. Copies on other
computers keep working.

### Cluster administrator kubeconfig lost

For a local kind cluster, run `kind get kubeconfig --name <cluster>`.

### Administrator password lost

With the cluster administrator kubeconfig:

```bash
ix local auth reset-admin
```

This prints a temporary password once and replaces the Secret
`system/admin-bootstrap`. `--user` selects an administrator by email or username.

### Operator kubeconfig exposed

Replace the operator credential with the cluster administrator kubeconfig:

```bash
ix local auth kubeconfig rotate --reissue --output ~/.kube/ix-local.yaml
```

This revokes every operator kubeconfig and every token made from one, on every
computer. `ix` asks before it starts. `--force` skips the question, and a script
needs it. `--reissue` replaces the file at `--output` with a new kubeconfig.
Without `--reissue`, run `kubeconfig issue` afterwards.

Kubernetes can accept a revoked token for a few more seconds.

If the command fails after it deleted the old account, its message says that the
earlier kubeconfigs are invalid and what to run next.

### Operator account missing

A rotation that was cut off can leave the cluster without the account
`system/ix-cli-admin`. Restore it with Helm, because `ix` leaves an unchanged
release as it is. Use the chart version that `helm list -n auth` shows:

```bash
helm upgrade auth <chart> -n auth --reuse-values
ix local auth kubeconfig rotate --reissue --output ~/.kube/ix-local.yaml
```

## Upgrade an `auth` release with the pod exec role

An early build of the `auth` chart created a role for pod exec. The role matched
no pod, so it gave the operator no access. `ix` still refuses to upgrade or halt
a release that records it. To check for it, use the cluster administrator
kubeconfig:

```bash
helm get manifest auth -n auth | grep identity-admin-exec
```

No output means that you can skip this section. Otherwise upgrade the release
once with Helm. Do not uninstall it, and do not delete the role by hand:

1. Get an `auth` chart that contains the scoped operator profile, and enable the
   profile in your values. It is off by default, and without it the upgrade
   removes the operator account. This command must print at least one line:

   ```bash
   helm template auth <chart> -n auth -f <values> | grep ix-cli-operator-proxy
   ```

2. Upgrade the release with the same values. If the upgrade fails, correct the
   cause and run it again. Continue when `helm status auth -n auth` shows
   `deployed`:

   ```bash
   helm upgrade auth <chart> -n auth -f <values>
   ```

3. Check that the operator account exists:

   ```bash
   kubectl get serviceaccount -n system ix-cli-admin
   ```

   Then check that Helm removed the old role and its binding. Both commands must
   report `NotFound`:

   ```bash
   kubectl get role -n auth identity-admin-exec
   kubectl get rolebinding -n auth ix-cli-admin-exec
   ```

4. Restart the identity service. Helm changes its configuration but not its pod,
   and operator commands fail with status 503 until it restarts:

   ```bash
   kubectl rollout restart deployment/identity -n auth
   kubectl rollout status deployment/identity -n auth
   ```

5. Replace the operator credential, because the old one survives the upgrade:

   ```bash
   ix local auth kubeconfig rotate --reissue --output ~/.kube/ix-local.yaml
   ```

6. Apply the chart once with `ix`, with the same values in the
   [site values file](./site-values.md). This adds the Secret keys that the newer
   identity service needs, which Helm does not create:

   ```bash
   ix local up auth
   ```

   If `ix` reports that a Secret has another owner, it did not create that Secret.
   Set the annotation that the message names, then run the command again:

   ```bash
   kubectl annotate secret <secret> -n auth ix.agent-ix.org/owner=release/auth/auth
   ```

After that, `ix` upgrades and halts the release as usual.

Everyone signs in again after this upgrade. It ends the sessions that the earlier
version opened. Sign-in can answer 503 for a few seconds after the services
restart.

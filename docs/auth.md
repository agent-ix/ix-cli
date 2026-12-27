# Manage users in the local cluster

The first Rust release has no configured live identity backend. Its `ix local
auth` command group is unavailable. The contracts and examples below describe
the intended local integration and do not indicate that auth is live in that
release.

`ix local auth` manages users, invitations, passwords and tenant membership in
the identity service of your local cluster. Run the commands on the computer
that has the kubeconfig of that cluster.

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
| `kubeconfig issue`, `reset-admin`, `config`, `ix local init` | Cluster administrator |

With the wrong kubeconfig, the command changes nothing and names the one to use.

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

Replace its service account. This revokes every operator kubeconfig and every
token made from one. Deleting only the token Secret does not revoke those tokens.

Use the cluster administrator kubeconfig. Save both objects first, without the
token and the metadata of the old account:

```bash
kubectl get serviceaccount -n system ix-cli-admin -o json | jq '
  {apiVersion, kind, imagePullSecrets, automountServiceAccountToken,
   metadata: (.metadata | {name, namespace, labels, annotations})}
  | with_entries(select(.value != null))' > ix-cli-admin.json
kubectl get secret -n system ix-cli-admin-token -o json | jq '
  def keep: (. // {}) | with_entries(select(.key | startswith("kubernetes.io/") | not));
  {apiVersion, kind, type,
   metadata: (.metadata | {name, namespace, labels: (.labels | keep),
     annotations: ((.annotations | keep)
       + {"kubernetes.io/service-account.name": "ix-cli-admin"})})}' > ix-cli-admin-token.json
```

Check that both files are complete. Then replace the account and issue a new
kubeconfig:

```bash
kubectl delete serviceaccount -n system ix-cli-admin
kubectl wait --for=delete secret/ix-cli-admin-token -n system --timeout=30s
kubectl create -f ix-cli-admin.json
kubectl create -f ix-cli-admin-token.json
ix local auth kubeconfig issue --output ~/.kube/ix-local.yaml --force
```

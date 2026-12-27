// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Built-in route names and argument definitions for FR-047.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::builder::{OsStringValueParser, PossibleValuesParser};
use clap::{Arg, ArgAction, ArgGroup, Command, value_parser};
use clap_complete::Shell;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::implements;

pub(crate) const DIAGNOSTICS_FORMAT: &str = "diagnostics-format";
pub(crate) const ALIASES: [(&str, &str); 3] = [("up", "up"), ("down", "halt"), ("list", "list")];

#[implements("FR-047-AC-1", "FR-047-AC-2", "FR-047-AC-14")]
pub(crate) fn command() -> Command {
    let local = local();
    let mut root = group("ix", "Agent IX command-line host")
        .bin_name("ix")
        .version(env!("CARGO_PKG_VERSION"))
        .long_version(crate::LONG_VERSION)
        .args([
            option("config-root")
                .value_parser(value_parser!(OsString))
                .help("Override the IX configuration root")
                .global(true),
            flag("no-project-config")
                .help("Ignore project configuration")
                .global(true),
            option(DIAGNOSTICS_FORMAT)
                .value_name("FORMAT")
                .value_parser(value_parser!(DiagnosticsFormat))
                .help("Format diagnostics as human or json")
                .global(true),
        ]);
    for (alias, target) in ALIASES {
        if let Some(route) = local.find_subcommand(target) {
            root = root.subcommand(route.clone().name(alias));
        }
    }

    root.subcommands([
        config(),
        doctor(),
        elements(),
        lifecycle_mutation("install", "Install a marketplace module").args([
            positional("module", "MODULE").required_unless_present("lock"),
            option("lock")
                .value_parser(value_parser!(PathBuf))
                .conflicts_with("module"),
            flag("offline"),
            flag("inactive"),
        ]),
        lifecycle_mutation("link", "Install a captured local module").args([
            required("directory", "DIRECTORY").value_parser(value_parser!(PathBuf)),
            option("dependency-lock").value_parser(value_parser!(PathBuf)),
            flag("inactive"),
        ]),
        local,
        marketplace(),
        marketplace_search(),
        module(),
        modules(),
        lifecycle_mutation("rollback", "Activate selected retained module receipts")
            .arg(receipt_ids()),
        secrets(),
        tunnel(),
        lifecycle_mutation("uninstall", "Remove selected module receipts").arg(receipt_ids()),
        leaf("update", "Check or update the Rust IX installation").args([
            positional("module", "PUBLISHER/NAME")
                .conflicts_with("check")
                .help("Update one installed module"),
            flag("modules")
                .conflicts_with_all(["check", "module"])
                .help("Update every installed module that has a newer version"),
            flag("project").help("Update modules of the project scope"),
            flag("check").help("Report the available update without installing it"),
            flag("offline").help("Use the cached check without contacting the source"),
            option("registry"),
        ]),
        leaf("version", "Show Rust IX version and source provenance")
            .arg(flag("json").help("Write version information as JSON")),
        leaf(
            "completion",
            "Generate shell completion from the built-in routes",
        )
        .arg(required("shell", "SHELL").value_parser(value_parser!(Shell))),
    ])
}

fn modules() -> Command {
    leaf("modules", "List installed modules")
        .long_about(
            "List installed modules. These are the command modules of ix. The specification modules that Quoin and Quire \
             read are managed by `quoin module`, or `ix quoin module`.",
        )
        .args([
            flag("project").global(true),
            flag("json").global(true),
            flag("outdated").help("List modules with a newer version, and pinned modules"),
            flag("offline").help("Use cached catalogs only"),
        ])
        .subcommands([
            leaf("pin", "Keep a module at its installed version")
                .arg(required("module", "PUBLISHER/NAME")),
            leaf("unpin", "Let a pinned module update again")
                .arg(required("module", "PUBLISHER/NAME")),
            leaf(
                "authority",
                "List module trust decisions and operation grants",
            ),
            leaf("grant", "Permit one operation to an active module command").args([
                required("module", "PUBLISHER/NAME"),
                required("command", "COMMAND").num_args(1..),
                option("operation").required(true),
                option("audience").required(true),
                option("secret"),
            ]),
            leaf(
                "lock",
                "Write the exact versions of modules and their dependencies to a lockfile",
            )
            .args([
                required("module", "MODULE").num_args(1..),
                option("output")
                    .required(true)
                    .value_name("FILE")
                    .value_parser(value_parser!(PathBuf))
                    .help("Write the lockfile here. `ix install --lock FILE` installs it"),
                flag("offline").help("Use cached catalogs only"),
            ]),
            leaf("repair", "Recover the selected module scope"),
            leaf("revoke", "Withdraw module trust or one operation grant")
                .args([
                    option("source"),
                    option("publisher"),
                    option("artifact"),
                    option("grant"),
                ])
                .group(
                    ArgGroup::new("selection")
                        .args(["source", "publisher", "artifact", "grant"])
                        .required(true),
                ),
        ])
}

/// Return every root owned by a built-in route. Modules cannot claim them.
#[implements("FR-049-AC-8")]
pub(crate) fn reserved_roots() -> BTreeSet<String> {
    command()
        .get_subcommands()
        .map(|root| root.get_name().to_owned())
        .chain(["help".to_owned()])
        .collect()
}

#[implements("FR-115-AC-1")]
fn lifecycle_mutation(name: &'static str, description: &'static str) -> Command {
    leaf(name, description).args([flag("project"), flag("json")])
}

#[implements("FR-135-AC-1", "FR-136-AC-1", "FR-137-AC-1", "FR-138-AC-2")]
fn module() -> Command {
    let platform = || {
        option("platform")
            .value_name("OS/ARCH")
            .help("Check for this platform instead of the running one")
    };
    group("module", "Create, check and package a module").subcommands([
        leaf("new", "Create a module directory").args([
            required("id", "PUBLISHER/NAME"),
            choice("kind", ["command", "server"]).default_value("command"),
            option("output-dir")
                .value_parser(value_parser!(PathBuf))
                .default_value("."),
        ]),
        leaf("validate", "Check a module directory or package").args([
            required("path", "PATH").value_parser(value_parser!(PathBuf)),
            platform(),
            flag("json"),
        ]),
        leaf("test", "Run a module's fixture cases").arg(
            positional("path", "PATH")
                .value_parser(value_parser!(PathBuf))
                .default_value("."),
        ),
        leaf("package", "Package a module for a marketplace").args([
            required("path", "PATH").value_parser(value_parser!(PathBuf)),
            option("output-dir")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
            platform(),
            flag("json"),
        ]),
    ])
}

fn receipt_ids() -> Arg {
    required("receipts", "RECEIPT_ID").num_args(1..)
}

fn config() -> Command {
    group("config", "Read and edit plugin configuration").subcommands([
        leaf("doctor", "Check IX configuration"),
        leaf("edit", "Open a plugin configuration for editing").arg(positional("plugin", "PLUGIN")),
        leaf("get", "Read a configuration value").args([
            required("plugin-or-key", "PLUGINORKEY"),
            positional("key", "KEY"),
        ]),
        leaf("set", "Set a configuration value").args([
            required("plugin-or-key", "PLUGINORKEY"),
            required("key-or-value", "KEYORVALUE"),
            positional("value", "VALUE")
                .num_args(0..)
                .action(ArgAction::Append),
        ]),
        leaf(
            "takeover",
            "Let the Rust ix write the age store of the npm ix",
        )
        .args([
            flag("undo")
                .conflicts_with("yes")
                .help("Return the age store to the npm ix"),
            flag("yes")
                .short('y')
                .help("Confirm that no npm ix is in use, also outside PATH"),
        ]),
    ])
}

#[implements("FR-143-AC-1")]
fn doctor() -> Command {
    leaf("doctor", "Check the IX installation and its external tools").arg(
        positional("surface", "SURFACE")
            .value_parser(PossibleValuesParser::new(
                crate::doctor::SURFACES.map(|(name, _)| name),
            ))
            .num_args(0..)
            .action(ArgAction::Append),
    )
}

fn elements() -> Command {
    group("elements", "Find elements and scaffold repositories").subcommands([
        leaf("init", "Initialize a repository from an element")
            .args([required("type", "TYPE"), required("name", "NAME")])
            .args(repository_options())
            .args(element_sources())
            .arg(flag("project").help("Use a module installed for the current project")),
        leaf("list", "List available elements").args(element_sources()),
        leaf("new", "Create a new element")
            .arg(required("name", "NAME"))
            .args(repository_options()),
        group("tap", "Manage element sources").subcommands([
            leaf("add", "Add an element source").arg(required("url", "URL")),
            leaf("list", "List element sources"),
            leaf("remove", "Remove an element source").arg(required("url", "URL")),
        ]),
    ])
}

fn repository_options() -> [Arg; 4] {
    [
        option("org").help("GitHub organization that owns the repository"),
        option("output-dir").help("Directory that receives the repository directory"),
        flag("no-git").help("Skip the Git commit and the GitHub repository"),
        flag("no-github").help("Skip the GitHub repository"),
    ]
}

fn element_sources() -> [Arg; 2] {
    [
        flag("refresh")
            .help("Fetch new element lists before use")
            .conflicts_with("offline"),
        flag("offline").help("Use cached element lists and templates only"),
    ]
}

#[implements("FR-072-AC-4", "FR-072-AC-5", "FR-073-AC-5", "FR-074-AC-3")]
fn marketplace() -> Command {
    group("marketplace", "Manage marketplace catalog sources").subcommands([
        leaf("add", "Register a catalog source").args([
            required("source", "OWNER/REPO OR SOURCE"),
            choice("kind", ["private", "git", "local", "https"]),
            option("location").value_name("HTTPS_URL_OR_ABSOLUTE_PATH"),
            option("publisher").value_name("PUBLISHER"),
            option("revision").value_name("GIT_COMMIT"),
            option("credential-ref").value_name("NAMESPACE/KEY"),
        ]),
        leaf("list", "List registered catalog sources").arg(flag("json")),
        leaf("remove", "Unregister a catalog source").arg(required("source", "SOURCE")),
        marketplace_search(),
        leaf("refresh", "Refresh marketplace catalog snapshots").args([
            option("source").value_name("SOURCE"),
            flag("offline"),
            flag("json"),
        ]),
        leaf("index", "Generate an IX catalog index").args([
            required("input", "INPUT").value_parser(value_parser!(PathBuf)),
            option("output-dir")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
            flag("from-source-list").help("Read the shared plugin and module source list"),
        ]),
    ])
}

#[implements("FR-073-AC-5")]
fn marketplace_search() -> Command {
    leaf("search", "Search registered marketplace catalogs").args([
        positional("query", "QUERY"),
        option("source").value_name("SOURCE"),
        flag("offline").help("Read previous snapshots without accessing sources"),
        flag("refresh").help("Fetch new snapshots before searching"),
        flag("json"),
    ])
}

fn local() -> Command {
    group("local", "Manage the local cluster and services").subcommands([
        leaf("admin-reset", "Reset the local administrator password").arg(option("user")),
        auth(),
        leaf("catalog", "List deployable services in the catalog")
            .args(catalog_options())
            .arg(flag("json").help("Write the deployable service catalog as JSON")),
        group("cluster", "Manage an existing local cluster").subcommands([
            leaf("create", "Create a kind cluster and wait for its API")
                .args([option("name"), flag("json")]),
            leaf("down", "Delete the local cluster").arg(flag("yes").short('y')),
            leaf("refresh-cert", "Refresh local cluster certificates").arg(flag("if-needed")),
            leaf("start", "Start the local cluster"),
            leaf("status", "Show local cluster status")
                .arg(flag("json").help("Write what runs in the cluster as JSON")),
            leaf("stop", "Stop the local cluster"),
        ]),
        ephemeral(),
        leaf("halt", "Stop selected services").args([
            services(),
            flag("from-source"),
            flag("src"),
            option("namespace")
                .short('n')
                .help("Namespace of a service that up --namespace deployed"),
            flag("yes").short('y'),
        ]),
        leaf("init", "Bootstrap the local cluster").args([
            flag("reconfigure-credentials"),
            option("include-tag"),
            option("exclude-tag"),
            flag("skip-auth"),
            option("http-port").help("Host port of HTTP on a new cluster, or auto"),
            option("https-port").help("Host port of HTTPS on a new cluster, or auto"),
            flag("offline")
                .help("Repair a running cluster from local charts, images and manifests only")
                .requires_all(["cert-manager-manifest", "ingress-manifest"]),
            option("cert-manager-manifest")
                .help("Local cert-manager manifest for --offline")
                .value_parser(clap::value_parser!(PathBuf))
                .requires("offline"),
            option("ingress-manifest")
                .help("Local ingress-nginx manifest for --offline")
                .value_parser(clap::value_parser!(PathBuf))
                .requires("offline"),
        ]),
        leaf("list", "List deployable services")
            .args(catalog_options())
            .arg(
                flag("json")
                    .help("Write what runs in the cluster as JSON")
                    .conflicts_with_all(["refresh", "role", "category", "tag"]),
            ),
        leaf("refresh", "Refresh the deployable service catalog")
            .arg(flag("json").help("Write the catalog count and refresh result as JSON")),
        group("release", "Manage one exact local Helm release").subcommands([leaf(
            "remove",
            "Remove an exact release from a namespace",
        )
        .args([
            required("release", "RELEASE"),
            option("namespace").short('n').default_value("default"),
            flag("json"),
        ])]),
        leaf("status", "Show the status of local services")
            .arg(flag("json").help("Write what runs in the cluster as JSON")),
        leaf("up", "Deploy selected services")
            .args([
                services(),
                option("profile")
                    .value_name("PUBLISHER/MODULE:NAME")
                    .help("Deploy the servers of an installed profile")
                    .conflicts_with_all([
                        "bundle",
                        "server",
                        "services",
                        "from-source",
                        "src",
                        "latest",
                    ]),
                option("bundle")
                    .value_name("PUBLISHER/MODULE:NAME")
                    .help("Deploy the servers of an installed bundle")
                    .conflicts_with_all(["server", "services", "from-source", "src", "latest"]),
                option("server")
                    .value_name("PUBLISHER/MODULE:NAME")
                    .help("Deploy one server of an installed module")
                    .conflicts_with_all(["services", "from-source", "src", "latest"]),
                flag("project")
                    .help("Select the profile, bundle or server from the project scope")
                    .requires("module"),
                flag("from-source"),
                flag("src"),
                option("tag"),
                option("namespace").short('n'),
                option("include-tag").action(ArgAction::Append),
                option("exclude-tag").action(ArgAction::Append),
                flag("continue-on-error"),
                flag("latest"),
                flag("refresh"),
                flag("expose"),
                flag("plan")
                    .help("Show the ordered deployment plan")
                    .conflicts_with_all(["diff", "dry-run"]),
                flag("diff")
                    .help("Compare the plan with the selected cluster")
                    .conflicts_with("dry-run"),
                flag("dry-run").help("Render and validate charts without writes"),
                flag("offline").help("Use only locally available deployment inputs"),
                flag("json").help("Write the preview or the deployment result as JSON"),
            ])
            .group(ArgGroup::new("module").args(["profile", "bundle", "server"])),
    ])
}

fn catalog_options() -> [Arg; 4] {
    [
        flag("refresh"),
        choice("role", ["app", "service"]),
        option("category"),
        option("tag"),
    ]
}

fn ephemeral() -> Command {
    group("ephemeral", "Run commands in throwaway clusters").subcommands([
        leaf("cleanup", "Delete throwaway clusters that no run owns"),
        leaf(
            "run",
            "Create a cluster, deploy a profile, run a command and delete it",
        )
        .args([
            option("profile")
                .value_name("PUBLISHER/MODULE:NAME")
                .required(true),
            option("timeout")
                .value_name("SECONDS")
                .value_parser(value_parser!(u64)),
            option("logs-dir").value_parser(value_parser!(PathBuf)),
            flag("keep").help("Keep the cluster for a look"),
            flag("skip-auth").help("Create the cluster without the identity service"),
            Arg::new("command")
                .value_name("COMMAND")
                .value_parser(OsStringValueParser::new())
                .num_args(1..)
                .last(true)
                .required(true),
        ]),
    ])
}

fn auth() -> Command {
    group("auth", "Manage authentication in the local cluster").subcommands([
        leaf("accept-invite", "Accept a local invitation").args([
            required("token", "TOKEN"),
            flag("password-stdin"),
            flag("generate"),
            flag("show-generated"),
        ]),
        auth_config(),
        leaf("create-user", "Create a local user").args([
            email(),
            option("tenant").required(true),
            option("username"),
            option("display-name"),
            flag("password-stdin"),
            option("vault-name"),
            flag("no-save-vault"),
        ]),
        leaf("invite", "Invite a user").args([
            email(),
            option("username"),
            option("display-name"),
            option("groups"),
            integer_option("ttl"),
        ]),
        group("kubeconfig", "Manage operator kubeconfigs").subcommands([
            leaf("issue", "Issue an operator kubeconfig").args([
                option("output").short('o').required(true),
                option("context-name"),
                flag("force"),
            ]),
            leaf(
                "rotate",
                "Revoke every operator kubeconfig and replace the credential",
            )
            .args([
                flag("reissue").help("Write a new kubeconfig to --output after the rotation"),
                option("output")
                    .short('o')
                    .help("Destination of the new kubeconfig, which is replaced"),
                flag("force").help("Do not ask for confirmation"),
            ]),
        ]),
        leaf("reset-admin", "Reset the local administrator password").arg(option("user")),
        leaf("reset-user", "Reset a local user password").args([email(), integer_option("ttl")]),
        leaf("rotate-password", "Rotate a local user password").args([
            email(),
            flag("current-password-stdin"),
            flag("new-password-stdin"),
            flag("generate"),
            flag("show-generated"),
        ]),
        group("tenant", "Manage local tenant membership").subcommands([
            leaf("add", "Add a user to a tenant").args([
                email(),
                tenant(),
                choice("role", ["member", "admin", "owner"]),
                flag("is-default"),
            ]),
            leaf("list", "List a user's tenants").arg(email()),
            leaf("remove", "Remove a user from a tenant").args([email(), tenant()]),
            leaf("set-default", "Set a user's default tenant").args([email(), tenant()]),
        ]),
        leaf("uninvite", "Revoke an invitation").arg(email()),
    ])
}

fn auth_config() -> Command {
    group("config", "Configure local authentication").subcommands([
        group("email", "Configure email delivery").subcommands([
            leaf("disable", "Disable email delivery").arg(integer_option("rollout-timeout")),
            leaf("enable", "Enable email delivery").args([
                option("smtp-host").required(true),
                integer_option("smtp-port").required(true),
                option("smtp-user").required(true),
                option("from").required(true),
                flag("smtp-password-stdin"),
                flag("no-starttls"),
                integer_option("rollout-timeout"),
            ]),
            leaf("show", "Show email delivery settings"),
            leaf("test", "Send a test email").arg(required("to", "TO")),
        ]),
        group("password-reset", "Configure password resets").subcommands([
            leaf("set", "Set the password reset mode")
                .args([required("mode", "MODE"), integer_option("rollout-timeout")]),
            leaf("show", "Show the password reset mode"),
        ]),
        group("registration", "Configure user registration").subcommands([
            leaf("set", "Set the registration mode")
                .args([required("mode", "MODE"), integer_option("rollout-timeout")]),
            leaf("show", "Show the registration mode"),
        ]),
        group("social", "Manage social login providers").subcommands([
            leaf("add", "Add a social login provider").args([
                id(),
                option("display-name").required(true),
                choice("type", ["oidc", "oauth2"]).required(true),
                option("client-id").required(true),
                flag("client-secret-stdin"),
                option("issuer"),
                option("authorize-url"),
                option("token-url"),
                option("userinfo-url"),
                option("scopes"),
                option("auto-link"),
                integer_option("rollout-timeout"),
            ]),
            leaf("list", "List social login providers"),
            leaf("remove", "Remove a social login provider")
                .args([id(), integer_option("rollout-timeout")]),
            leaf("show", "Show a social login provider").arg(id()),
        ]),
    ])
}

fn secrets() -> Command {
    group("secrets", "Manage IX credentials").subcommands([
        leaf("list", "List registered secret names"),
        leaf("rm", "Remove a stored secret").args([id(), flag("strict"), module_scope()]),
        leaf("set", "Store a secret").args([id(), module_scope()]),
        leaf("which", "Show how a secret is resolved").args([id(), module_scope()]),
        group("age", "Manage the isolated age store").subcommand(leaf(
            "import",
            "Stop npm age writers, then import with IX_AGE_STORE=isolated",
        )),
    ])
}

fn module_scope() -> Arg {
    flag("project").help("Select a module secret of the current project")
}

fn tunnel() -> Command {
    group("tunnel", "Manage Cloudflare Tunnel exposure").subcommands([
        leaf("domain", "Read or set the tunnel domain").arg(positional("domain", "VALUE")),
        leaf("down", "Stop the tunnel"),
        leaf("expose", "Expose an app through the tunnel")
            .args([required("app", "APP"), option("hostname")])
            .args(tunnel_selection()),
        leaf("status", "Show tunnel status").arg(flag("json")),
        leaf("unexpose", "Stop exposing an app through the tunnel")
            .arg(required("app", "APP"))
            .args(tunnel_selection()),
        leaf("up", "Start the tunnel"),
    ])
}

fn tunnel_selection() -> [Arg; 2] {
    [
        option("namespace").help("Namespace, if several releases share the name"),
        option("resolve-legacy")
            .value_name("CLUSTER/NAMESPACE")
            .help("Bind the name-only entry of the npm command to this release"),
    ]
}

fn leaf(name: &'static str, description: &'static str) -> Command {
    Command::new(name).about(description)
}

fn group(name: &'static str, description: &'static str) -> Command {
    leaf(name, description)
        .arg_required_else_help(true)
        .external_subcommand_value_parser(OsStringValueParser::new())
}

fn option(name: &'static str) -> Arg {
    Arg::new(name).long(name).value_name("VALUE")
}

fn integer_option(name: &'static str) -> Arg {
    option(name)
        .value_parser(value_parser!(i64))
        .allow_negative_numbers(true)
}

fn flag(name: &'static str) -> Arg {
    Arg::new(name).long(name).action(ArgAction::SetTrue)
}

fn choice<const N: usize>(name: &'static str, choices: [&'static str; N]) -> Arg {
    option(name).value_parser(PossibleValuesParser::new(choices))
}

fn positional(name: &'static str, label: &'static str) -> Arg {
    Arg::new(name).value_name(label)
}

fn required(name: &'static str, label: &'static str) -> Arg {
    positional(name, label).required(true)
}

fn id() -> Arg {
    required("id", "ID")
}

fn email() -> Arg {
    required("email", "EMAIL")
}

fn tenant() -> Arg {
    option("tenant").required(true)
}

fn services() -> Arg {
    positional("services", "SERVICES")
        .num_args(0..)
        .action(ArgAction::Append)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;

    use clap::Command;
    use ix_trace_rs::trace;

    use super::command;

    pub(crate) fn leaf_routes(command: &Command, prefix: &str, paths: &mut BTreeSet<String>) {
        for child in command.get_subcommands() {
            let name = child.get_name();
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix} {name}")
            };
            if child.has_subcommands() {
                leaf_routes(child, &path, paths);
            } else {
                paths.insert(path);
            }
        }
    }

    #[trace("FR-047-AC-1", "FR-047-AC-2")]
    #[test]
    fn registry_matches_the_baseline_with_the_host_operations_added() {
        let fixture = include_str!("../../../tests/compatibility/argv.tsv");
        let expected = fixture
            .lines()
            .filter_map(|line| line.split_once('\t').map(|(path, _)| path))
            .filter(|path| !matches!(*path, "login" | "logout" | "whoami"))
            .chain([
                "config takeover",
                "completion",
                "doctor",
                "version",
                "marketplace add",
                "marketplace list",
                "marketplace remove",
                "marketplace search",
                "marketplace refresh",
                "marketplace index",
                "local auth kubeconfig rotate",
                "local catalog",
                "local cluster create",
                "local ephemeral cleanup",
                "local ephemeral run",
                "local release remove",
                "install",
                "link",
                "module new",
                "module package",
                "module test",
                "module validate",
                "modules authority",
                "modules grant",
                "modules lock",
                "modules pin",
                "modules repair",
                "modules revoke",
                "modules unpin",
                "rollback",
                "search",
                "secrets age import",
                "uninstall",
            ])
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut actual = BTreeSet::new();
        leaf_routes(&command(), "", &mut actual);
        assert_eq!(actual, expected);
    }
}

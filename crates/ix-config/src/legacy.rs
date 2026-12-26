// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Schemas registered by the shipped IX CLI and local runtime overrides (FR-075, FR-184).

use std::collections::BTreeMap;

use ix_trace_rs::implements;
use serde_json::Value;

use crate::schema::{http_prefix, is_domain};
use crate::{
    ConfigError, ConfigSnapshot, Environment, Field, FieldKind as Kind, Namespace, NamespaceId,
};

const TEXT: Kind = Kind::Text;
const STRINGS: Kind = Kind::Array(&TEXT, 0);
const NULLABLE_TEXT: Kind = Kind::Nullable(&TEXT);
const EMPTY_OBJECT: Option<&str> = Some("{}");
const NULL: Option<&str> = Some("null");

/// Core owns `config.yaml` and its non-secret CLI and login metadata.
pub static CORE: Namespace = Namespace::new(
    NamespaceId::builtin("core"),
    &[
        Field::new(
            "logLevel",
            Kind::Choice(&["debug", "info", "warn", "error"]),
            Some("\"info\""),
        )
        .with_env("IX_LOG_LEVEL"),
        Field::new(
            "secretsBackend",
            Kind::Choice(&["auto", "keyring", "age-file"]),
            Some("\"auto\""),
        )
        .with_env("IX_SECRETS_BACKEND"),
        Field::new(
            "auth",
            Kind::Object(
                &[
                    Field::new("serviceUrl", Kind::Url, Some("\"https://auth.ix\""))
                        .with_env("IX_AUTH_URL"),
                    Field::new("expiresAt", Kind::UtcDateTime, None),
                    Field::new(
                        "hosts",
                        Kind::Record(&Kind::Object(
                            &[
                                Field::new("expiresAt", Kind::Number, None).required(),
                                Field::new("audience", TEXT, None),
                                Field::new("scope", TEXT, None),
                                Field::new("host", TEXT, None),
                            ],
                            None,
                        )),
                        EMPTY_OBJECT,
                    ),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "telemetry",
            Kind::Object(
                &[Field::new("enabled", Kind::ExactBoolean, Some("false"))
                    .with_env("IX_TELEMETRY")],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "theme",
            Kind::Choice(&["auto", "light", "dark"]),
            Some("\"auto\""),
        )
        .with_env("IX_THEME"),
        Field::new(
            "updateCheck",
            Kind::Object(
                &[
                    Field::new("enabled", Kind::ExactBoolean, Some("true"))
                        .with_env("IX_UPDATE_CHECK"),
                    Field::new("intervalHours", Kind::Integer(1, Some(168)), Some("24"))
                        .with_env("IX_UPDATE_CHECK_INTERVAL_HOURS"),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
    ],
    None,
);

/// Update owns the Rust-only installation opt-in, outside the strict file that npm reads.
pub static UPDATE: Namespace = Namespace::new(
    NamespaceId::builtin("update"),
    &[
        Field::new("autoInstall", Kind::StrictBoolean, Some("false"))
            .with_env("IX_UPDATE_AUTO_INSTALL"),
    ],
    None,
);

/// Clusters owns the host ports of each named cluster, outside the strict file that npm reads.
pub static CLUSTERS: Namespace = Namespace::new(
    NamespaceId::builtin("clusters"),
    &[],
    Some(&Kind::Object(
        &[
            Field::new("httpPort", Kind::Port, None),
            Field::new("httpsPort", Kind::Port, None),
        ],
        None,
    )),
);

/// Local owns cluster, auth audience, ingress and tunnel intent settings.
pub static LOCAL: Namespace = Namespace::new(
    NamespaceId::builtin("local"),
    &[
        Field::new(
            "cluster",
            Kind::Object(
                &[
                    Field::new("defaultTags", STRINGS, Some(r#"["ix-core"]"#)),
                    Field::new("extraApps", STRINGS, Some("[]")),
                    Field::new("skipApps", STRINGS, Some("[]")),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "auth",
            Kind::Object(
                &[Field::new(
                    "clientAudienceAllowlist",
                    Kind::Record(&STRINGS),
                    Some(r#"{"filament-ui":["filament"],"ix-cli":["filament"]}"#),
                )],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "concurrency",
            Kind::Object(
                &[
                    Field::new("dockerPull", Kind::Integer(1, None), Some("3"))
                        .with_env("IX_POOL_DOCKER_PULL"),
                    Field::new("helmInstall", Kind::Integer(1, None), Some("5"))
                        .with_env("IX_POOL_HELM_INSTALL"),
                    Field::new("kubectlWatch", Kind::Integer(1, None), Some("10"))
                        .with_env("IX_POOL_KUBECTL_WATCH"),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "domain",
            Kind::Object(
                &[
                    Field::new(
                        "hosts",
                        Kind::Array(&Kind::Domain, 1),
                        Some(r#"["dev.ix"]"#),
                    ),
                    Field::new("enableExternal", Kind::ExactBoolean, Some("false")),
                    Field::new("external", NULLABLE_TEXT, NULL),
                    Field::new("publicBaseUrl", Kind::Nullable(&Kind::HttpPrefix), NULL),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
        Field::new(
            "tunnel",
            Kind::Object(
                &[
                    Field::new("autoStart", Kind::StrictBoolean, Some("false")),
                    Field::new("baseDomain", Kind::Domain, Some(r#""agent-ix.dev""#)),
                    Field::new("tunnelId", NULLABLE_TEXT, NULL),
                    Field::new(
                        "exposed",
                        Kind::Record(&Kind::Object(
                            &[Field::new("hostname", NULLABLE_TEXT, NULL)],
                            None,
                        )),
                        EMPTY_OBJECT,
                    ),
                ],
                None,
            ),
            EMPTY_OBJECT,
        ),
    ],
    None,
);

/// Local ingress settings after applying the deployment-specific legacy environment.
#[derive(Debug, Eq, PartialEq)]
pub struct LocalIngress {
    /// Ordered base domains. The first is canonical.
    pub hosts: Vec<String>,
    /// External routing is enabled when populated with a suffix.
    pub external_host_enabled: bool,
    /// Public suffix for external routing.
    pub external_base_domain: Option<String>,
    /// Canonical public URL used in user-facing links.
    pub public_base_url: Option<String>,
}

impl LocalIngress {
    /// Bind runtime ingress environment over a local namespace snapshot.
    ///
    /// # Errors
    /// Returns an error for another namespace or invalid runtime ingress inputs.
    #[implements("FR-075-AC-4")]
    pub fn resolve(snapshot: &ConfigSnapshot, env: &impl Environment) -> Result<Self, ConfigError> {
        if snapshot.namespace() != LOCAL.id() {
            return Err(ConfigError::InvalidDeclaration(
                "local ingress requires local settings",
            ));
        }
        let text = |name| {
            env.var(name)
                .map(|value| value.to_string_lossy().into_owned())
        };
        let mut hosts = snapshot
            .get("domain.hosts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if let Some(plural) = text("IX_INTERNAL_BASE_DOMAINS") {
            let overrides = plural
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if !overrides.is_empty() {
                hosts = overrides;
            }
        }
        if let Some(singular) = text("IX_INTERNAL_BASE_DOMAIN").filter(|value| !value.is_empty()) {
            hosts = vec![singular];
        }
        if hosts.is_empty() || !hosts.iter().all(|host| is_domain(host)) {
            return Err(ConfigError::field(
                &["domain", "hosts"],
                "expected one or more base domains",
            ));
        }
        let external_host_enabled = text("IX_ENABLE_EXTERNAL_HOST").map_or_else(
            || {
                snapshot
                    .get("domain.enableExternal")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            },
            |value| value.eq_ignore_ascii_case("true"),
        );
        let external_base_domain = text("IX_EXTERNAL_BASE_DOMAIN").or_else(|| {
            snapshot
                .get("domain.external")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        if external_host_enabled && external_base_domain.as_deref().is_none_or(str::is_empty) {
            return Err(ConfigError::field(
                &["domain", "external"],
                "external routing requires a base domain",
            ));
        }
        let public_base_url = match text("IX_PUBLIC_BASE_URL") {
            Some(value) => Some(value.trim().to_owned()).filter(|value| !value.is_empty()),
            None => snapshot
                .get("domain.publicBaseUrl")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        if public_base_url
            .as_deref()
            .is_some_and(|value| !http_prefix(value))
        {
            return Err(ConfigError::field(
                &["domain", "publicBaseUrl"],
                "expected an http:// or https:// URL",
            ));
        }
        Ok(Self {
            hosts,
            external_host_enabled,
            external_base_domain,
            public_base_url,
        })
    }

    /// Chart values that carry these settings, keyed by Helm value path.
    ///
    /// The first domain is canonical and the others keep their order. Tunnel domains have their
    /// own chart scope and never appear here.
    #[must_use]
    #[implements("FR-120-AC-1", "FR-120-AC-2")]
    pub fn chart_values(&self) -> BTreeMap<String, String> {
        let mut values = BTreeMap::new();
        if let Some((primary, extra)) = self.hosts.split_first() {
            values.insert("global.internalBaseDomain".to_owned(), primary.clone());
            for (index, host) in extra.iter().enumerate() {
                values.insert(format!("global.extraBaseDomains[{index}]"), host.clone());
            }
        }
        if self.external_host_enabled
            && let Some(domain) = &self.external_base_domain
        {
            values.insert("global.enableExternalHost".to_owned(), "true".to_owned());
            values.insert("global.externalBaseDomain".to_owned(), domain.clone());
        }
        if let Some(url) = &self.public_base_url {
            values.insert("global.publicBaseUrl".to_owned(), url.clone());
        }
        values
    }
}

/// Configured host ports of one cluster, each a number or `auto`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClusterPorts {
    /// Host port of HTTP, if the entry has one.
    pub http: Option<String>,
    /// Host port of HTTPS, if the entry has one.
    pub https: Option<String>,
}

impl ClusterPorts {
    /// Read the entry of one cluster and no other one.
    ///
    /// # Errors
    /// Returns an error for another namespace, and for a file that cannot be read or has an
    /// invalid value.
    #[implements("FR-184-AC-1", "FR-184-AC-2")]
    pub fn resolve(snapshot: ConfigSnapshot, cluster: &str) -> Result<Self, ConfigError> {
        if snapshot.namespace() != CLUSTERS.id() {
            return Err(ConfigError::InvalidDeclaration(
                "cluster ports require cluster settings",
            ));
        }
        // A cluster name can contain a dot, so it is one key and not a path.
        let port = |field: &str| {
            snapshot.value(cluster)?.get(field).map(|value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            })
        };
        let ports = Self {
            http: port("httpPort"),
            https: port("httpsPort"),
        };
        snapshot.into_error().map_or(Ok(ports), Err)
    }
}

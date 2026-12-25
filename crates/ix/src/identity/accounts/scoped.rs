// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The scoped provider: one short-lived tenant grant per operation (FR-151), admitted by
//! contract version (FR-152), over the Service proxy of the verified API.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiMethod, ApiRequest, CommandRequest, ErrorCode, Executor, KubernetesApi, Program,
};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AccountObservation, Authority, ClaimResult, Command, Exchange, InviteCondition, InviteResult,
    Link, Member, Membership, MembershipRow, Reply, ResetAdmission, ResetExpiry, Role, RotateToken,
    ScopedActor, ScopedOperation, TenantGrant, TenantId, Transport, uuid,
};
use crate::identity::principal::{self, exchange};
use crate::identity::{Code, Failure, kube};

const CONTRACT: &str = "ix-operator/1";
const AUTH_SERVICE: &str = "/api/v1/namespaces/auth/services/http:auth-service:80/proxy";
const IDENTITY: &str = "/api/v1/namespaces/auth/services/http:identity:80/proxy";
const TOKEN_REQUEST: &str = "/api/v1/namespaces/system/serviceaccounts/ix-cli-admin/token";
const EXCHANGE_AUDIENCE: &str = "agent-ix:operator-exchange";
const OPERATOR_AUDIENCE: &str = "identity:operator";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const MAX_GRANT_SECONDS: u64 = 300;
const VAULT_URL: &str = "http://filament-ui.dev.ix/login";
const VAULT_LIMIT: Duration = Duration::from_secs(30);
const FORM: &str = "application/x-www-form-urlencoded";

impl ScopedOperation {
    const fn scopes(self) -> &'static [&'static str] {
        const LOOKUP: &str = "identity:internal:users_lookup";
        match self {
            Self::Invite => &["identity:internal:user_invite"],
            Self::Create => &[LOOKUP, "identity:internal:user_invite"],
            Self::Revoke => &["identity:internal:user_uninvite"],
            Self::Reset => &["identity:internal:user_reset"],
            Self::List => &[LOOKUP, "identity:memberships:read"],
            Self::Add => &["identity:memberships:write"],
            Self::Promote | Self::Remove => &[LOOKUP, "identity:memberships:write"],
        }
    }
}

/// The exchanged token and what the grant reply allowed, for one invocation.
struct Session {
    token: SecretValue,
    tenant: TenantId,
    expires: Instant,
}

/// What a lost reply leaves behind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Read,
    Write,
}

#[derive(Clone, Copy)]
struct Call<'a> {
    method: ApiMethod,
    service: &'static str,
    path: &'a str,
    content_type: Option<&'a str>,
    body: &'a [u8],
    operator: Option<&'a str>,
}

impl<'a> Call<'a> {
    const fn identity(method: ApiMethod, path: &'a str, body: &'a [u8]) -> Self {
        Self {
            method,
            service: IDENTITY,
            path,
            content_type: None,
            body,
            operator: None,
        }
    }
}

pub(super) struct Scoped<'a, E> {
    client: &'a kube::Client<'a, E>,
    api: Option<Box<dyn KubernetesApi>>,
    actor: Option<ScopedActor>,
    session: Option<Session>,
}

#[derive(Deserialize)]
struct TokenRequestReply {
    status: TokenStatus,
}

#[derive(Deserialize)]
struct TokenStatus {
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeReply {
    access_token: String,
    issued_token_type: String,
    token_type: String,
    expires_in: u64,
    scope: String,
    tenant_id: String,
    contract: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantReply {
    contract: String,
    subject: String,
    tenant_id: String,
    tenant_status: String,
    scopes: Vec<String>,
    registration_mode: String,
    password_reset_mode: String,
    reset_expiry_hours: ExpiryRange,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpiryRange {
    minimum: u32,
    maximum: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractReply {
    contract: String,
}

#[derive(Serialize)]
struct Selector<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<&'a str>,
}

impl<'a> Selector<'a> {
    fn new(value: &'a str) -> Self {
        let email = value.contains('@');
        Self {
            email: email.then_some(value),
            username: (!email).then_some(value),
        }
    }
}

#[derive(Serialize)]
struct InviteBody<'a> {
    email: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<&'a str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    groups: &'a [String],
    tenant_id: &'a str,
    expires_in_hours: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    only_if_absent: bool,
}

#[derive(Serialize)]
struct AddBody<'a> {
    #[serde(flatten)]
    user: Selector<'a>,
    tenant_id: &'a str,
    role: &'static str,
    is_default: bool,
}

#[derive(Deserialize)]
struct InviteReply {
    #[serde(default)]
    invite_token: Option<String>,
    invite_url: String,
    expires_at: String,
    email_sent: bool,
}

#[derive(Deserialize)]
struct LookupReply {
    user_id: String,
    tenant_id: String,
    account_state: String,
}

#[derive(Deserialize)]
struct ClaimReply {
    user_id: String,
    tenant_id: String,
}

#[derive(Deserialize)]
struct ResetReply {
    reset_url: String,
    expires_at: String,
}

#[derive(Deserialize)]
struct MembershipList {
    memberships: Vec<MembershipEntry>,
}

#[derive(Deserialize)]
struct MembershipEntry {
    tenant_id: String,
    role: String,
    status: String,
    is_default: bool,
}

#[derive(Deserialize)]
struct PasswordReply {
    #[serde(default)]
    rotate_token: Option<String>,
}

fn encode(value: &impl Serialize) -> Result<Zeroizing<Vec<u8>>, Failure> {
    serde_json::to_vec(value)
        .map(Zeroizing::new)
        .map_err(|_| Failure::protocol())
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(bytes).map_err(|_| Failure::protocol())
}

fn form(fields: &[(&str, &str)]) -> Zeroizing<String> {
    let mut encoder = url::form_urlencoded::Serializer::new(String::new());
    encoder.extend_pairs(fields);
    Zeroizing::new(encoder.finish())
}

fn bearer_form(value: String) -> Result<SecretValue, Failure> {
    let value = SecretValue::new(value);
    let text = value.expose_secret();
    if text.is_empty()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
    {
        return Err(Failure::protocol());
    }
    Ok(value)
}

fn tenant(value: &str) -> Result<TenantId, Failure> {
    TenantId::parse(value).map_err(|_| Failure::protocol())
}

/// A rendered provider value holds no control bytes.
fn printable(value: &str) -> Result<&str, Failure> {
    if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_control) {
        Err(Failure::protocol())
    } else {
        Ok(value)
    }
}

fn link(url: String, expires_at: &str) -> Result<Link, Failure> {
    printable(&url)?;
    Ok(Link {
        url: SecretValue::new(url),
        expiry: expires_at.parse().map_err(|_| Failure::protocol())?,
    })
}

/// The stable error code of a refusal body. Its text is never rendered.
fn error_code(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    [
        "/error",
        "/code",
        "/detail/error",
        "/detail/code",
        "/detail",
    ]
    .iter()
    .find_map(|path| value.pointer(path)?.as_str())
    .map(str::to_owned)
}

#[implements("FR-101-AC-3", "FR-098-AC-2", "FR-100-AC-1", "FR-152-AC-4")]
fn refusal(status: u16, body: &[u8], effect: Effect) -> Failure {
    let known = match error_code(body).as_deref() {
        Some("user_not_found") => Some((Code::Missing, "No user matched in the granted tenant.")),
        Some("membership_exists") => Some((
            Code::Conflict,
            "A membership already exists for this user and tenant.",
        )),
        Some("membership_not_found") => Some((
            Code::Missing,
            "No membership exists for this user and tenant.",
        )),
        Some("tenant_not_found") => Some((Code::Missing, "The tenant is missing or inactive.")),
        Some("suspended_cannot_set_default") => Some((
            Code::Conflict,
            "A suspended membership cannot become the default.",
        )),
        Some("would_violate_default_invariant") => Some((
            Code::Conflict,
            "The change would leave the user without an active default membership.",
        )),
        Some("cross_tenant_admin_forbidden") => Some((
            Code::Denied,
            "The operator may not assign this role in this tenant.",
        )),
        Some("cannot_reset_admin_via_api" | "admin_target_forbidden") => Some((
            Code::Denied,
            "Administrator accounts change only through explicit recovery.",
        )),
        Some("account_exists" | "account_claimed" | "user_exists") => {
            Some((Code::Conflict, "The account already exists."))
        }
        Some("invalid_groups") => Some((Code::Invalid, "An invite group is unknown.")),
        Some("registration_closed") => Some((Code::Policy, "Registration policy is closed.")),
        Some("password_reset_disabled") => Some((Code::Policy, "Password reset is disabled.")),
        Some("reset_expiry_unsupported") => {
            Some((Code::Policy, "The requested reset expiry is not supported."))
        }
        Some("password_policy") => Some((Code::Policy, "The password was refused by policy.")),
        Some("invite_expired" | "invite_used" | "invite_invalid") => {
            Some((Code::Denied, "The invitation is expired, used or invalid."))
        }
        _ => None,
    };
    let (code, message) = known.unwrap_or(match status {
        401 => (Code::Denied, "The provider rejected the credential."),
        403 => (Code::Denied, "The provider refused the operation."),
        404 => (Code::Missing, "The requested record was not found."),
        409 => (Code::Conflict, "The provider reported a conflict."),
        429 => (Code::Unavailable, "The provider is limiting requests."),
        500.. if effect == Effect::Write => (
            Code::Unresolved,
            "The change may or may not have been applied. Observe the account before retrying.",
        ),
        300..=399 => (Code::Protocol, "The provider answered with a redirect."),
        _ => (Code::Failed, "The provider did not complete the request."),
    });
    Failure::new(code, message)
}

/// Report the contract a provider named, without repeating unchecked text.
fn incompatible(service: &'static str, reported: Option<&str>) -> Failure {
    let reported = match reported {
        None => "no operator contract".to_owned(),
        Some(value)
            if value.len() <= 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"./_-".contains(&byte)) =>
        {
            format!("contract {value}")
        }
        Some(_) => "an unreadable contract".to_owned(),
    };
    Failure::described(
        Code::Unavailable,
        format!(
            "The installed {service} release is incompatible: it reported {reported}, not {CONTRACT}. Upgrade the auth release."
        ),
    )
}

fn reported_contract(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("contract")?
        .as_str()
        .map(str::to_owned)
}

impl<'a, E: Executor> Scoped<'a, E> {
    pub(super) const fn new(client: &'a kube::Client<'a, E>) -> Self {
        Self {
            client,
            api: None,
            actor: None,
            session: None,
        }
    }

    fn now(&self) -> Instant {
        self.client.executor().now()
    }

    fn live_session(&self) -> Result<Option<&Session>, Failure> {
        match &self.session {
            Some(session) if self.now() >= session.expires => Err(Failure::new(
                Code::Denied,
                "The scoped token expired before the next request. No further request was sent.",
            )),
            session => Ok(session.as_ref()),
        }
    }

    /// Send once. A lost reply to a write leaves its outcome unknown.
    fn send(&self, call: Call<'_>, effect: Effect) -> Result<principal::Reply, Failure> {
        self.client.executor().check_cancelled()?;
        let api = self.api.as_deref().ok_or_else(Failure::missing_provider)?;
        let path = format!("{}{}", call.service, call.path);
        exchange(
            api,
            ApiRequest {
                method: call.method,
                path: &path,
                accept: None,
                content_type: call.content_type,
                body: call.body,
            },
            call.operator,
        )
        .ok_or_else(|| {
            if effect == Effect::Write {
                Failure::new(
                    Code::Unresolved,
                    "The change may or may not have been applied. Observe the account before retrying.",
                )
            } else {
                Failure::new(Code::Unavailable, "The provider did not answer the request.")
            }
        })
    }

    /// Send one identity request with the scoped token in the operator header.
    fn operator(
        &self,
        method: ApiMethod,
        path: &str,
        body: &[u8],
        effect: Effect,
    ) -> Result<principal::Reply, Failure> {
        let session = self.live_session()?.ok_or_else(Failure::missing_provider)?;
        self.send(
            Call {
                operator: Some(session.token.expose_secret()),
                ..Call::identity(method, path, body)
            },
            effect,
        )
    }

    fn accepted(reply: principal::Reply, effect: Effect) -> Result<Zeroizing<Vec<u8>>, Failure> {
        if matches!(reply.status, 200 | 201 | 204) {
            Ok(reply.body)
        } else {
            Err(refusal(reply.status, &reply.body, effect))
        }
    }

    fn subject_token(&self) -> Result<SecretValue, Failure> {
        self.client.executor().check_cancelled()?;
        let api = self.api.as_deref().ok_or_else(Failure::missing_provider)?;
        let body = encode(&serde_json::json!({
            "apiVersion": "authentication.k8s.io/v1",
            "kind": "TokenRequest",
            "spec": {"audiences": [EXCHANGE_AUDIENCE], "expirationSeconds": 600},
        }))?;
        let reply = exchange(
            api,
            ApiRequest {
                method: ApiMethod::Post,
                path: TOKEN_REQUEST,
                accept: None,
                content_type: None,
                body: &body,
            },
            None,
        )
        .ok_or_else(|| {
            Failure::new(
                Code::Unavailable,
                "The Kubernetes TokenRequest did not answer.",
            )
        })?;
        match reply.status {
            200 | 201 => bearer_form(decode::<TokenRequestReply>(&reply.body)?.status.token),
            401 | 403 => Err(Failure::new(
                Code::Denied,
                "Kubernetes denied the operator TokenRequest.",
            )),
            404 => Err(Failure::new(
                Code::Missing,
                "The operator ServiceAccount is missing.",
            )),
            _ => Err(Failure::new(
                Code::Protocol,
                "The Kubernetes TokenRequest returned an invalid result.",
            )),
        }
    }

    /// Obtain one token for exactly this operation's scopes and one tenant.
    #[implements("FR-151-AC-1", "FR-151-AC-2", "FR-151-AC-3", "FR-151-AC-4")]
    fn grant_token(
        &self,
        operation: ScopedOperation,
        named: Option<&TenantId>,
    ) -> Result<Session, Failure> {
        let subject = self.subject_token()?;
        let scopes = operation.scopes();
        let scope = scopes.join(" ");
        let mut fields = vec![
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            ),
            ("subject_token", subject.expose_secret()),
            ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
            ("audience", OPERATOR_AUDIENCE),
            ("scope", scope.as_str()),
        ];
        if let Some(named) = named {
            fields.push(("tenant_id", named.0.as_str()));
        }
        let body = form(&fields);
        let issued = self.now();
        let reply = self.send(
            Call {
                method: ApiMethod::Post,
                service: AUTH_SERVICE,
                path: "/api/v1/token/operator",
                content_type: Some(FORM),
                body: body.as_bytes(),
                operator: None,
            },
            Effect::Read,
        )?;
        if reply.status != 200 {
            return Err(match (reply.status, error_code(&reply.body).as_deref()) {
                (404, _) => incompatible("auth-service", None),
                (_, Some("tenant_required")) => Failure::new(
                    Code::Policy,
                    "No active primary tenant is configured for the operator.",
                ),
                (_, Some("invalid_target")) => Failure::new(
                    Code::Denied,
                    "The operator may not administer the requested tenant or audience.",
                ),
                (_, Some("invalid_scope")) => Failure::new(
                    Code::Denied,
                    "The operator is not configured for the required scope.",
                ),
                (_, Some("access_denied")) | (401 | 403, _) => Failure::new(
                    Code::Denied,
                    "auth-service denied the operator token exchange.",
                ),
                (300..=399, _) => Failure::new(
                    Code::Protocol,
                    "auth-service answered the token exchange with a redirect.",
                ),
                _ => Failure::new(Code::Failed, "The operator token exchange failed."),
            });
        }
        let reply: ExchangeReply = decode(&reply.body)?;
        let token = bearer_form(reply.access_token)?;
        if reply.contract != CONTRACT {
            return Err(incompatible("auth-service", Some(&reply.contract)));
        }
        let granted: Vec<&str> = reply.scope.split_ascii_whitespace().collect();
        let tenant = tenant(&reply.tenant_id)?;
        if reply.issued_token_type != ACCESS_TOKEN_TYPE
            || reply.token_type != "Bearer"
            || reply.expires_in == 0
            || reply.expires_in > MAX_GRANT_SECONDS
            || granted.len() != scopes.len()
            || granted.iter().copied().collect::<BTreeSet<_>>()
                != scopes.iter().copied().collect::<BTreeSet<_>>()
            || named.is_some_and(|named| *named != tenant)
        {
            return Err(Failure::protocol());
        }
        Ok(Session {
            token,
            tenant,
            expires: issued + Duration::from_secs(reply.expires_in),
        })
    }

    /// Require identity to recognize the exact grant before any other request.
    #[implements("FR-152-AC-2", "FR-152-AC-3")]
    fn confirm_grant(&self, operation: ScopedOperation) -> Result<GrantReply, Failure> {
        let reply = self.operator(
            ApiMethod::Get,
            "/internal/operator/grant",
            &[],
            Effect::Read,
        )?;
        if reply.status == 404 {
            return Err(incompatible("identity", None));
        }
        let body = Self::accepted(reply, Effect::Read)?;
        let reported = reported_contract(&body);
        if reported.as_deref() != Some(CONTRACT) {
            return Err(incompatible("identity", reported.as_deref()));
        }
        let grant: GrantReply = decode(&body)?;
        let session = self.live_session()?.ok_or_else(Failure::missing_provider)?;
        let scopes = operation.scopes();
        if grant.contract != CONTRACT
            || grant.subject != principal::OPERATOR
            || tenant(&grant.tenant_id)? != session.tenant
            || grant.scopes.len() != scopes.len()
            || grant
                .scopes
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                != scopes.iter().copied().collect::<BTreeSet<_>>()
        {
            return Err(Failure::new(
                Code::Denied,
                "The identity provider does not recognize the exchanged grant.",
            ));
        }
        if grant.tenant_status != "active" {
            return Err(Failure::new(
                Code::Policy,
                "The granted tenant is not active.",
            ));
        }
        Ok(grant)
    }

    /// Routes that hold no scoped token check the contract before sending anything secret.
    #[implements("FR-152-AC-3", "FR-152-AC-7")]
    fn confirm_contract(&self) -> Result<(), Failure> {
        let reply = self.send(
            Call::identity(ApiMethod::Get, "/internal/operator/contract", &[]),
            Effect::Read,
        )?;
        if reply.status == 404 {
            return Err(incompatible("identity", None));
        }
        let body = Self::accepted(reply, Effect::Read)?;
        match decode::<ContractReply>(&body) {
            Ok(reply) if reply.contract == CONTRACT => Ok(()),
            _ => Err(incompatible(
                "identity",
                reported_contract(&body).as_deref(),
            )),
        }
    }

    #[implements("FR-152-AC-4", "FR-098-AC-2", "FR-100-AC-1")]
    fn scoped_authority(
        &mut self,
        request: &Command,
        operation: ScopedOperation,
    ) -> Result<Authority, Failure> {
        self.session = Some(self.grant_token(operation, request.tenant())?);
        let reply = self.confirm_grant(operation)?;
        let actor = ScopedActor {
            cluster: self.client.context().server().to_owned(),
            subject: reply.subject.clone(),
        };
        let grant = TenantGrant {
            actor,
            operation,
            tenant: tenant(&reply.tenant_id)?,
        };
        match request {
            Command::Invite(_) | Command::Create(_) => match reply.registration_mode.as_str() {
                "invite_only" | "admin_approved" | "self_service" => Ok(Authority::Scoped(grant)),
                "closed" => Err(Failure::new(Code::Policy, "Registration policy is closed.")),
                _ => Err(Failure::protocol()),
            },
            Command::Reset { expiry, .. } => {
                match reply.password_reset_mode.as_str() {
                    "cli_only" | "email" => {}
                    "disabled" => {
                        return Err(Failure::new(Code::Policy, "Password reset is disabled."));
                    }
                    _ => return Err(Failure::protocol()),
                }
                let supported = &reply.reset_expiry_hours;
                if !(supported.minimum..=supported.maximum).contains(&u32::from(expiry.0)) {
                    return Err(Failure::new(
                        Code::Policy,
                        "The requested reset expiry is not supported.",
                    ));
                }
                Ok(Authority::Reset(ResetAdmission {
                    grant,
                    expiry: ResetExpiry(expiry.0),
                }))
            }
            _ => Ok(Authority::Scoped(grant)),
        }
    }

    /// Find one user. A user outside the granted tenant is a protocol error.
    fn lookup(&self, grant: &TenantGrant, selector: &str) -> Result<Option<LookupReply>, Failure> {
        let body = encode(&Selector::new(selector))?;
        let reply = self.operator(
            ApiMethod::Post,
            "/internal/users/lookup",
            &body,
            Effect::Read,
        )?;
        if reply.status == 404 && error_code(&reply.body).as_deref() == Some("user_not_found") {
            return Ok(None);
        }
        let found: LookupReply = decode(&Self::accepted(reply, Effect::Read)?)?;
        if !uuid(&found.user_id) || grant.tenant != tenant(&found.tenant_id)? {
            return Err(Failure::protocol());
        }
        Ok(Some(found))
    }

    /// The acceptance reply's session tokens are never decoded.
    #[implements("FR-152-AC-6", "FR-151-AC-6")]
    fn accept(&self, token: &SecretValue, password: &SecretValue) -> Result<Reply, Failure> {
        #[derive(Serialize)]
        struct Body<'a> {
            invite_token: &'a str,
            password: &'a str,
        }
        self.live_session()?;
        let body = encode(&Body {
            invite_token: token.expose_secret(),
            password: password.expose_secret(),
        })?;
        let reply = self.send(
            Call::identity(ApiMethod::Post, "/internal/users/accept-invite", &body),
            Effect::Write,
        )?;
        let claimed: ClaimReply = decode(&Self::accepted(reply, Effect::Write)?)?;
        if !uuid(&claimed.user_id) {
            return Err(Failure::protocol());
        }
        Ok(Reply::Claim(ClaimResult {
            user: claimed.user_id,
            tenant: tenant(&claimed.tenant_id)?,
        }))
    }

    fn password_grant(&self, email: &str, current: &SecretValue) -> Result<Reply, Failure> {
        let body = form(&[
            ("grant_type", "password"),
            ("username", email),
            ("password", current.expose_secret()),
        ]);
        let reply = self.send(
            Call {
                method: ApiMethod::Post,
                service: AUTH_SERVICE,
                path: "/api/v1/token",
                content_type: Some(FORM),
                body: body.as_bytes(),
                operator: None,
            },
            Effect::Read,
        )?;
        if reply.status == 401 {
            return Err(Failure::new(
                Code::Denied,
                "auth-service rejected the current password.",
            ));
        }
        let issued: PasswordReply = decode(&Self::accepted(reply, Effect::Read)?)?;
        match issued.rotate_token {
            Some(token) => Ok(Reply::RotateToken(RotateToken(bearer_form(token)?))),
            None => Ok(Reply::Done),
        }
    }

    fn membership(
        &self,
        tenant_id: &TenantId,
        member: Member<'_>,
        action: &Membership,
    ) -> Result<Reply, Failure> {
        let (method, path, body) = match (member, action) {
            (
                Member::Selector(selector),
                Membership::Add {
                    tenant,
                    role,
                    default,
                },
            ) => (
                ApiMethod::Post,
                "/internal/operator/memberships".to_owned(),
                encode(&AddBody {
                    user: Selector::new(selector),
                    tenant_id: &tenant.0,
                    role: match role {
                        Role::Member => "member",
                        Role::Admin => "admin",
                        Role::Owner => "owner",
                    },
                    is_default: *default,
                })?,
            ),
            (Member::User(user), Membership::List) => (
                ApiMethod::Get,
                format!("/internal/operator/users/{user}/memberships"),
                Zeroizing::new(Vec::new()),
            ),
            (Member::User(user), Membership::SetDefault(tenant)) => (
                ApiMethod::Patch,
                format!("/internal/operator/users/{user}/memberships/{}", tenant.0),
                encode(&serde_json::json!({"is_default": true}))?,
            ),
            (Member::User(user), Membership::Remove(tenant)) => (
                ApiMethod::Delete,
                format!("/internal/operator/users/{user}/memberships/{}", tenant.0),
                Zeroizing::new(Vec::new()),
            ),
            _ => return Err(Failure::protocol()),
        };
        let effect = if matches!(action, Membership::List) {
            Effect::Read
        } else {
            Effect::Write
        };
        let reply = self.operator(method, &path, &body, effect)?;
        let body = Self::accepted(reply, effect)?;
        if effect == Effect::Write {
            return Ok(Reply::Done);
        }
        let list: MembershipList = decode(&body)?;
        list.memberships
            .into_iter()
            .map(|entry| {
                let row = tenant(&entry.tenant_id)?;
                if row != *tenant_id {
                    return Ok(MembershipRow {
                        tenant: row,
                        label: String::new(),
                    });
                }
                Ok(MembershipRow {
                    label: format!(
                        "{} role={} status={} default={}",
                        row.0,
                        printable(&entry.role)?,
                        printable(&entry.status)?,
                        entry.is_default
                    ),
                    tenant: row,
                })
            })
            .collect::<Result<_, Failure>>()
            .map(Reply::Memberships)
    }

    /// Save through the local browser vault. A missing browser leaves the entry unsaved.
    fn save_vault(
        &self,
        name: &str,
        email: &str,
        password: &SecretValue,
    ) -> Result<Reply, Failure> {
        let args = [
            "auth",
            "save",
            name,
            "--url",
            VAULT_URL,
            "--username",
            email,
            "--password-stdin",
        ]
        .map(OsString::from);
        match self.client.executor().execute(CommandRequest {
            program: Program::Browser,
            args: &args,
            input: password.expose_secret().as_bytes(),
            docker_host: None,
            kubeconfig: None,
            timeout: VAULT_LIMIT,
        }) {
            Ok(result) if result.code == Some(0) => Ok(Reply::VaultSaved(true)),
            Err(error) if error.code() == ErrorCode::Provider => Ok(Reply::VaultSaved(false)),
            Err(error) if error.code() == ErrorCode::Interrupted => Err(error.into()),
            _ => Err(Failure::new(Code::Failed, "The vault save failed.")),
        }
    }
}

impl<E: Executor> Transport for Scoped<'_, E> {
    fn actor(&self) -> Option<&ScopedActor> {
        self.actor.as_ref()
    }

    #[implements("FR-150-AC-5", "FR-152-AC-3", "FR-095-AC-3")]
    fn admit(&mut self, request: &Command) -> Result<Authority, Failure> {
        if matches!(request, Command::TestEmail) {
            return Err(Failure::missing_provider());
        }
        let api = self.client.principals().selected()?;
        let subject = principal::require_operator(api.as_ref())?;
        self.api = Some(api);
        self.actor = Some(ScopedActor {
            cluster: self.client.context().server().to_owned(),
            subject,
        });
        match request.scoped_operation() {
            Some(operation) => self.scoped_authority(request, operation),
            None => {
                self.confirm_contract()?;
                Ok(if matches!(request, Command::Claim { .. }) {
                    Authority::Claim
                } else {
                    Authority::Rotate
                })
            }
        }
    }

    #[implements("FR-152-AC-1", "FR-152-AC-5")]
    fn exchange(&mut self, request: Exchange<'_>) -> Result<Reply, Failure> {
        match request {
            Exchange::Invite {
                grant,
                request,
                condition,
            } => {
                let body = encode(&InviteBody {
                    email: &request.email,
                    username: request.username.as_deref(),
                    display_name: request.display_name.as_deref(),
                    groups: &request.groups,
                    tenant_id: &grant.tenant.0,
                    expires_in_hours: request.expires_in_hours,
                    only_if_absent: condition == InviteCondition::AbsentAccount,
                })?;
                let reply = self.operator(
                    ApiMethod::Post,
                    "/internal/users/invite",
                    &body,
                    Effect::Write,
                )?;
                let issued: InviteReply = decode(&Self::accepted(reply, Effect::Write)?)?;
                let token = issued
                    .invite_token
                    .or_else(|| {
                        url::Url::parse(&issued.invite_url)
                            .ok()?
                            .query_pairs()
                            .find_map(|(key, value)| (key == "token").then(|| value.into_owned()))
                    })
                    .ok_or_else(Failure::protocol)?;
                Ok(Reply::Invite(InviteResult {
                    token: SecretValue::new(token),
                    result: link(issued.invite_url, &issued.expires_at)?,
                    email_sent: issued.email_sent,
                }))
            }
            Exchange::ObserveCreation { grant, email } => {
                let observed = match self.lookup(grant, email)? {
                    None => AccountObservation::Absent,
                    Some(found) if found.account_state == "pending" => AccountObservation::Pending,
                    Some(found) if found.account_state == "claimed" => {
                        AccountObservation::Claimed(ClaimResult {
                            user: found.user_id,
                            tenant: tenant(&found.tenant_id)?,
                        })
                    }
                    Some(_) => return Err(Failure::protocol()),
                };
                Ok(Reply::ObservedAccount(observed))
            }
            Exchange::Revoke { email } => {
                let body = encode(&serde_json::json!({"email": email}))?;
                let reply = self.operator(
                    ApiMethod::Post,
                    "/internal/users/uninvite",
                    &body,
                    Effect::Write,
                )?;
                Self::accepted(reply, Effect::Write)?;
                Ok(Reply::Done)
            }
            Exchange::Claim { token, password } => self.accept(token, password),
            Exchange::Reset { authority, email } => {
                let body = encode(&serde_json::json!({
                    "email_or_username": email,
                    "expires_in_hours": authority.expiry.0,
                }))?;
                let reply = self.operator(
                    ApiMethod::Post,
                    "/internal/users/reset",
                    &body,
                    Effect::Write,
                )?;
                let issued: ResetReply = decode(&Self::accepted(reply, Effect::Write)?)?;
                Ok(Reply::Reset(link(issued.reset_url, &issued.expires_at)?))
            }
            Exchange::PasswordGrant { email, current } => self.password_grant(email, current),
            Exchange::Rotate { bearer, next } => {
                let body = encode(&serde_json::json!({"new_password": next.expose_secret()}))?;
                let reply = self.send(
                    Call {
                        operator: Some(bearer.0.expose_secret()),
                        ..Call::identity(ApiMethod::Post, "/users/me/password", &body)
                    },
                    Effect::Write,
                )?;
                Self::accepted(reply, Effect::Write)?;
                Ok(Reply::Done)
            }
            Exchange::Lookup { grant, selector } => self
                .lookup(grant, selector)?
                .map(|found| Reply::User(found.user_id))
                .ok_or_else(|| {
                    Failure::new(Code::Missing, "No user matched in the granted tenant.")
                }),
            Exchange::Membership {
                grant,
                member,
                action,
            } => self.membership(&grant.tenant, member, action),
            Exchange::Vault {
                name,
                email,
                password,
            } => self.save_vault(name, email, password),
        }
    }
}

#[cfg(all(test, unix))]
#[path = "scoped_tests.rs"]
mod tests;

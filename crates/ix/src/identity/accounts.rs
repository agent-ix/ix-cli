// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped account workflows. A provider supplies tenant-bound capabilities.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::ArgMatches;
use ix_cluster::Executor;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use zeroize::Zeroizing;

use super::{Code, Failure, Report, kube, required, text};

mod scoped;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TenantId(String);

impl TenantId {
    fn parse(value: &str) -> Result<Self, Failure> {
        uuid(value)
            .then(|| Self(value.to_ascii_lowercase()))
            .ok_or_else(|| Failure::invalid("Tenant ID must be a UUID."))
    }
}

pub(super) fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

pub(super) fn label(value: &str) -> Result<String, Failure> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(Failure::invalid(
            "An identity identifier is empty, too long or contains a control character.",
        ));
    }
    Ok(value.to_owned())
}

pub(super) fn email(value: &str) -> Result<String, Failure> {
    if value.split_once('@').is_some_and(|(user, domain)| {
        !user.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && !value.chars().any(char::is_whitespace)
    }) {
        label(value)
    } else {
        Err(Failure::invalid("An email address is required."))
    }
}

fn account_selector(value: &str) -> Result<String, Failure> {
    if value.contains('@') {
        email(value)
    } else {
        label(value)
    }
}

#[derive(Clone, Copy)]
enum PasswordSource {
    Stdin,
    Generated { disclose: bool },
}

impl PasswordSource {
    fn selected(args: &ArgMatches, stdin: &str) -> Result<Self, Failure> {
        let disclosure = args.get_flag("show-generated");
        match (
            args.get_flag(stdin),
            args.get_flag("generate") || disclosure,
        ) {
            (true, false) => Ok(Self::Stdin),
            (false, true) => Ok(Self::Generated {
                disclose: disclosure,
            }),
            _ => Err(Failure::invalid(
                "Select exactly one supplied or generated password mode.",
            )),
        }
    }

    fn material(self, supplied: Option<&str>) -> Result<SecretValue, Failure> {
        match self {
            Self::Stdin => supplied
                .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                .map(SecretValue::new)
                .ok_or_else(|| Failure::invalid("Protected stdin did not provide a password.")),
            Self::Generated { .. } => {
                let mut bytes = Zeroizing::new([0_u8; 24]);
                getrandom::fill(&mut bytes[..]).map_err(|_| {
                    Failure::new(
                        Code::Unavailable,
                        "Secure password generation is unavailable.",
                    )
                })?;
                Ok(SecretValue::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
            }
        }
    }

    const fn disclose(self) -> bool {
        matches!(self, Self::Generated { disclose: true })
    }
}

struct Invite {
    email: String,
    username: Option<String>,
    display_name: Option<String>,
    groups: Vec<String>,
    expires_in_hours: u8,
}

#[derive(Clone, Copy)]
enum Role {
    Member,
    Admin,
    Owner,
}

impl Role {
    fn parse(value: Option<&str>) -> Result<Self, Failure> {
        match value {
            None | Some("member") => Ok(Self::Member),
            Some("admin") => Ok(Self::Admin),
            Some("owner") => Ok(Self::Owner),
            _ => Err(Failure::invalid(
                "Membership role must be member, admin or owner.",
            )),
        }
    }
}

enum Membership {
    List,
    Add {
        tenant: TenantId,
        role: Role,
        default: bool,
    },
    SetDefault(TenantId),
    Remove(TenantId),
}

impl Membership {
    fn tenant(&self) -> Option<&TenantId> {
        match self {
            Self::List => None,
            Self::Add { tenant, .. } | Self::SetDefault(tenant) | Self::Remove(tenant) => {
                Some(tenant)
            }
        }
    }
}

struct Create {
    invite: Invite,
    tenant: TenantId,
    source: PasswordSource,
    vault: Option<String>,
}

enum Command {
    Invite(Invite),
    Uninvite(String),
    Claim {
        token: SecretValue,
        source: PasswordSource,
    },
    Create(Create),
    Reset {
        email: String,
        expiry: ResetExpiry,
    },
    Rotate {
        email: String,
        source: PasswordSource,
    },
    Membership {
        selector: String,
        action: Membership,
    },
}

pub(super) struct Request(Command);

#[derive(Clone, Copy, PartialEq, Eq)]
struct ResetExpiry(u8);

fn happy_ttl(args: &ArgMatches, default: u8, max: u8) -> Result<u8, Failure> {
    args.get_one::<i64>("ttl").map_or(Ok(default), |value| {
        u8::try_from(*value)
            .ok()
            .filter(|value| (1..=max).contains(value))
            .ok_or_else(|| Failure::invalid("TTL is outside the supported hour range."))
    })
}

/// The comma-separated `--groups` of an invitation.
fn invite_groups(args: &ArgMatches) -> Result<Vec<String>, Failure> {
    let groups = text(args, "groups")
        .map(|groups| {
            groups
                .split(',')
                .map(|group| label(group.trim()))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    if groups.len() > 64 {
        return Err(Failure::invalid("Too many invite groups."));
    }
    Ok(groups)
}

impl Request {
    pub(super) fn parse(path: &[&str], args: &ArgMatches) -> Result<Self, Failure> {
        let target_email = || email(required(args, "email")?);
        let tenant = || TenantId::parse(required(args, "tenant")?);
        let invite = |email, groups, expires_in_hours| -> Result<Invite, Failure> {
            Ok(Invite {
                email,
                username: text(args, "username").map(label).transpose()?,
                display_name: text(args, "display-name").map(label).transpose()?,
                groups,
                expires_in_hours,
            })
        };
        Ok(Self(match path {
            ["invite"] => {
                let groups = invite_groups(args)?;
                Command::Invite(invite(target_email()?, groups, happy_ttl(args, 72, 168)?)?)
            }
            ["uninvite"] => Command::Uninvite(target_email()?),
            ["accept-invite"] => {
                let token = required(args, "token")?;
                if token.is_empty() || token.len() > 4096 || token.chars().any(char::is_whitespace)
                {
                    return Err(Failure::invalid(
                        "The invitation token has an invalid form.",
                    ));
                }
                Command::Claim {
                    token: SecretValue::new(token),
                    source: PasswordSource::selected(args, "password-stdin")?,
                }
            }
            ["create-user"] => {
                let email = target_email()?;
                let local = email
                    .split_once('@')
                    .map_or(email.as_str(), |(local, _)| local);
                let vault = if args.get_flag("no-save-vault") {
                    None
                } else {
                    Some(label(text(args, "vault-name").unwrap_or(local))?)
                };
                let mut invite = invite(email.clone(), Vec::new(), 72)?;
                if invite.username.is_none() {
                    invite.username = Some(local.to_owned());
                }
                Command::Create(Create {
                    invite,
                    tenant: tenant()?,
                    source: if args.get_flag("password-stdin") {
                        PasswordSource::Stdin
                    } else {
                        PasswordSource::Generated { disclose: false }
                    },
                    vault,
                })
            }
            ["reset-user"] => Command::Reset {
                email: target_email()?,
                expiry: ResetExpiry(happy_ttl(args, 1, 24)?),
            },
            ["rotate-password"] => {
                if !args.get_flag("current-password-stdin") {
                    return Err(Failure::invalid(
                        "Use --current-password-stdin for the current password.",
                    ));
                }
                Command::Rotate {
                    email: target_email()?,
                    source: PasswordSource::selected(args, "new-password-stdin")?,
                }
            }
            ["tenant", action] => Command::Membership {
                selector: account_selector(required(args, "email")?)?,
                action: match *action {
                    "list" => Membership::List,
                    "add" => Membership::Add {
                        tenant: tenant()?,
                        role: Role::parse(text(args, "role"))?,
                        default: args.get_flag("is-default"),
                    },
                    "set-default" => Membership::SetDefault(tenant()?),
                    "remove" => Membership::Remove(tenant()?),
                    _ => return Err(Failure::invalid("Unknown membership operation.")),
                },
            },
            _ => return Err(Failure::invalid("Unknown local identity operation.")),
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopedOperation {
    Invite,
    Revoke,
    Create,
    Reset,
    List,
    Add,
    Promote,
    Remove,
}

impl Command {
    const fn scoped_operation(&self) -> Option<ScopedOperation> {
        Some(match self {
            Self::Invite(_) => ScopedOperation::Invite,
            Self::Uninvite(_) => ScopedOperation::Revoke,
            Self::Create(_) => ScopedOperation::Create,
            Self::Reset { .. } => ScopedOperation::Reset,
            Self::Membership { action, .. } => match action {
                Membership::List => ScopedOperation::List,
                Membership::Add { .. } => ScopedOperation::Add,
                Membership::SetDefault(_) => ScopedOperation::Promote,
                Membership::Remove(_) => ScopedOperation::Remove,
            },
            Self::Claim { .. } | Self::Rotate { .. } => return None,
        })
    }

    /// The tenant that the command line names, when the route has that option.
    fn tenant(&self) -> Option<&TenantId> {
        match self {
            Self::Create(request) => Some(&request.tenant),
            Self::Membership { action, .. } => action.tenant(),
            _ => None,
        }
    }
}

#[derive(PartialEq, Eq)]
struct ScopedActor {
    cluster: String,
    subject: String,
}

struct TenantGrant {
    actor: ScopedActor,
    operation: ScopedOperation,
    tenant: TenantId,
}

struct ResetAdmission {
    grant: TenantGrant,
    expiry: ResetExpiry,
}

enum Authority {
    Scoped(TenantGrant),
    Reset(ResetAdmission),
    Claim,
    Rotate,
}

/// The installed source must certify this capability and enforce it
/// again at account lookup and mutation. No current production provider
/// has that contract.
trait Transport {
    /// The verified actor and target retained by the selected provider.
    fn actor(&self) -> Option<&ScopedActor>;
    fn admit(&mut self, request: &Command) -> Result<Authority, Failure>;
    fn exchange(&mut self, request: Exchange<'_>) -> Result<Reply, Failure>;
}

enum Exchange<'a> {
    Invite {
        grant: &'a TenantGrant,
        request: &'a Invite,
        condition: InviteCondition,
    },
    ObserveCreation {
        grant: &'a TenantGrant,
        email: &'a str,
    },
    Revoke {
        email: &'a str,
    },
    Claim {
        token: &'a SecretValue,
        password: &'a SecretValue,
    },
    Reset {
        authority: &'a ResetAdmission,
        email: &'a str,
    },
    PasswordGrant {
        email: &'a str,
        current: &'a SecretValue,
    },
    Rotate {
        bearer: &'a RotateToken,
        next: &'a SecretValue,
    },
    Lookup {
        grant: &'a TenantGrant,
        selector: &'a str,
    },
    Membership {
        grant: &'a TenantGrant,
        member: Member<'a>,
        action: &'a Membership,
    },
    Vault {
        name: &'a str,
        email: &'a str,
        password: &'a SecretValue,
    },
}

impl Exchange<'_> {
    fn effect(&self) -> super::events::ExchangeEffect {
        use super::events::ExchangeEffect;

        match self {
            Self::Invite { .. } => ExchangeEffect::Invitation,
            Self::ObserveCreation { .. } => ExchangeEffect::CreationReadback,
            Self::Revoke { .. } => ExchangeEffect::Revocation,
            Self::Claim { .. } => ExchangeEffect::Claim,
            Self::Reset { .. } => ExchangeEffect::Reset,
            Self::PasswordGrant { .. } => ExchangeEffect::PasswordGrant,
            Self::Rotate { .. } => ExchangeEffect::Rotation,
            Self::Lookup { .. } => ExchangeEffect::AccountLookup,
            Self::Membership { .. } => ExchangeEffect::Membership,
            Self::Vault { .. } => ExchangeEffect::Vault,
        }
    }
}

struct ObservedTransport<'a, 'sink, T> {
    transport: T,
    events: &'a mut super::events::Events<'sink>,
}

impl<T: Transport> Transport for ObservedTransport<'_, '_, T> {
    fn actor(&self) -> Option<&ScopedActor> {
        self.transport.actor()
    }

    fn admit(&mut self, request: &Command) -> Result<Authority, Failure> {
        self.transport.admit(request)
    }

    #[implements("FR-207-AC-4")]
    fn exchange(&mut self, request: Exchange<'_>) -> Result<Reply, Failure> {
        let effect = request.effect();
        let result = self.transport.exchange(request);
        self.events.exchange(effect, &result);
        result
    }
}

/// Add names a person who is not yet a member; every other change names a resolved ID.
#[derive(Clone, Copy)]
enum Member<'a> {
    Selector(&'a str),
    User(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InviteCondition {
    Explicit,
    AbsentAccount,
}

enum AccountObservation {
    Absent,
    Pending,
    Claimed(ClaimResult),
}

struct InviteResult {
    token: SecretValue,
    result: Link,
    email_sent: bool,
}

struct Link {
    url: SecretValue,
    expiry: jiff::Timestamp,
}

struct ClaimResult {
    user: String,
    tenant: TenantId,
}

struct MembershipRow {
    tenant: TenantId,
    label: String,
}

struct RotateToken(SecretValue);

enum Reply {
    Invite(InviteResult),
    ObservedAccount(AccountObservation),
    Claim(ClaimResult),
    Reset(Link),
    RotateToken(RotateToken),
    User(String),
    Memberships(Vec<MembershipRow>),
    VaultSaved(bool),
    Done,
}

#[implements(
    "FR-095-AC-2",
    "FR-098-AC-1",
    "FR-098-AC-2",
    "FR-098-AC-3",
    "FR-099-AC-1",
    "FR-100-AC-1",
    "FR-101-AC-2"
)]
fn run_with(
    request: Request,
    transport: &mut impl Transport,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<Report, Failure> {
    let grant = transport.admit(&request.0)?;
    let scoped = match &grant {
        Authority::Scoped(grant) => Some(grant),
        Authority::Reset(admission) => Some(&admission.grant),
        _ => None,
    };
    if let Some(scoped) = scoped
        && (transport.actor() != Some(&scoped.actor)
            || request.0.scoped_operation() != Some(scoped.operation))
    {
        return Err(Failure::new(
            Code::Denied,
            "Identity authority belongs to a different target, subject or operation.",
        ));
    }
    match (request.0, grant) {
        (Command::Invite(request), Authority::Scoped(grant)) => {
            let result = invite(transport, &grant, &request, InviteCondition::Explicit)?;
            let mut report = link_report("Invitation issued.", "Invite URL", &result.result);
            report.field("Email sent", if result.email_sent { "yes" } else { "no" });
            Ok(report)
        }
        (Command::Uninvite(email), Authority::Scoped(_)) => confirm(
            transport,
            Exchange::Revoke { email: &email },
            "Invitation revoked.",
        ),
        (Command::Claim { token, source }, Authority::Claim) => {
            let password = read_password(source, read)?;
            let result = claim(transport, &token, &password)?;
            let mut report = claim_report(&result);
            if source.disclose() {
                report.disclose = Some(password);
            }
            Ok(report)
        }
        (Command::Create(request), Authority::Scoped(grant)) if request.tenant == grant.tenant => {
            create(transport, &grant, request, read)
        }
        (Command::Reset { email, expiry }, Authority::Reset(authority))
            if expiry == authority.expiry =>
        {
            match transport.exchange(Exchange::Reset {
                authority: &authority,
                email: &email,
            })? {
                Reply::Reset(link) => Ok(link_report("Reset issued.", "Reset URL", &link)),
                _ => Err(Failure::protocol()),
            }
        }
        (Command::Rotate { email, source }, Authority::Rotate) => {
            rotate(transport, &email, source, read)
        }
        (Command::Membership { selector, action }, Authority::Scoped(grant))
            if action.tenant().is_none_or(|tenant| *tenant == grant.tenant) =>
        {
            membership(transport, &grant, &selector, &action)
        }
        _ => Err(Failure::new(
            Code::Denied,
            "The identity provider did not admit this operation under the required authority.",
        )),
    }
}

pub(super) fn run(
    request: Request,
    client: &kube::Client<'_, impl Executor>,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
    events: &mut super::events::Events<'_>,
) -> Result<Report, Failure> {
    let mut transport = ObservedTransport {
        transport: scoped::Scoped::new(client),
        events,
    };
    run_with(request, &mut transport, read)
}

fn read_password(
    source: PasswordSource,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<SecretValue, Failure> {
    match source {
        PasswordSource::Stdin => {
            let input = read()?;
            source.material(input.lines().next())
        }
        PasswordSource::Generated { .. } => source.material(None),
    }
}

fn invite(
    provider: &mut impl Transport,
    grant: &TenantGrant,
    request: &Invite,
    condition: InviteCondition,
) -> Result<InviteResult, Failure> {
    match provider.exchange(Exchange::Invite {
        grant,
        request,
        condition,
    })? {
        Reply::Invite(result) => Ok(result),
        _ => Err(Failure::protocol()),
    }
}

fn claim(
    provider: &mut impl Transport,
    token: &SecretValue,
    password: &SecretValue,
) -> Result<ClaimResult, Failure> {
    match provider.exchange(Exchange::Claim { token, password })? {
        Reply::Claim(result) if uuid(&result.user) => Ok(result),
        _ => Err(Failure::protocol()),
    }
}

fn claim_report(result: &ClaimResult) -> Report {
    let mut report = Report::new("User claimed.");
    report.field("User ID", &result.user);
    report.field("Tenant ID", &result.tenant.0);
    report
}

fn link_report(summary: &'static str, label: &'static str, link: &Link) -> Report {
    let mut report = Report::new(summary);
    report.field(label, link.url.expose_secret());
    report.field("Expires", link.expiry.to_string());
    report
}

#[implements("FR-043-AC-5", "FR-099-AC-2", "FR-099-AC-3", "FR-099-AC-4")]
fn create(
    provider: &mut impl Transport,
    grant: &TenantGrant,
    request: Create,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<Report, Failure> {
    let observation = provider.exchange(Exchange::ObserveCreation {
        grant,
        email: &request.invite.email,
    })?;
    match observation {
        Reply::ObservedAccount(AccountObservation::Absent) => {}
        Reply::ObservedAccount(AccountObservation::Pending) => {
            return Err(Failure::new(
                Code::Conflict,
                "An invitation is already pending. Use its authorized acceptance or revoke route.",
            ));
        }
        Reply::ObservedAccount(AccountObservation::Claimed(claimed))
            if claimed.tenant == request.tenant && uuid(&claimed.user) =>
        {
            let mut report = claim_report(&claimed);
            report.summary = "User already claimed.";
            report.field("Vault", "unchanged");
            return Ok(report);
        }
        Reply::ObservedAccount(AccountObservation::Claimed(_)) => {
            return Err(Failure::new(
                Code::Denied,
                "The observed account does not match the selected tenant.",
            ));
        }
        _ => return Err(Failure::protocol()),
    }
    let password = read_password(request.source, read)?;
    let invitation = invite(
        provider,
        grant,
        &request.invite,
        InviteCondition::AbsentAccount,
    )?;
    let claimed = match claim(provider, &invitation.token, &password) {
        Ok(claimed) if claimed.tenant == request.tenant => claimed,
        result => {
            let mut report = Report::new("Invitation issued. User creation is unresolved.");
            report.field("Account", request.invite.email);
            report.status = Some(if result.is_ok() {
                Failure::new(
                    Code::Conflict,
                    "The claim returned a different tenant. Verify the account before recovery.",
                )
            } else {
                Failure::new(
                    Code::Unresolved,
                    "Check whether the account was claimed. Use the authorized invite or revoke route for a pending account.",
                )
            });
            return Ok(report);
        }
    };
    let mut report = claim_report(&claimed);
    let vault = request
        .vault
        .as_deref()
        .map_or(Ok(Reply::VaultSaved(false)), |name| {
            provider.exchange(Exchange::Vault {
                name,
                email: &request.invite.email,
                password: &password,
            })
        });
    match vault {
        Ok(Reply::VaultSaved(true)) => report.field("Vault", "saved"),
        Ok(Reply::VaultSaved(false)) => report.field("Vault", "not saved"),
        _ => {
            report.field("Vault", "not saved");
            report.status = Some(Failure::new(
                Code::Failed,
                "The user was created, but the requested vault save failed.",
            ));
        }
    }
    Ok(report)
}

#[implements("FR-100-AC-2", "FR-100-AC-3")]
fn rotate(
    provider: &mut impl Transport,
    email: &str,
    source: PasswordSource,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<Report, Failure> {
    let input = read()?;
    let mut lines = input.lines();
    let current = PasswordSource::Stdin.material(lines.next())?;
    let next = source.material(lines.next())?;
    let Reply::RotateToken(bearer) = provider.exchange(Exchange::PasswordGrant {
        email,
        current: &current,
    })?
    else {
        return Err(Failure::new(
            Code::Policy,
            "Auth service did not issue the required rotation capability.",
        ));
    };
    let mut report = confirm(
        provider,
        Exchange::Rotate {
            bearer: &bearer,
            next: &next,
        },
        "Password rotated.",
    )?;
    if source.disclose() {
        report.disclose = Some(next);
    }
    Ok(report)
}

#[implements("FR-101-AC-1", "FR-101-AC-2")]
fn membership(
    provider: &mut impl Transport,
    grant: &TenantGrant,
    selector: &str,
    action: &Membership,
) -> Result<Report, Failure> {
    let user;
    let member = if matches!(action, Membership::Add { .. }) {
        Member::Selector(selector)
    } else {
        let Reply::User(found) = provider.exchange(Exchange::Lookup { grant, selector })? else {
            return Err(Failure::protocol());
        };
        if !uuid(&found) {
            return Err(Failure::protocol());
        }
        user = found;
        Member::User(&user)
    };
    match provider.exchange(Exchange::Membership {
        grant,
        member,
        action,
    })? {
        Reply::Memberships(rows) if matches!(action, Membership::List) => {
            if rows.iter().any(|row| row.tenant != grant.tenant) {
                return Err(Failure::new(
                    Code::Denied,
                    "The membership result exceeded the authorized tenant.",
                ));
            }
            let mut report = Report::new("Memberships observed.");
            for row in rows {
                report.field("Membership", row.label);
            }
            Ok(report)
        }
        Reply::Done if !matches!(action, Membership::List) => {
            Ok(Report::new("Membership updated."))
        }
        _ => Err(Failure::protocol()),
    }
}

fn confirm(
    provider: &mut impl Transport,
    exchange: Exchange<'_>,
    summary: &'static str,
) -> Result<Report, Failure> {
    match provider.exchange(exchange)? {
        Reply::Done => Ok(Report::new(summary)),
        _ => Err(Failure::protocol()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use ix_trace_rs::trace;

    use super::*;

    const OWN: &str = "72c658aa-34a4-4d76-925a-dbe31d72c0ad";
    const OTHER: &str = "ab59dc9c-e055-431e-ae34-7a2023b37895";
    const USER: &str = "d55b9574-9bd5-4d8a-98fb-25706ded5d1c";
    const SENTINEL: &str = "fixture-invitation-secret";

    struct Recorded {
        grant: Option<Authority>,
        actor: ScopedActor,
        replies: VecDeque<Result<Reply, Failure>>,
        actions: Vec<Observation>,
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Observation {
        Invite {
            tenant_id: String,
            expires_in_hours: u8,
            name: Option<String>,
            groups: Vec<String>,
            condition: InviteCondition,
        },
        ObserveCreation,
        Revoke(String),
        Claim,
        Reset {
            tenant_id: String,
            expires_in_hours: u8,
        },
        PasswordGrant,
        Rotate,
        Lookup(String),
        Membership(String),
        Add(String),
        Vault,
    }

    impl Recorded {
        fn new(
            grant: Authority,
            replies: impl IntoIterator<Item = Result<Reply, Failure>>,
        ) -> Self {
            Self {
                grant: Some(grant),
                actor: actor(),
                replies: replies.into_iter().collect(),
                actions: Vec::new(),
            }
        }
    }

    impl Transport for Recorded {
        fn actor(&self) -> Option<&ScopedActor> {
            Some(&self.actor)
        }

        fn admit(&mut self, request: &Command) -> Result<Authority, Failure> {
            let grant = self.grant.take().ok_or_else(Failure::missing_provider)?;
            if let Authority::Scoped(mut grant) = grant {
                grant.operation = request.scoped_operation().ok_or_else(Failure::protocol)?;
                return Ok(Authority::Scoped(grant));
            }
            Ok(grant)
        }

        fn exchange(&mut self, request: Exchange<'_>) -> Result<Reply, Failure> {
            self.actions.push(match request {
                Exchange::Invite {
                    grant,
                    request,
                    condition,
                } => {
                    assert!(request.email.ends_with("@example.test"));
                    assert_eq!(request.display_name.as_deref(), Some("Fixture User"));
                    Observation::Invite {
                        tenant_id: grant.tenant.0.clone(),
                        expires_in_hours: request.expires_in_hours,
                        name: request.username.clone(),
                        groups: request.groups.clone(),
                        condition,
                    }
                }
                Exchange::ObserveCreation { grant, email } => {
                    assert_eq!(grant.tenant.0, OWN);
                    assert_eq!(email, "user@example.test");
                    Observation::ObserveCreation
                }
                Exchange::Revoke { email } => Observation::Revoke(email.into()),
                Exchange::Claim { token, password } => {
                    assert_eq!(token.expose_secret(), SENTINEL);
                    assert!(password.expose_secret().chars().next().is_some());
                    Observation::Claim
                }
                Exchange::Reset { authority, email } => {
                    assert_eq!(email, "user@example.test");
                    Observation::Reset {
                        tenant_id: authority.grant.tenant.0.clone(),
                        expires_in_hours: authority.expiry.0,
                    }
                }
                Exchange::PasswordGrant { email, current } => {
                    assert_eq!(email, "user@example.test");
                    assert_eq!(current.expose_secret(), "current password");
                    Observation::PasswordGrant
                }
                Exchange::Rotate { bearer, next } => {
                    assert_eq!(bearer.0.expose_secret(), "rotation-token");
                    assert_eq!(next.expose_secret(), "new password");
                    Observation::Rotate
                }
                Exchange::Lookup { grant, selector } => {
                    assert_eq!(grant.tenant.0, OWN);
                    Observation::Lookup(selector.into())
                }
                Exchange::Membership {
                    grant,
                    member,
                    action,
                } => {
                    assert_eq!(grant.tenant.0, OWN);
                    if let Membership::Add { role, default, .. } = action {
                        assert!(matches!(role, Role::Member));
                        assert!(!default);
                    }
                    match member {
                        Member::User(user) => Observation::Membership(user.into()),
                        Member::Selector(selector) => Observation::Add(selector.into()),
                    }
                }
                Exchange::Vault {
                    name,
                    email,
                    password,
                } => {
                    assert_eq!(name, "paper");
                    assert_eq!(email, "user@example.test");
                    assert!(password.expose_secret().len() >= 20);
                    Observation::Vault
                }
            });
            self.replies.pop_front().ok_or_else(Failure::protocol)?
        }
    }

    fn scope() -> Authority {
        Authority::Scoped(TenantGrant {
            actor: actor(),
            operation: ScopedOperation::Invite,
            tenant: TenantId(OWN.into()),
        })
    }

    fn actor() -> ScopedActor {
        ScopedActor {
            cluster: "fixture-cluster".into(),
            subject: USER.into(),
        }
    }

    fn invite() -> Invite {
        Invite {
            email: "user@example.test".into(),
            username: Some("fixture".into()),
            display_name: Some("Fixture User".into()),
            groups: vec!["readers".into()],
            expires_in_hours: 12,
        }
    }

    fn link() -> Result<Link, Box<dyn std::error::Error>> {
        Ok(Link {
            url: SecretValue::new("https://identity.example.test/invite?token=fixture"),
            expiry: "2034-01-01T12:00:00Z".parse()?,
        })
    }

    fn invitation() -> Result<Reply, Box<dyn std::error::Error>> {
        Ok(Reply::Invite(InviteResult {
            token: SecretValue::new(SENTINEL),
            result: link()?,
            email_sent: false,
        }))
    }

    #[test]
    #[trace("FR-098-AC-1", "FR-098-AC-2", "FR-098-AC-3", "FR-055-AC-2")]
    fn invite_uses_typed_grant_and_exact_nondefault_expiry()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = Recorded::new(scope(), [Ok(invitation()?)]);
        let report = run_with(Request(Command::Invite(invite())), &mut fixture, || {
            Err(Failure::protocol())
        })?;
        assert_eq!(
            fixture.actions,
            [Observation::Invite {
                tenant_id: OWN.into(),
                expires_in_hours: 12,
                name: Some("fixture".into()),
                groups: vec!["readers".into()],
                condition: InviteCondition::Explicit,
            }]
        );
        assert!(report.fields.iter().any(|(name, _)| *name == "Invite URL"));
        fixture.grant = Some(scope());
        fixture.replies.push_back(Ok(Reply::Done));
        run_with(
            Request(Command::Uninvite("user@example.test".into())),
            &mut fixture,
            || Err(Failure::protocol()),
        )?;
        assert_eq!(
            fixture.actions.last(),
            Some(&Observation::Revoke("user@example.test".into()))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-043-AC-5", "FR-099-AC-3", "FR-104-AC-1")]
    fn failed_claim_does_not_deliver_invitation_or_attempt_vault()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = Recorded::new(
            scope(),
            [
                Ok(Reply::ObservedAccount(AccountObservation::Absent)),
                Ok(invitation()?),
                Err(Failure::new(Code::Policy, "Rejected.")),
            ],
        );
        let report = run_with(
            Request(Command::Create(Create {
                invite: invite(),
                tenant: TenantId(OWN.into()),
                source: PasswordSource::Generated { disclose: false },
                vault: Some("paper".into()),
            })),
            &mut fixture,
            || Err(Failure::protocol()),
        )?;
        assert!(report.status.is_some());
        assert!(report.disclose.is_none());
        assert!(
            report
                .fields
                .iter()
                .all(|(_, value)| !value.contains(SENTINEL))
        );
        assert_eq!(fixture.actions.len(), 3);
        assert!(matches!(
            fixture.actions.get(1),
            Some(Observation::Invite {
                condition: InviteCondition::AbsentAccount,
                ..
            })
        ));
        assert_eq!(fixture.actions.last(), Some(&Observation::Claim));
        Ok(())
    }

    #[test]
    #[trace("FR-099-AC-2", "FR-101-AC-1", "FR-101-AC-2", "FR-095-AC-2")]
    fn cross_tenant_request_and_response_are_denied() {
        let mut fixture = Recorded::new(scope(), []);
        let result = run_with(
            Request(Command::Membership {
                selector: "user".into(),
                action: Membership::Add {
                    tenant: TenantId(OTHER.into()),
                    role: Role::Member,
                    default: false,
                },
            }),
            &mut fixture,
            || Err(Failure::protocol()),
        );
        assert_eq!(result.err().map(|error| error.code), Some(Code::Denied));
        assert_eq!(fixture.actions.len(), 0);
        let mut fixture = Recorded::new(
            scope(),
            [
                Ok(Reply::User(USER.into())),
                Ok(Reply::Memberships(vec![MembershipRow {
                    tenant: TenantId(OTHER.into()),
                    label: "private".into(),
                }])),
            ],
        );
        let result = run_with(
            Request(Command::Membership {
                selector: "user".into(),
                action: Membership::List,
            }),
            &mut fixture,
            || Err(Failure::protocol()),
        );
        assert_eq!(result.err().map(|error| error.code), Some(Code::Denied));
        assert_eq!(
            fixture.actions,
            [
                Observation::Lookup("user".into()),
                Observation::Membership(USER.into())
            ]
        );
    }

    #[test]
    #[trace("FR-101-AC-1")]
    fn add_names_the_user_in_one_request_without_a_lookup() -> Result<(), Box<dyn std::error::Error>>
    {
        for selector in ["user@example.test", "fixture-user"] {
            let mut fixture = Recorded::new(scope(), [Ok(Reply::Done)]);
            run_with(
                Request(Command::Membership {
                    selector: selector.into(),
                    action: Membership::Add {
                        tenant: TenantId(OWN.into()),
                        role: Role::Member,
                        default: false,
                    },
                }),
                &mut fixture,
                || Err(Failure::protocol()),
            )?;
            assert_eq!(fixture.actions, [Observation::Add(selector.into())]);
        }
        Ok(())
    }

    #[test]
    #[trace("FR-100-AC-1", "FR-100-AC-2", "FR-100-AC-3", "FR-055-AC-2")]
    fn reset_checks_admitted_expiry_and_rotation_uses_only_rotation_bearer()
    -> Result<(), Box<dyn std::error::Error>> {
        let reset = |expiry| {
            Authority::Reset(ResetAdmission {
                grant: TenantGrant {
                    actor: actor(),
                    operation: ScopedOperation::Reset,
                    tenant: TenantId(OWN.into()),
                },
                expiry,
            })
        };
        let request = |hours| {
            Request(Command::Reset {
                email: "user@example.test".into(),
                expiry: ResetExpiry(hours),
            })
        };
        let mut fixture = Recorded::new(reset(ResetExpiry(1)), []);
        let denied = run_with(request(5), &mut fixture, || Err(Failure::protocol()));
        assert_eq!(denied.err().map(|error| error.code), Some(Code::Denied));
        assert_eq!(fixture.actions.len(), 0);
        let mut fixture = Recorded::new(reset(ResetExpiry(5)), [Ok(Reply::Reset(link()?))]);
        run_with(request(5), &mut fixture, || Err(Failure::protocol()))?;
        assert_eq!(
            fixture.actions,
            [Observation::Reset {
                tenant_id: OWN.into(),
                expires_in_hours: 5
            }]
        );
        let mut fixture = Recorded::new(
            Authority::Rotate,
            [
                Ok(Reply::RotateToken(RotateToken(SecretValue::new(
                    "rotation-token",
                )))),
                Ok(Reply::Done),
            ],
        );
        run_with(
            Request(Command::Rotate {
                email: "user@example.test".into(),
                source: PasswordSource::Stdin,
            }),
            &mut fixture,
            || Ok(Zeroizing::new("current password\nnew password\n".into())),
        )?;
        assert_eq!(
            fixture.actions,
            [Observation::PasswordGrant, Observation::Rotate]
        );
        Ok(())
    }

    #[test]
    #[trace("FR-099-AC-1", "FR-099-AC-2", "FR-095-AC-3", "FR-055-AC-2")]
    fn explicit_grants_drive_claim_and_vault() -> Result<(), Box<dyn std::error::Error>> {
        let claimed = || {
            Reply::Claim(ClaimResult {
                user: USER.into(),
                tenant: TenantId(OWN.into()),
            })
        };
        let mut fixture = Recorded::new(Authority::Claim, [Ok(claimed())]);
        let report = run_with(
            Request(Command::Claim {
                token: SecretValue::new(SENTINEL),
                source: PasswordSource::Generated { disclose: true },
            }),
            &mut fixture,
            || Err(Failure::protocol()),
        )?;
        assert!(report.disclose.is_some());
        let mut fixture = Recorded::new(
            scope(),
            [
                Ok(Reply::ObservedAccount(AccountObservation::Absent)),
                Ok(invitation()?),
                Ok(claimed()),
                Ok(Reply::VaultSaved(true)),
            ],
        );
        let report = run_with(
            Request(Command::Create(Create {
                invite: invite(),
                tenant: TenantId(OWN.into()),
                source: PasswordSource::Generated { disclose: false },
                vault: Some("paper".into()),
            })),
            &mut fixture,
            || Err(Failure::protocol()),
        )?;
        assert_eq!(fixture.actions.last(), Some(&Observation::Vault));
        assert!(
            report
                .fields
                .iter()
                .any(|(name, value)| *name == "Vault" && value == "saved")
        );
        Ok(())
    }

    #[test]
    #[trace("FR-099-AC-3", "FR-099-AC-4")]
    fn retries_observe_pending_and_claimed_accounts_without_reissuing()
    -> Result<(), Box<dyn std::error::Error>> {
        let request = || {
            Request(Command::Create(Create {
                invite: invite(),
                tenant: TenantId(OWN.into()),
                source: PasswordSource::Generated { disclose: false },
                vault: Some("paper".into()),
            }))
        };
        let claim = || ClaimResult {
            user: USER.into(),
            tenant: TenantId(OWN.into()),
        };
        let lost_claim = Err(Failure::new(Code::Unresolved, "Claim outcome unknown."));
        let failed_vault = Err(Failure::new(
            Code::Failed,
            "The vault fixture refused storage.",
        ));
        let mut first = Recorded::new(
            scope(),
            [
                Ok(Reply::ObservedAccount(AccountObservation::Absent)),
                Ok(invitation()?),
                lost_claim,
            ],
        );
        let report = run_with(request(), &mut first, || Err(Failure::protocol()))?;
        assert_eq!(
            report.status.map(|error| error.code),
            Some(Code::Unresolved)
        );
        for observed in [
            AccountObservation::Pending,
            AccountObservation::Claimed(claim()),
        ] {
            let mut retry = Recorded::new(scope(), [Ok(Reply::ObservedAccount(observed))]);
            let _ = run_with(request(), &mut retry, || Err(Failure::protocol()));
            assert_eq!(retry.actions, [Observation::ObserveCreation]);
        }
        let mut first = Recorded::new(
            scope(),
            [
                Ok(Reply::ObservedAccount(AccountObservation::Absent)),
                Ok(invitation()?),
                Ok(Reply::Claim(claim())),
                failed_vault,
            ],
        );
        let report = run_with(request(), &mut first, || Err(Failure::protocol()))?;
        assert_eq!(report.status.map(|error| error.code), Some(Code::Failed));
        let mut retry = Recorded::new(
            scope(),
            [Ok(Reply::ObservedAccount(AccountObservation::Claimed(
                claim(),
            )))],
        );
        let report = run_with(request(), &mut retry, || Err(Failure::protocol()))?;
        assert_eq!(report.summary, "User already claimed.");
        assert_eq!(retry.actions, [Observation::ObserveCreation]);

        let mut raced = Recorded::new(
            scope(),
            [
                Ok(Reply::ObservedAccount(AccountObservation::Absent)),
                Err(Failure::new(
                    Code::Conflict,
                    "The account appeared before issuance.",
                )),
            ],
        );
        assert_eq!(
            run_with(request(), &mut raced, || Err(Failure::protocol()))
                .err()
                .map(|error| error.code),
            Some(Code::Conflict)
        );
        assert!(matches!(
            raced.actions.as_slice(),
            [
                Observation::ObserveCreation,
                Observation::Invite {
                    condition: InviteCondition::AbsentAccount,
                    ..
                }
            ]
        ));
        Ok(())
    }
}

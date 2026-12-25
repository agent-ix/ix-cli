// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bind the three module entrypoints to their arguments, streams and exit status.

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal as _, Write};
use std::process::ExitCode;

use clap::{Arg, ArgAction, ArgMatches, Command};
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::implements;
use ix_ui::{
    Completion, DiagnosticFields, FrameStatus, ListingRow, Record, Renderer, TerminalSession,
};
use jiff::{SignedDuration, Timestamp, Unit};

use crate::browser;
use crate::error::AuthError;
use crate::host::{Endpoint, ServiceHost};
use crate::session::{Cleared, Metadata, Sessions, TokenMetadata, UserConfig};
use crate::transport::{Http, SystemClock};

/// Exit status of a failed command, as in the npm entrypoint.
const FAILED: u8 = 1;

/// Runs `ix login` for this process.
#[must_use]
pub fn login() -> ExitCode {
    finish(&login_arguments(), run_login)
}

/// Runs `ix logout` for this process.
#[must_use]
pub fn logout() -> ExitCode {
    finish(&host_option(), run_logout)
}

/// Runs `ix whoami` for this process.
#[must_use]
pub fn whoami() -> ExitCode {
    finish(&host_option(), run_whoami)
}

pub(crate) fn login_arguments() -> Command {
    let flag = |name: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue);
    arguments().args([
        Arg::new("host").required(true),
        flag("no-browser"),
        flag("insecure"),
    ])
}

pub(crate) fn host_option() -> Command {
    arguments().arg(Arg::new("host").long("host"))
}

/// The host answers help from the module manifest.
fn arguments() -> Command {
    Command::new("ix")
        .disable_help_flag(true)
        .disable_version_flag(true)
}

type Diagnostics<'a> = TerminalSession<'a, io::Stderr>;

#[implements("FR-171-AC-7", "FR-172-AC-4")]
fn finish(
    definition: &Command,
    run: fn(&ArgMatches, &mut Diagnostics<'_>) -> Result<ExitCode, AuthError>,
) -> ExitCode {
    let mut stderr = io::stderr();
    let renderer = Renderer::process_stderr(&stderr);
    let mut diagnostics = TerminalSession::new(
        &mut stderr,
        renderer,
        DiagnosticsFormat::Human,
        io::stdin().is_terminal(),
    );
    let result = definition
        .clone()
        .try_get_matches_from(env::args_os())
        // Parser text repeats argument values.
        .map_err(|_| AuthError::Arguments)
        .and_then(|args| run(&args, &mut diagnostics));
    result.unwrap_or_else(|error| {
        // A closed stderr leaves only the status to report.
        let _ = report(&mut diagnostics, &error, None);
        match error {
            AuthError::Arguments => Outcome::Invalid.into(),
            _ => ExitCode::from(FAILED),
        }
    })
}

fn report(
    diagnostics: &mut Diagnostics<'_>,
    error: &AuthError,
    host: Option<&str>,
) -> io::Result<()> {
    diagnostics.diagnostic(Record::error(error.code(), &error.to_string()).with_fields(
        DiagnosticFields {
            subject: host,
            remedy: error.remedy(),
            ..DiagnosticFields::default()
        },
    ))
}

fn variable(name: &str) -> Option<OsString> {
    env::var_os(name)
}

fn user_config() -> Result<UserConfig, AuthError> {
    UserConfig::open(&env::current_dir()?, &variable)
}

fn host_argument(args: &ArgMatches) -> Result<Option<ServiceHost>, AuthError> {
    args.get_one::<String>("host")
        // Naming a stored session sends no request, so the HTTP policy does not apply.
        .map(|host| Endpoint::parse(host, true).map(|endpoint| endpoint.host().clone()))
        .transpose()
}

fn listing(title: &str, rows: &[ListingRow<'_>], completion: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let text = Renderer::process_stdout(&stdout).listing(
        title,
        FrameStatus::Passed,
        &[],
        rows,
        Some(Completion::Success(completion)),
    );
    let mut stdout = stdout.lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

#[implements("FR-171-AC-1", "FR-171-AC-6")]
fn run_login(args: &ArgMatches, _: &mut Diagnostics<'_>) -> Result<ExitCode, AuthError> {
    let host = args.get_one::<String>("host").ok_or(AuthError::Arguments)?;
    let endpoint = Endpoint::parse(host, args.get_flag("insecure"))?;
    let config = user_config()?;
    let credentials = config.credentials(&variable)?;
    let sessions = Sessions::new(config, credentials);
    let expiry = crate::login::login(
        &endpoint,
        &sessions,
        &Http::new(),
        &SystemClock::new(),
        |approval| {
            // The address stays on one line so that a terminal can open or copy it.
            let mut stderr = io::stderr().lock();
            writeln!(stderr, "Open {}", approval.page)?;
            writeln!(stderr, "Confirm the code {}", approval.code)?;
            stderr.flush()?;
            if !args.get_flag("no-browser") {
                browser::open(&approval.page, &variable);
            }
            Ok(())
        },
    )?;
    let host = endpoint.host().to_string();
    let expiry = describe(Some(expiry), Timestamp::now());
    listing(
        "ix login",
        &[ListingRow::Item(&host, Some(&expiry))],
        "Logged in.",
    )?;
    Ok(ExitCode::SUCCESS)
}

#[implements("FR-172-AC-4", "FR-172-AC-5", "FR-172-AC-9")]
fn run_logout(args: &ArgMatches, diagnostics: &mut Diagnostics<'_>) -> Result<ExitCode, AuthError> {
    let host = host_argument(args)?;
    let config = user_config()?;
    let credentials = config.credentials(&variable)?;
    let sessions = Sessions::new(config, credentials);
    let results = match &host {
        Some(host) => vec![(host.to_string(), sessions.clear_host(host))],
        None => sessions
            .records()?
            .iter()
            .map(|(slug, record)| (label(slug, record), sessions.clear(slug, record)))
            .collect(),
    };
    let mut cleared = Vec::new();
    let mut failed = false;
    for (host, result) in &results {
        match result {
            Ok(Cleared::Absent) => {}
            Ok(Cleared::Removed) => cleared.push(ListingRow::Item(host, None)),
            Ok(Cleared::TokensMissing) => {
                cleared.push(ListingRow::Item(host, None));
                diagnostics.diagnostic(
                    Record::warning(
                        "tokens_missing",
                        "The selected credential store held no token of this session. Another store may still hold one.",
                    )
                    .with_fields(DiagnosticFields {
                        subject: Some(host),
                        ..DiagnosticFields::default()
                    }),
                )?;
            }
            Err(error) => {
                failed = true;
                report(diagnostics, error, Some(host))?;
            }
        }
    }
    if !cleared.is_empty() {
        listing("ix logout", &cleared, "Logged out.")?;
    } else if !failed {
        listing("ix logout", &[], "Not logged in. Nothing to do.")?;
    }
    Ok(if failed {
        ExitCode::from(FAILED)
    } else {
        ExitCode::SUCCESS
    })
}

#[implements("FR-172-AC-1", "FR-172-AC-2")]
fn run_whoami(args: &ArgMatches, _: &mut Diagnostics<'_>) -> Result<ExitCode, AuthError> {
    let host = host_argument(args)?;
    let mut records = user_config()?.records()?;
    if let Some(host) = &host {
        let slug = host.slug();
        records.retain(|key, record| *key == slug && record.is_of(host));
    }
    if records.is_empty() {
        let host = host.map_or_else(|| "<host>".to_owned(), |host| host.to_string());
        listing(
            "ix whoami",
            &[],
            &format!("Not logged in. Run `ix login {host}` to authenticate."),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let now = Timestamp::now();
    let rows: Vec<_> = records
        .iter()
        .map(|(slug, record)| {
            let audience = record
                .audience
                .as_ref()
                .map(|audience| format!("audience {audience}, "))
                .unwrap_or_default();
            let state = describe(record.expiry(), now);
            (label(slug, record), format!("{audience}{state}"))
        })
        .collect();
    let rows: Vec<_> = rows
        .iter()
        .map(|(host, detail)| ListingRow::Item(host, Some(detail)))
        .collect();
    listing("ix whoami", &rows, "Stored login sessions.")?;
    Ok(ExitCode::SUCCESS)
}

fn label(slug: &str, record: &TokenMetadata) -> String {
    record
        .host()
        .map_or_else(|| slug.to_owned(), |host| host.to_string())
}

pub(crate) fn describe(expiry: Option<Timestamp>, now: Timestamp) -> String {
    let Some(expiry) = expiry else {
        return "incomplete, not authenticated".to_owned();
    };
    let shown = expiry.round(Unit::Second).unwrap_or(expiry);
    if expiry.duration_since(now) > SignedDuration::ZERO {
        format!("expires {shown}")
    } else {
        format!("expired {shown}")
    }
}

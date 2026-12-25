// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pack, verify and roll back a private native release candidate (FR-180 through FR-182).
//!
//! This is an example target so that `ix` stays the only executable a Cargo install can
//! select (FR-140-AC-6). It publishes, tags, signs and uploads nothing.
#![cfg_attr(not(unix), allow(unused))]

#[cfg(unix)]
mod candidate;
#[cfg(unix)]
mod pack;
#[cfg(unix)]
mod restore;
#[cfg(unix)]
mod verify;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use std::path::PathBuf;

    use clap::{Arg, ArgMatches, Command, value_parser};

    fn path(name: &'static str) -> Arg {
        Arg::new(name)
            .long(name)
            .required(true)
            .value_name("PATH")
            .value_parser(value_parser!(PathBuf))
    }
    fn value(matches: &ArgMatches, name: &str) -> PathBuf {
        matches
            .get_one::<PathBuf>(name)
            .cloned()
            .unwrap_or_default()
    }

    let matches = Command::new("release-candidate")
        .subcommand_required(true)
        .subcommand(
            Command::new("pack")
                .about("Package one built ix as a native archive and an npm candidate")
                .args([path("binary"), path("previous"), path("out")])
                .arg(path("source").required(false).default_value("."))
                .arg(Arg::new("source-availability").long("source-availability")),
        )
        .subcommand(
            Command::new("verify")
                .about("Install a staged candidate into disposable prefixes and check it")
                .args([path("candidate"), path("previous"), path("modules")])
                .arg(path("source").required(false).default_value("."))
                .arg(path("legacy").required(false)),
        )
        .subcommand(
            Command::new("rollback")
                .about("Restore the supported previous binary over an installed candidate")
                .args([
                    path("candidate"),
                    path("install"),
                    path("previous"),
                    path("config-root"),
                ]),
        )
        .get_matches();

    let result = match matches.subcommand() {
        Some(("pack", args)) => pack::pack(&pack::Request {
            binary: value(args, "binary"),
            previous: value(args, "previous"),
            source: value(args, "source"),
            out: value(args, "out"),
            source_availability: args.get_one::<String>("source-availability").cloned(),
        }),
        Some(("verify", args)) => verify::verify(&verify::Request {
            candidate: value(args, "candidate"),
            previous: value(args, "previous"),
            modules: value(args, "modules"),
            source: value(args, "source"),
            legacy: args.get_one::<PathBuf>("legacy").cloned(),
        }),
        Some(("rollback", args)) => {
            candidate::Record::read(&value(args, "candidate")).and_then(|record| {
                restore::restore(
                    &record,
                    &restore::Request {
                        install: &value(args, "install"),
                        previous: &value(args, "previous"),
                        config_root: &value(args, "config-root"),
                    },
                    &|_| {},
                )
            })
        }
        _ => return std::process::ExitCode::FAILURE,
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(refusal) => {
            eprintln!("{}: {refusal}", refusal.code());
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("release candidates are supported on Linux and macOS");
    std::process::ExitCode::FAILURE
}

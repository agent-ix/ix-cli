// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command line of the candidate tool.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ix_dist::release::{self, Decision};
use ix_marketplace::NativeFetcher;

/// Package, stage and publish native ix candidates.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Copy the starter set from the official catalog, for the standard downloads
    Catalog {
        /// Existing empty directory for the index and its packages
        #[arg(long)]
        dir: PathBuf,
    },
    /// Archive a built binary with a record of its source
    Archive {
        #[arg(long, default_value = "target/release/ix")]
        binary: PathBuf,
        /// Existing directory for the archive and its record
        #[arg(long)]
        dir: PathBuf,
        /// Catalog to carry beside `ix`, which makes the standard download
        #[arg(long)]
        catalog: Option<PathBuf>,
    },
    /// Make the npm packages and the manifest from the archives in a directory
    Assemble {
        #[arg(long)]
        dir: PathBuf,
        /// Tag of the release that this candidate replaces
        #[arg(long)]
        previous: String,
        /// Link to the owner's recorded decision, which lets npm publish the packages
        #[arg(long)]
        approval: Option<Decision>,
    },
    /// Install this platform's binary into a staging root
    Install {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        root: PathBuf,
    },
    /// Activate an earlier revision of a staging root
    Rollback {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        revision: String,
    },
    /// Upload the packages of an approved candidate to npmjs under the dist-tag `next`
    Publish {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = "npm")]
        npm: PathBuf,
        /// Report what would be uploaded, and upload nothing
        #[arg(long)]
        check: bool,
    },
}

fn main() -> ExitCode {
    let repository = PathBuf::from(".");
    let result = match Cli::parse().command {
        Operation::Catalog { dir } => {
            ix_dist::bundled_catalog(&NativeFetcher::new(), &dir).map(|packages| {
                let lines = packages.iter();
                let lines = lines.map(|file| format!("{}  {}", file.sha256, file.file));
                lines.collect::<Vec<_>>().join("\n")
            })
        }
        Operation::Archive {
            binary,
            dir,
            catalog,
        } => ix_dist::archive(&repository, &binary, catalog.as_deref(), &dir)
            .map(|record| format!("{}  {}", record.archive.sha256, record.archive.file)),
        Operation::Assemble {
            dir,
            previous,
            approval,
        } => match approval {
            None => ix_dist::assemble(&repository, &dir, &previous),
            Some(decision) => ix_dist::assemble_approved(&repository, &dir, &previous, decision),
        }
        .map(|candidate| {
            let lines = candidate.npm.iter();
            let lines = lines.map(|file| format!("{}  {}", file.sha256, file.file));
            lines.collect::<Vec<_>>().join("\n")
        }),
        Operation::Install { dir, root } => ix_dist::install(&dir, &root)
            .map(|record| format!("Active: {} {}", record.version, record.revision)),
        Operation::Rollback { root, revision } => {
            ix_dist::rollback(&root, &revision).map(|()| format!("Active: {revision}"))
        }
        Operation::Publish { dir, npm, check } => if check {
            release::check(&dir, &npm)
        } else {
            release::publish(&dir, &npm)
        }
        .map(|packages| {
            let lines = packages.iter().map(|package| {
                let state = match (check, package.published) {
                    (true, true) => "On npmjs",
                    (true, false) => "To upload",
                    (false, _) => "Uploaded",
                };
                format!("{state}: {}@{}", package.name, package.version)
            });
            lines.collect::<Vec<_>>().join("\n")
        }),
    };
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

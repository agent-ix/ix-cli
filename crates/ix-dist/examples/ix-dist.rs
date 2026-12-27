// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command line of the candidate tool.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Package, stage and roll back native ix candidates. Nothing is uploaded.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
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
}

fn main() -> ExitCode {
    let repository = PathBuf::from(".");
    let result = match Cli::parse().command {
        Operation::Archive {
            binary,
            dir,
            catalog,
        } => ix_dist::archive(&repository, &binary, catalog.as_deref(), &dir)
            .map(|record| format!("{}  {}", record.archive.sha256, record.archive.file)),
        Operation::Assemble { dir, previous } => ix_dist::assemble(&repository, &dir, &previous)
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

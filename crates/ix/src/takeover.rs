// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The operator's takeover of the shared age store (FR-204).

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_secrets::{SecretsError, SecretsErrorCode, admitted_root};
use ix_trace_rs::implements;
use ix_ui::FrameStatus;

use crate::cluster::has_prompt;
use crate::config::{invocation_roots, print_listing};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::lifecycle::approve;
use crate::secrets::age_stores;

/// The choices for a store that Rust cannot protect where it is.
const UNSUPPORTED_STORE: &str = "Enter each value again with `ix secrets set`, which stores it in the operating-system keyring, set its environment variable, move the config root to a supported filesystem, or stay on the last TypeScript version with `npm install -g @agent-ix/ix@0.10.3`.";
const UNSAFE_ACCESS: &str = "Remove access by others to the reported path, including access control list entries, and repeat the command.";

/// Give the shared age store to this host, or return it to the npm `ix`.
#[implements("FR-204-AC-1", "FR-204-AC-6", "FR-204-AC-7")]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let root = admitted_root(invocation_roots(args)?.user());
    let stores = age_stores(root.clone());
    let refused = |error| refusal(error, &root);
    if args.get_flag("undo") {
        let summary = if stores.undo_takeover(&|| false).map_err(refused)? {
            "The npm ix writes this age store again. The Rust ix only reads it."
        } else {
            "No takeover is recorded. The npm ix writes this age store."
        };
        return report(output, &root, summary);
    }
    stores.check_takeover(&|| false).map_err(refused)?;
    if !args.get_flag("yes") {
        if !has_prompt(args) || !output.terminal.interactive() {
            return Err(HostError::InvalidInvocation(
                "A takeover requires a terminal or explicit --yes.",
            ));
        }
        let plan = format!(
            "The Rust ix will write the age store in {}. The npm ix writes the same files without a lock, so a later write from it can lose a credential. IX found no TypeScript ix on PATH. It cannot find one outside PATH, such as under another Node version or behind the shim of a version manager.",
            root.display()
        );
        if !approve(
            output,
            "age_takeover_plan",
            &plan,
            "Take over the age store? Confirm only if no npm ix is in use.",
        )? {
            return write_output(output.stdout, b"Cancelled. Nothing changed.\n");
        }
    }
    let summary = if stores.take_over(&|| false).map_err(refused)? {
        "The Rust ix now writes this age store. Undo with `ix config takeover --undo`."
    } else {
        "The Rust ix already writes this age store."
    };
    report(output, &root, summary)
}

fn report(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    root: &Path,
    summary: &str,
) -> Result<ExitCode, HostError> {
    let rows = [("Config root".to_owned(), root.display().to_string())];
    print_listing(
        output,
        "ix config takeover",
        FrameStatus::Passed,
        &rows,
        Some(summary),
    )
}

fn refusal(error: SecretsError, root: &Path) -> HostError {
    let remedy = match error.code() {
        SecretsErrorCode::AgeUnavailable => Some(UNSUPPORTED_STORE),
        SecretsErrorCode::PermissionsDenied => Some(UNSAFE_ACCESS),
        _ => None,
    };
    HostError::Secrets {
        error,
        store: Some(root.to_owned()),
        remedy,
    }
}

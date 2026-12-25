// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Adapt the built route registry to IX's shared help renderer.

use std::ffi::OsString;

use clap::{Arg, Command};
use ix_marketplace::execution::ModuleRegistry;
use ix_trace_rs::implements;
use ix_ui::{HelpPage, HelpSection, NamedEntry, Renderer};

use crate::diagnostics::HostError;

#[implements("FR-048-AC-5")]
pub(crate) fn requested(
    args: &[OsString],
    renderer: Renderer,
    modules: &ModuleRegistry<'_>,
) -> Result<String, HostError> {
    // Clap selects the requested command again using the same static registry.
    // Rendering its definitions avoids a second parser for help or native argv.
    let mut root = crate::routes::command();
    root.build();
    let mut decorated = decorate(crate::modules::extend(root, modules), renderer);
    match decorated.try_get_matches_from_mut(args) {
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp
                    | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand,
            ) =>
        {
            Ok(error.to_string())
        }
        Err(error) if error.kind() == clap::error::ErrorKind::InvalidSubcommand => {
            Err(HostError::UnknownCommand)
        }
        Err(error) => Err(HostError::invalid_invocation(error.kind())),
        Ok(_) => Ok(render(&mut decorated, renderer)),
    }
}

fn decorate(mut definition: Command, renderer: Renderer) -> Command {
    let output = render(&mut definition, renderer);
    definition
        .override_help(output)
        .mut_subcommands(|child| decorate(child, renderer))
}

#[implements("FR-048-AC-5")]
pub(crate) fn render(definition: &mut Command, renderer: Renderer) -> String {
    let usage = definition.render_usage().to_string();
    let usage = usage.strip_prefix("Usage: ").unwrap_or(&usage);
    let summary = definition
        .get_about()
        .map_or_else(String::new, ToString::to_string);
    let version = definition
        .get_long_version()
        .or_else(|| definition.get_version());
    let description = definition.get_long_about().map(ToString::to_string);
    let path = definition.get_bin_name().unwrap_or(definition.get_name());
    let labels = path.strip_prefix("ix ").unwrap_or(path);

    let args = definition.get_arguments().filter(|arg| !arg.is_hide_set());
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut global = Vec::new();
    for arg in args {
        let entry = argument_entry(arg);
        if arg.is_positional() {
            positional.push(entry);
        } else if arg.is_global_set() {
            global.push(entry);
        } else {
            flags.push(entry);
        }
    }
    let mut topics = Vec::new();
    let mut commands = Vec::new();
    for child in definition
        .get_subcommands()
        .filter(|child| !child.is_hide_set())
    {
        let name = child.get_name();
        let entry = (
            if path == "ix" {
                name.to_owned()
            } else {
                format!("{labels} {name}")
            },
            child
                .get_about()
                .map_or_else(String::new, ToString::to_string),
        );
        if child.has_subcommands() && name != "help" {
            topics.push(entry);
        } else {
            commands.push(entry);
        }
    }

    let positional = named(&positional);
    let flags = named(&flags);
    let global = named(&global);
    let topics = named(&topics);
    let commands = named(&commands);
    let mut sections = vec![
        HelpSection::Arguments(&positional),
        HelpSection::Flags(&flags),
        HelpSection::GlobalFlags(&global),
        HelpSection::Topics(&topics),
        HelpSection::Commands(&commands),
    ];
    if let Some(version) = version {
        sections.push(HelpSection::Version(version));
    }
    if let Some(description) = description.as_deref().filter(|text| *text != summary) {
        sections.push(HelpSection::Description(description));
    }
    renderer.help(HelpPage {
        summary: &summary,
        usage,
        sections: &sections,
    })
}

fn argument_entry(arg: &Arg) -> (String, String) {
    let spelling = if let Some(short) = arg.get_short().filter(|_| arg.get_long().is_some()) {
        format!("-{short}, {arg}")
    } else {
        arg.to_string()
    };
    (
        spelling,
        arg.get_long_help()
            .or_else(|| arg.get_help())
            .map_or_else(String::new, ToString::to_string),
    )
}

fn named(items: &[(String, String)]) -> Vec<NamedEntry<'_>> {
    items
        .iter()
        .map(|(name, description)| NamedEntry { name, description })
        .collect()
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! Terminal layout and interaction for IX commands and first-party tools.

#![forbid(unsafe_code)]

mod frame;
mod layout;
mod progress;
mod prompt;
mod report;
mod terminal;
mod theme;

pub use frame::{Completion, FrameStatus};
pub use ix_cli_kit::streams::{DiagnosticFields, Record, Severity};
pub use progress::{PhaseRow, PhaseSnapshot, PhaseState, ProgressLog, ProgressSession};
pub use prompt::{Choice, Key, Prompt, PromptAnswer, PromptKind};
pub use report::{Alignment, Column, HelpPage, HelpSection, ListingRow, NamedEntry, Table};
pub use terminal::LiveFrame;
pub use theme::{Background, Capabilities, Renderer, Theme};

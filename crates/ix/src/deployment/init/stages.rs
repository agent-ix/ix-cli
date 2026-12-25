// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bootstrap stages on the diagnostic stream (FR-067).

use std::cell::RefCell;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use ix_cli_kit::streams::Record;
use ix_cluster::{Error, ErrorCode, InitProgress, Phase, PhaseResult};
use ix_secrets::{SecretValue, SecretsError, SecretsErrorCode};
use ix_trace_rs::implements;
use ix_ui::{
    FrameStatus, PhaseRow, PhaseSnapshot, PhaseState, ProgressSession, Prompt, PromptAnswer,
    PromptKind, TerminalSession,
};

use super::Operator;
use crate::diagnostics::HostError;
use crate::secrets::prompt_error;

const TITLE: &str = "ix local init";

/// Name of a stage and the action that it performs.
const fn label(phase: Phase) -> (&'static str, &'static str) {
    match phase {
        Phase::Preflight => ("Prerequisites", "check"),
        Phase::Kind => ("kind cluster", "start"),
        Phase::CertManager => ("cert-manager", "install"),
        Phase::Issuers => ("Certificate issuers", "apply"),
        Phase::Ingress => ("ingress-nginx", "install"),
        Phase::Wildcard => ("Wildcard certificate", "apply"),
        Phase::IngressTls => ("Ingress TLS", "configure"),
        Phase::WaitCertificates => ("Issued certificates", "wait"),
        Phase::Access => ("Namespaces and access", "apply"),
        Phase::Dns => ("Node address", "read"),
        Phase::Releases => ("Default releases", "deploy"),
        Phase::Identity => ("Identity release", "deploy"),
        Phase::Administrator => ("Administrator", "seed"),
    }
}

/// Whether a stage starts after the infrastructure and may present its own progress.
const fn follows_infrastructure(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Releases | Phase::Identity | Phase::Administrator
    )
}

const fn state(result: PhaseResult) -> PhaseState {
    match result {
        PhaseResult::Running => PhaseState::Running,
        PhaseResult::Completed => PhaseState::Done,
        PhaseResult::Failed => PhaseState::Failed,
        PhaseResult::Skipped => PhaseState::Skipped,
        PhaseResult::Interrupted => PhaseState::Cancelled,
    }
}

struct Stage {
    phase: Phase,
    state: PhaseState,
    began: Instant,
    elapsed: Option<Duration>,
}

impl Stage {
    fn row(&self) -> PhaseRow<'static> {
        let (name, action) = label(self.phase);
        PhaseRow {
            service: name,
            name,
            phase: action,
            state: self.state,
            detail: None,
            elapsed: self
                .elapsed
                .or_else(|| (self.state == PhaseState::Running).then(|| self.began.elapsed())),
            ready: self.state == PhaseState::Done,
        }
    }
}

/// Live rows of the infrastructure stages, then one report for each later stage.
///
/// Deployments present their own releases through `nested`, so the infrastructure frame
/// ends before the first one starts.
pub(super) struct Stages<'t, 'n, 'm, 's, W: Write, N: Write> {
    session: Option<ProgressSession<'t, W>>,
    nested: &'n RefCell<&'m mut TerminalSession<'s, N>>,
    interactive: bool,
    stages: Vec<Stage>,
    began: Instant,
}

impl<'t, 'n, 'm, 's, W: Write, N: Write> Stages<'t, 'n, 'm, 's, W, N> {
    pub(super) fn new(
        session: ProgressSession<'t, W>,
        nested: &'n RefCell<&'m mut TerminalSession<'s, N>>,
        interactive: bool,
    ) -> Self {
        Self {
            session: Some(session),
            nested,
            interactive,
            stages: Vec::new(),
            began: Instant::now(),
        }
    }

    /// Record one transition and present it.
    #[implements("FR-067-AC-4")]
    pub(super) fn observe(&mut self, event: &InitProgress) {
        let state = state(event.result);
        let known = self
            .stages
            .iter()
            .position(|stage| stage.phase == event.phase);
        let stage = if let Some(stage) = known.and_then(|index| self.stages.get_mut(index)) {
            stage.state = state;
            stage.elapsed = Some(stage.began.elapsed());
            stage.row()
        } else {
            let stage = Stage {
                phase: event.phase,
                state,
                began: Instant::now(),
                elapsed: None,
            };
            let row = stage.row();
            self.stages.push(stage);
            row
        };
        if follows_infrastructure(event.phase) {
            self.close();
            self.report(event.phase, stage);
        } else {
            self.draw();
        }
    }

    /// End the infrastructure frame with its observed rows.
    pub(super) fn close(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let rows = self.infrastructure();
        let status = if rows.iter().all(|row| row.state == PhaseState::Done) {
            FrameStatus::Passed
        } else {
            FrameStatus::Failed
        };
        // The result stream and the exit status still report the outcome.
        let _ = session.finish(snapshot(&rows, status, self.began.elapsed()));
    }

    /// Present a stage that the infrastructure frame no longer covers.
    fn report(&self, phase: Phase, stage: PhaseRow<'_>) {
        let status = match stage.state {
            PhaseState::Failed | PhaseState::Cancelled => FrameStatus::Failed,
            PhaseState::Done => FrameStatus::Passed,
            _ => FrameStatus::Running,
        };
        // A person already sees the deployment's own frame.
        let covered = status == FrameStatus::Running
            || (status == FrameStatus::Passed && phase != Phase::Administrator);
        if self.interactive && covered {
            return;
        }
        let mut terminal = self.nested.borrow_mut();
        let _ = terminal
            .progress()
            .finish(snapshot(&[stage], status, self.began.elapsed()));
    }

    fn infrastructure(&self) -> Vec<PhaseRow<'static>> {
        self.stages
            .iter()
            .filter(|stage| !follows_infrastructure(stage.phase))
            .map(Stage::row)
            .collect()
    }

    fn draw(&mut self) {
        let rows = self.infrastructure();
        let elapsed = self.began.elapsed();
        if let Some(session) = &mut self.session {
            // Init goes on without its presentation when the stream is closed.
            let _ = session.update(snapshot(&rows, FrameStatus::Running, elapsed));
        }
    }

    fn prompt(&mut self, question: &str) -> io::Result<PromptAnswer> {
        let rows = self.infrastructure();
        let latest = snapshot(&rows, FrameStatus::Running, self.began.elapsed());
        let prompt = Prompt {
            message: question,
            hint: None,
            kind: PromptKind::Text { masked: true },
        };
        match &mut self.session {
            Some(session) => session.prompt(prompt, latest),
            None => Ok(PromptAnswer::Cancelled),
        }
    }
}

fn snapshot<'r>(
    rows: &'r [PhaseRow<'r>],
    status: FrameStatus,
    elapsed: Duration,
) -> PhaseSnapshot<'r> {
    PhaseSnapshot {
        title: TITLE,
        status,
        preflight: &[],
        rows,
        elapsed,
        completion: None,
    }
}

impl<W: Write, N: Write> Operator for RefCell<Stages<'_, '_, '_, '_, W, N>> {
    #[implements("FR-054-AC-6")]
    fn ask(&self, question: &str) -> Result<Option<SecretValue>, HostError> {
        let mut stages = self.borrow_mut();
        if !stages.interactive {
            return Ok(None);
        }
        let answer = stages
            .prompt(question)
            .map_err(|error| prompt_error(error.kind()))?;
        let PromptAnswer::Masked(value) = answer else {
            return Err(SecretsError::from(SecretsErrorCode::Interrupted).into());
        };
        let value = value
            .into_string()
            .map_err(|error| prompt_error(error.kind()))?;
        Ok(Some(SecretValue::new(value)))
    }

    fn warn(&self, record: Record<'_>) -> Result<(), HostError> {
        let mut stages = self.borrow_mut();
        let Some(session) = &mut stages.session else {
            return Err(Error::new(
                ErrorCode::Failed,
                "The warning came after the infrastructure stages.",
            )
            .into());
        };
        session.diagnostic(record).map_err(HostError::OutputWrite)?;
        stages.draw();
        Ok(())
    }
}

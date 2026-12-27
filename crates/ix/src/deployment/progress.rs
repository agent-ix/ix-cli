// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Rows of a running local operation, driven only by observed events (FR-162).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use ix_cluster::{ReleaseDegraded, ReleaseState};
use ix_deploy::{
    CredentialSource, DeployError, DeployErrorCode, DeployEvent, DeployPhase, DeployProgress,
    ObjectKey, Outcome, Plan, ReleaseKey, ReleaseName, RenderScope, Rollout, RolloutDetail,
};
use ix_lifecycle::EventSink;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use ix_ui::{
    Completion, FrameStatus, PhaseRow, PhaseSnapshot, PhaseState, ProgressSession, Prompt,
    PromptAnswer, PromptKind,
};

use super::unavailable;

/// One release, or one selected child of an umbrella release.
struct Row {
    release: ReleaseKey,
    child: Option<ReleaseName>,
    service: String,
    phase: &'static str,
    state: PhaseState,
    /// Workloads of this row with their last observed state.
    workloads: BTreeMap<ObjectKey, Option<Rollout>>,
    began: Option<Instant>,
    elapsed: Option<Duration>,
}

impl Row {
    fn new(release: ReleaseKey, child: Option<ReleaseName>, phase: &'static str) -> Self {
        let mut service = release.name().as_str().to_owned();
        if let Some(child) = &child {
            service = format!("{service}/{}", child.as_str());
        }
        Self {
            release,
            child,
            service,
            phase,
            state: PhaseState::Queued,
            workloads: BTreeMap::new(),
            began: None,
            elapsed: None,
        }
    }

    fn enter(&mut self, phase: &'static str) {
        self.phase = phase;
        self.state = PhaseState::Running;
        self.began.get_or_insert_with(Instant::now);
    }

    fn end(&mut self, state: PhaseState) {
        self.state = state;
        self.elapsed = self.began.map(|began| began.elapsed());
    }

    /// End the row in the state that the deployment reported for all its workloads.
    #[implements("FR-210-AC-1")]
    fn settle(&mut self, state: ReleaseState) {
        match state {
            ReleaseState::Ready {}
            | ReleaseState::Degraded {
                reason: ReleaseDegraded::ScaledToZero,
            } => self.end(PhaseState::Done),
            ReleaseState::Degraded {
                reason: ReleaseDegraded::WorkloadFailed | ReleaseDegraded::HelmFailed,
            } => self.end(PhaseState::Failed),
            ReleaseState::Degraded {
                reason: ReleaseDegraded::WorkloadPending | ReleaseDegraded::IntentDiffers,
            }
            | ReleaseState::Absent {}
            | ReleaseState::Halted {}
            | ReleaseState::Unknown { .. } => {}
        }
    }

    /// State of the least advanced workload with the pod counts of the row.
    #[implements("FR-162-AC-2")]
    fn detail(&self) -> Option<String> {
        let observed = self.workloads.values().flatten().collect::<Vec<_>>();
        let last = observed
            .iter()
            .min_by_key(|rollout| order(rollout.detail))?;
        let ready = observed.iter().map(|rollout| rollout.ready).sum::<u64>();
        let total = observed.iter().map(|rollout| rollout.total).sum::<u64>();
        let state = match last.detail {
            RolloutDetail::Scheduling => "waiting for a pod",
            RolloutDetail::Initializing => "initializing",
            RolloutDetail::Starting => "starting",
            RolloutDetail::Settling => "finishing the rollout",
            RolloutDetail::Ready => "ready",
            RolloutDetail::Failed(reason) => reason,
        };
        Some(format!("{state} ({ready}/{total})"))
    }
}

const fn order(detail: RolloutDetail) -> u8 {
    match detail {
        RolloutDetail::Failed(_) => 0,
        RolloutDetail::Scheduling => 1,
        RolloutDetail::Initializing => 2,
        RolloutDetail::Starting => 3,
        RolloutDetail::Settling => 4,
        RolloutDetail::Ready => 5,
    }
}

/// Live presentation of one operation on the diagnostic stream.
pub(super) struct Console<'t, W: Write> {
    session: ProgressSession<'t, W>,
    title: String,
    preflight: Vec<String>,
    rows: Vec<Row>,
    began: Instant,
    /// Whether the diagnostic stream still accepts output.
    open: bool,
}

impl<'t, W: Write> Console<'t, W> {
    fn new(
        session: ProgressSession<'t, W>,
        title: String,
        preflight: Vec<String>,
        rows: Vec<Row>,
    ) -> Self {
        let mut console = Self {
            session,
            title,
            preflight,
            rows,
            began: Instant::now(),
            open: true,
        };
        console.draw();
        console
    }

    /// Write a certificate warning without ending the deployment progress view.
    pub(super) fn certificate_warning(&mut self, message: &str) -> io::Result<()> {
        self.session
            .diagnostic(ix_cli_kit::streams::Record::warning(
                "cluster_certificates",
                &format!("The cluster certificates are not verified: {message}"),
            ))?;
        self.draw();
        Ok(())
    }

    /// Queue every release of a prepared plan, or its selected children.
    #[implements("FR-162-AC-1")]
    pub(super) fn deployment(
        session: ProgressSession<'t, W>,
        title: String,
        preflight: Vec<String>,
        plan: &Plan,
    ) -> Result<Self, DeployError> {
        const PHASE: &str = "deployment";
        let mut rows = Vec::new();
        for (release, preview) in plan.releases().iter().zip(plan.preview(None)?) {
            let mut own = Row::new(release.key().clone(), None, PHASE);
            let mut children = preview
                .children
                .into_iter()
                .map(|child| Row::new(release.key().clone(), Some(child.name), PHASE))
                .collect::<Vec<_>>();
            for (workload, child) in release.scope().into_iter().flat_map(RenderScope::workloads) {
                let row = match child {
                    None => Some(&mut own),
                    Some(_) => children.iter_mut().find(|row| row.child.as_ref() == child),
                };
                if let Some(row) = row {
                    row.workloads.insert(workload.clone(), None);
                }
            }
            if children.is_empty() || !own.workloads.is_empty() {
                rows.push(own);
            }
            rows.append(&mut children);
        }
        Ok(Self::new(session, title, preflight, rows))
    }

    /// Queue every release that a halt selected.
    pub(super) fn halt<'k>(
        session: ProgressSession<'t, W>,
        title: String,
        releases: impl IntoIterator<Item = &'k ReleaseKey>,
    ) -> Self {
        let rows = releases
            .into_iter()
            .map(|release| Row::new(release.clone(), None, "uninstall"))
            .collect();
        Self::new(session, title, Vec::new(), rows)
    }

    fn of<'r>(&'r mut self, release: &'r ReleaseKey) -> impl Iterator<Item = &'r mut Row> {
        self.rows
            .iter_mut()
            .filter(move |row| row.release == *release)
    }

    /// Record the final state of one halted release.
    pub(super) fn halted(&mut self, release: &ReleaseKey, removed: bool) {
        for row in self.of(release) {
            row.end(if removed {
                PhaseState::Done
            } else {
                PhaseState::Failed
            });
        }
    }

    #[implements("FR-162-AC-1")]
    fn apply(&mut self, event: DeployEvent) {
        match event {
            DeployEvent::Phase(release, phase) => {
                let phase = match phase {
                    DeployPhase::Image => "image",
                    DeployPhase::Secrets => "secrets",
                    DeployPhase::Install => "install",
                    DeployPhase::Readiness => "readiness",
                };
                for row in self.of(&release) {
                    row.enter(phase);
                    if phase == "readiness" && row.workloads.is_empty() {
                        row.end(PhaseState::Done);
                    }
                }
            }
            DeployEvent::Workload {
                release,
                child,
                workload,
                rollout,
                state,
            } => {
                for row in self.of(&release).filter(|row| row.child == child) {
                    row.workloads.insert(workload.clone(), Some(rollout));
                    row.settle(state);
                }
            }
            DeployEvent::ReleaseFinished(release, outcome) => {
                for row in self.of(&release) {
                    match outcome {
                        Outcome::Blocked | Outcome::Unstarted => row.end(PhaseState::Cancelled),
                        _ if outcome.succeeded() => {
                            // Success means that every workload was observed ready.
                            row.enter("readiness");
                            row.end(PhaseState::Done);
                        }
                        // A child that became ready keeps its observed state.
                        _ if row.state == PhaseState::Done && !row.workloads.is_empty() => {}
                        _ => row.end(PhaseState::Failed),
                    }
                }
            }
            DeployEvent::Halting(release) => {
                for row in self.of(&release) {
                    row.enter("uninstall");
                }
            }
            DeployEvent::State(_) | DeployEvent::Finished(_) => {}
        }
    }

    fn draw(&mut self) {
        if self.open {
            // The operation goes on without its presentation when the stream is closed.
            self.open = self
                .present(FrameStatus::Running, None, |session, snapshot| {
                    session.update(snapshot)
                })
                .is_ok();
        }
    }

    fn present<T>(
        &mut self,
        status: FrameStatus,
        completion: Option<Completion<'_>>,
        show: impl FnOnce(&mut ProgressSession<'t, W>, PhaseSnapshot<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        let details = self.rows.iter().map(Row::detail).collect::<Vec<_>>();
        let preflight = self
            .preflight
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let rows = snapshot_rows(&self.rows, &details);
        show(
            &mut self.session,
            PhaseSnapshot {
                title: &self.title,
                status,
                preflight: &preflight,
                rows: &rows,
                elapsed: self.began.elapsed(),
                completion,
            },
        )
    }

    /// Publish the final rows and release the diagnostic stream.
    pub(super) fn finish(self, status: FrameStatus, completion: Option<Completion<'_>>) {
        if !self.open {
            return;
        }
        let details = self.rows.iter().map(Row::detail).collect::<Vec<_>>();
        let preflight = self
            .preflight
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let rows = snapshot_rows(&self.rows, &details);
        // The result stream and the exit status still report the outcome.
        let _ = self.session.finish(PhaseSnapshot {
            title: &self.title,
            status,
            preflight: &preflight,
            rows: &rows,
            elapsed: self.began.elapsed(),
            completion,
        });
    }
}

fn snapshot_rows<'r>(rows: &'r [Row], details: &'r [Option<String>]) -> Vec<PhaseRow<'r>> {
    rows.iter()
        .zip(details)
        .map(|(row, detail)| PhaseRow {
            service: &row.service,
            name: &row.service,
            phase: row.phase,
            state: row.state,
            detail: detail.as_deref(),
            elapsed: row
                .elapsed
                .or_else(|| row.began.map(|began| began.elapsed())),
            ready: row.state == PhaseState::Done,
        })
        .collect()
}

/// Event receiver of a console that also serves credential questions.
pub(super) struct Events<'c, 't, 's, W: Write> {
    console: &'c RefCell<Console<'t, W>>,
    sink: Option<&'s mut dyn EventSink<DeployEvent>>,
}

impl<'c, 't, 's, W: Write> Events<'c, 't, 's, W> {
    pub(super) fn new(
        console: &'c RefCell<Console<'t, W>>,
        sink: Option<&'s mut dyn EventSink<DeployEvent>>,
    ) -> Self {
        Self { console, sink }
    }
}

impl<W: Write> DeployProgress for Events<'_, '_, '_, W> {
    fn event(&mut self, event: DeployEvent) {
        if let Some(sink) = &mut self.sink {
            sink.emit(event.clone());
        }
        let mut console = self.console.borrow_mut();
        console.apply(event);
        console.draw();
    }

    fn tick(&mut self) {
        self.console.borrow_mut().draw();
    }
}

/// Credential sources of one invocation.
pub(super) struct Credentials<'c, 't, W: Write> {
    pub(super) console: &'c RefCell<Console<'t, W>>,
    /// Whether an operator can answer a question.
    pub(super) interactive: bool,
    pub(super) environment: &'c dyn Fn(&str) -> Option<std::ffi::OsString>,
    pub(super) token: &'c dyn Fn() -> Result<Option<SecretValue>, DeployError>,
}

impl<W: Write> CredentialSource for Credentials<'_, '_, W> {
    #[implements("FR-113-AC-1")]
    fn environment(&mut self, name: &str) -> Result<Option<SecretValue>, DeployError> {
        (self.environment)(name)
            .map(|value| {
                value
                    .into_string()
                    .map(SecretValue::new)
                    .map_err(|_| unavailable(format!("The value of {name} is not valid text.")))
            })
            .transpose()
    }

    #[implements("FR-113-AC-1")]
    fn prompt(&mut self, question: &str) -> Result<Option<SecretValue>, DeployError> {
        if !self.interactive {
            return Ok(None);
        }
        let answer = self
            .console
            .borrow_mut()
            .present(FrameStatus::Running, None, |session, latest| {
                session.prompt(
                    Prompt {
                        message: question,
                        hint: None,
                        kind: PromptKind::Text { masked: true },
                    },
                    latest,
                )
            })
            .map_err(|_| unavailable("Could not read the credential from the terminal."))?;
        let PromptAnswer::Masked(value) = answer else {
            return Err(DeployError::new(
                DeployErrorCode::Interrupted,
                "The credential question was canceled.",
            ));
        };
        value
            .into_string()
            .map(|value| Some(SecretValue::new(value)))
            .map_err(|_| unavailable("The entered credential is not valid text."))
    }

    fn registry_token(&mut self) -> Result<Option<SecretValue>, DeployError> {
        (self.token)()
    }
}

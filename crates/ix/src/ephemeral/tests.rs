// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use ix_trace_rs::trace;

use super::record::{Record, orphans, reserve};
use super::redact::Redactor;
use super::session::{Environment, Event, Failure, Session, State};

#[derive(Default)]
struct Fake<'a> {
    calls: Option<&'a RefCell<Vec<&'static str>>>,
    fail: Option<(&'static str, Failure)>,
    panic: Option<&'static str>,
}

impl Fake<'_> {
    fn call(&mut self, name: &'static str) -> Result<(), Failure> {
        if let Some(calls) = self.calls {
            calls.borrow_mut().push(name);
        }
        assert!(self.panic != Some(name), "injected panic");
        match self.fail {
            Some((stage, failure)) if stage == name => Err(failure),
            _ => Ok(()),
        }
    }
}

impl Environment for Fake<'_> {
    fn create(&mut self) -> Result<(), Failure> {
        self.call("create")
    }
    fn deploy(&mut self) -> Result<(), Failure> {
        self.call("deploy")
    }
    fn run(&mut self) -> Result<(), Failure> {
        self.call("run")
    }
    fn collect(&mut self) -> Result<(), Failure> {
        self.call("collect")
    }
    fn delete(&mut self) -> Result<(), Failure> {
        self.call("delete")
    }
}

#[trace("FR-185-AC-1")]
#[test]
fn success_passes_the_states_and_deletes_once() {
    let calls = RefCell::new(Vec::new());
    let mut states = Vec::new();
    let fake = Fake {
        calls: Some(&calls),
        ..Fake::default()
    };
    let report = Session::new(fake, false, |event| {
        if let Event::Entered(state) = event {
            states.push(state);
        }
    })
    .drive();
    assert_eq!(report.failure, None);
    assert_eq!(*calls.borrow(), ["create", "deploy", "run", "delete"]);
    assert_eq!(
        states,
        [
            State::Reserved,
            State::Creating,
            State::Deploying,
            State::Running,
            State::Deleting,
            State::Deleted
        ]
    );
}

#[trace("FR-185-AC-2")]
#[test]
fn every_failure_collects_and_deletes_once() {
    for stage in ["create", "deploy", "run"] {
        for failure in [Failure::Exited(7), Failure::TimedOut, Failure::Interrupted] {
            let calls = RefCell::new(Vec::new());
            let fake = Fake {
                calls: Some(&calls),
                fail: Some((stage, failure)),
                panic: None,
            };
            let report = Session::new(fake, false, |_| {}).drive();
            assert_eq!(report.end, State::Deleted);
            assert_eq!(report.failure.map(|(_, failure)| failure), Some(failure));
            assert_eq!(calls.borrow().iter().filter(|c| **c == "delete").count(), 1);
            assert!(calls.borrow().contains(&"collect"));
        }
    }
}

#[trace("FR-185-AC-2")]
#[test]
fn a_panic_in_a_stage_still_deletes() {
    let calls = RefCell::new(Vec::new());
    let fake = Fake {
        calls: Some(&calls),
        fail: None,
        panic: Some("deploy"),
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        Session::new(fake, false, |_| {}).drive()
    }));
    assert!(outcome.is_err());
    assert_eq!(*calls.borrow(), ["create", "deploy", "delete"]);
}

#[trace("FR-185-AC-3")]
#[test]
fn keep_retains_and_a_failed_deletion_is_a_leftover() {
    let calls = RefCell::new(Vec::new());
    let fake = Fake {
        calls: Some(&calls),
        ..Fake::default()
    };
    let report = Session::new(fake, true, |_| {}).drive();
    assert_eq!(report.end, State::Retained);
    assert!(!calls.borrow().contains(&"delete"));

    let fake = Fake {
        fail: Some(("delete", Failure::Unavailable)),
        ..Fake::default()
    };
    assert_eq!(
        Session::new(fake, false, |_| {}).drive().end,
        State::Leftover
    );
}

fn record(name: &str) -> Record {
    Record {
        name: name.to_owned(),
        docker_host: None,
        docker_context: None,
    }
}

#[trace("FR-185-AC-4")]
#[test]
fn cleanup_selects_only_free_records_of_this_command() -> std::io::Result<()> {
    let root = tempfile::tempdir()?;
    let held = reserve(root.path(), record("ix-e2e-held"))?;
    drop(reserve(root.path(), record("ix-e2e-dead"))?);
    drop(reserve(root.path(), record("platform"))?);
    let names: Vec<_> = orphans(root.path())?
        .into_iter()
        .map(|claim| claim.record.name)
        .collect();
    assert_eq!(names, ["ix-e2e-dead"]);
    drop(held);
    Ok(())
}

#[trace("FR-185-AC-5")]
#[test]
fn saved_text_holds_no_secret() -> Result<(), Box<dyn std::error::Error>> {
    // "aHVudGVyMjI=" is the base64 form of "hunter22".
    let listing = br#"{"items":[{"data":{"k":"aHVudGVyMjI="}}]}"#;
    let redactor = Redactor::from_secrets(listing).ok_or("a valid listing")?;
    let clean =
        redactor.clean("got hunter22 aHVudGVyMjI=\nPASSWORD=abc\nAuthorization: Bearer xyz");
    for secret in ["hunter22", "aHVudGVyMjI=", "abc", "xyz"] {
        assert!(!clean.contains(secret), "{secret} remains");
    }
    Ok(())
}

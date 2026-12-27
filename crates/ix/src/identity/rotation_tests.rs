// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! FR-045 against a stateful API with a token controller.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::*;
use crate::identity::fixture::{Call, Fake, Host};
use crate::identity::kube::profile_tests::{profile_rules, review};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

const OLD: &str = "old-token-sentinel";
const NEW: &str = "new-token-sentinel";
/// The bearer that the `kubectl` fixture returns for the filled Secret.
const ISSUED: &str = "synthetic-candidate";

/// The two objects and what the token controller and other writers do to them.
struct World {
    account: Option<Value>,
    secret: Option<Value>,
    created: u32,
    /// Reads of the old Secret before the controller removes it, or never.
    removed_after: Option<u32>,
    fills: bool,
    /// The write without a usable reply, and whether it takes effect.
    lost: Option<(ApiMethod, &'static str, bool)>,
    /// The error status in place of the lost reply.
    status: Option<u16>,
    /// The collection where another writer is first.
    occupied: Option<&'static str>,
    /// Cancels the invocation when the account is deleted.
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl World {
    fn new() -> Self {
        Self {
            account: Some(json!({
                "apiVersion":"v1", "kind":"ServiceAccount",
                "metadata":{
                    "name":ACCOUNT, "namespace":SYSTEM, "uid":"account-old", "resourceVersion":"7",
                    "labels":{"app.kubernetes.io/managed-by":"Helm"},
                    "annotations":{"meta.helm.sh/release-name":"auth"},
                },
                "imagePullSecrets":[{"name":"registry"}],
                "automountServiceAccountToken":false,
                "secrets":[{"name":"earlier"}],
            })),
            secret: Some(json!({
                "apiVersion":"v1", "kind":"Secret", "type":TOKEN_TYPE,
                "metadata":{
                    "name":TOKEN, "namespace":SYSTEM, "uid":"secret-old",
                    "labels":{
                        "app.kubernetes.io/managed-by":"Helm",
                        "kubernetes.io/legacy-token-last-used":"2026-12-01",
                    },
                    "annotations":{
                        "agent-ix.org/purpose":"operator",
                        ACCOUNT_NAME:ACCOUNT, ACCOUNT_UID:"account-old",
                    },
                },
                "data":{"token":OLD},
            })),
            created: 0,
            removed_after: Some(2),
            fills: true,
            lost: None,
            status: None,
            occupied: None,
            cancel: None,
        }
    }

    fn answer(&mut self, call: &Call) -> Option<(u16, String)> {
        let account = format!("{ACCOUNTS}/{ACCOUNT}");
        let secret = format!("{SECRETS}/{TOKEN}");
        let is_lost = self
            .lost
            .filter(|(method, path, _)| *method == call.method && call.path == *path);
        if matches!(is_lost, Some((_, _, false))) {
            return self.status.map(|status| (status, "{}".to_owned()));
        }
        let object = |object: &Option<Value>| match object {
            Some(object) => (200, object.to_string()),
            None => (404, "{}".to_owned()),
        };
        let reply = match (call.method, call.path.as_str()) {
            (ApiMethod::Get, path) if path == account => object(&self.account),
            (ApiMethod::Get, path) if path == secret => {
                self.control();
                object(&self.secret)
            }
            (ApiMethod::Delete, path) if path == account => {
                let body: Value = serde_json::from_str(&call.body).ok()?;
                let live = self.account.as_ref()?.pointer("/metadata/uid");
                if body.pointer("/preconditions/uid") == live {
                    self.account = None;
                    if let Some(cancel) = &self.cancel {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    (200, "{}".to_owned())
                } else {
                    (409, "{}".to_owned())
                }
            }
            (ApiMethod::Post, path @ (ACCOUNTS | SECRETS)) => {
                if self.occupied == Some(path) {
                    return Some((409, "{}".to_owned()));
                }
                self.created += 1;
                let mut created: Value = serde_json::from_str(&call.body).ok()?;
                created
                    .get_mut("metadata")?
                    .as_object_mut()?
                    .insert("uid".to_owned(), json!(format!("new-{}", self.created)));
                let reply = (201, created.to_string());
                if path == ACCOUNTS {
                    self.account = Some(created);
                } else {
                    self.secret = Some(created);
                }
                reply
            }
            _ => return review(call, |namespace| (profile_rules(namespace), false)),
        };
        if is_lost.is_some() {
            self.status.map(|status| (status, "{}".to_owned()))
        } else {
            Some(reply)
        }
    }

    /// Remove a Secret of a deleted account, and fill one of a live account.
    fn control(&mut self) {
        let Some(secret) = &mut self.secret else {
            return;
        };
        let bound = secret.pointer("/metadata/annotations/kubernetes.io~1service-account.uid");
        match (&self.account, bound) {
            (None, _) => match &mut self.removed_after {
                Some(0) => self.secret = None,
                Some(left) => *left -= 1,
                None => {}
            },
            (Some(account), None) if self.fills => {
                let uid = account
                    .pointer("/metadata/uid")
                    .cloned()
                    .unwrap_or_default();
                if let Some(entries) = secret
                    .pointer_mut("/metadata/annotations")
                    .and_then(Value::as_object_mut)
                {
                    entries.insert(ACCOUNT_UID.to_owned(), uid);
                }
                if let Some(object) = secret.as_object_mut() {
                    object.insert("data".to_owned(), json!({"token":NEW}));
                }
            }
            _ => {}
        }
    }
}

struct Site {
    host: Host,
    api: Fake,
    world: Arc<Mutex<World>>,
    root: tempfile::TempDir,
}

impl Site {
    fn new(change: impl FnOnce(&mut World)) -> Test<Self> {
        let mut world = World::new();
        change(&mut world);
        let world = Arc::new(Mutex::new(world));
        let served = Arc::clone(&world);
        Ok(Self {
            host: Host::new(),
            api: Fake::new(move |call| {
                served
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .answer(call)
            }),
            world,
            root: tempfile::tempdir()?,
        })
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The existing kubeconfig that a reissue replaces.
    fn output(&self) -> Test<PathBuf> {
        let output = self.root.path().join("issued");
        std::fs::write(&output, "previous")?;
        Ok(output)
    }

    fn rotate(&self, output: Option<PathBuf>) -> Test<Result<Report, Failure>> {
        let request = Rotate {
            reissue: output.map(Issue::replacing).transpose()?,
            force: true,
        };
        self.run(request, |_| Err(Failure::invalid("asked with force")))
    }

    fn run(
        &self,
        request: Rotate,
        ask: impl FnOnce(&str) -> Result<bool, Failure>,
    ) -> Test<Result<Report, Failure>> {
        let context = self.host.context(self.root.path())?;
        let client = Client::with_principals(&self.host, &context, &self.api);
        Ok(request.run(&client, ask, || Ok(())))
    }

    /// The failure of a rotation that must not succeed.
    fn refused(&self) -> Test<Failure> {
        Ok(self.rotate(None)?.err().ok_or("not refused")?)
    }

    /// Method, path and body of each write of the selected principal.
    fn writes(&self) -> Vec<(ApiMethod, String, Value)> {
        self.api
            .calls()
            .into_iter()
            .filter(|call| call.method != ApiMethod::Get && !call.path.contains("/selfsubject"))
            .map(|call| {
                let body = serde_json::from_str(&call.body).unwrap_or(Value::Null);
                (call.method, call.path, body)
            })
            .collect()
    }

    fn posts(&self) -> usize {
        self.writes()
            .iter()
            .filter(|(method, ..)| *method == ApiMethod::Post)
            .count()
    }
}

#[test]
#[trace(
    "FR-045-AC-2",
    "FR-045-AC-8",
    "FR-045-AC-9",
    "FR-045-AC-10",
    "FR-045-AC-18"
)]
fn a_rotation_replaces_the_observed_account_and_its_secret() -> Test {
    let site = Site::new(|_| {})?;
    let report = site.rotate(None)??;
    assert!(report.status.is_none());
    assert_eq!(
        site.writes(),
        [
            (
                ApiMethod::Delete,
                format!("{ACCOUNTS}/{ACCOUNT}"),
                json!({"apiVersion":"v1", "kind":"DeleteOptions",
                    "preconditions":{"uid":"account-old"}}),
            ),
            (
                ApiMethod::Post,
                ACCOUNTS.to_owned(),
                json!({"apiVersion":"v1", "kind":"ServiceAccount",
                    "metadata":{
                        "name":ACCOUNT, "namespace":SYSTEM,
                        "labels":{"app.kubernetes.io/managed-by":"Helm"},
                        "annotations":{"meta.helm.sh/release-name":"auth"},
                    },
                    "imagePullSecrets":[{"name":"registry"}],
                    "automountServiceAccountToken":false}),
            ),
            (
                ApiMethod::Post,
                SECRETS.to_owned(),
                json!({"apiVersion":"v1", "kind":"Secret", "type":TOKEN_TYPE,
                "metadata":{
                    "name":TOKEN, "namespace":SYSTEM,
                    "labels":{"app.kubernetes.io/managed-by":"Helm"},
                    "annotations":{
                        "agent-ix.org/purpose":"operator", ACCOUNT_NAME:ACCOUNT},
                }}),
            ),
        ]
    );
    let world = site.world();
    let secret = world.secret.as_ref().ok_or("no Secret")?;
    assert_eq!(secret.pointer("/data/token"), Some(&json!(NEW)));
    let commands = site
        .host
        .log
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .join("\n");
    let shown = format!("{} {:?} {commands}", report.summary, report.fields);
    for token in [OLD, NEW] {
        assert!(!shown.contains(token));
    }
    Ok(())
}

#[test]
#[trace("FR-045-AC-13")]
fn an_absent_secret_takes_the_metadata_of_the_account() -> Test {
    let site = Site::new(|world| world.secret = None)?;
    site.rotate(None)??;
    let writes = site.writes();
    let (_, path, body) = writes.last().ok_or("no write")?;
    assert_eq!(path, SECRETS);
    assert_eq!(
        body.get("metadata"),
        Some(&json!({
            "name":TOKEN, "namespace":SYSTEM,
            "labels":{"app.kubernetes.io/managed-by":"Helm"},
            "annotations":{"meta.helm.sh/release-name":"auth", ACCOUNT_NAME:ACCOUNT},
        }))
    );
    Ok(())
}

#[test]
#[trace("FR-045-AC-11")]
fn nothing_is_created_while_the_old_secret_remains() -> Test {
    let site = Site::new(|world| world.removed_after = None)?;
    let failure = site.refused()?;
    assert_eq!(failure.code, Code::RemovalTimeout);
    assert_eq!(site.posts(), 0);
    let waited = *site
        .host
        .elapsed
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    assert_eq!(waited, LIMIT);
    Ok(())
}

#[test]
#[trace("FR-045-AC-5")]
fn an_unfilled_secret_leaves_the_kubeconfig_as_it_was() -> Test {
    let site = Site::new(|world| world.fills = false)?;
    let output = site.output()?;
    let failure = site
        .rotate(Some(output.clone()))?
        .err()
        .ok_or("not refused")?;
    assert_eq!(failure.code, Code::RecreateTimeout);
    assert!(failure.message.contains("already invalid"));
    assert_eq!(std::fs::read(&output)?, b"previous");
    Ok(())
}

#[test]
#[trace("FR-045-AC-12")]
fn another_writer_keeps_its_object() -> Test {
    for (collection, posts) in [(ACCOUNTS, 1), (SECRETS, 2)] {
        let site = Site::new(|world| world.occupied = Some(collection))?;
        assert_eq!(site.refused()?.code, Code::RotationConflict, "{collection}");
        assert_eq!(site.posts(), posts, "{collection}");
        assert_eq!(site.writes().len(), posts + 1, "{collection}");
    }
    Ok(())
}

#[test]
#[trace("FR-045-AC-1", "FR-045-AC-6", "FR-045-AC-7")]
fn a_rotation_needs_a_confirmation_or_force() -> Test {
    let parse = |args: &[&str]| -> Test<Result<Rotate, Failure>> {
        let route = ["local", "auth", "kubeconfig", "rotate"];
        let argv = ["ix"].iter().chain(&route).chain(args);
        let matches = crate::routes::command().try_get_matches_from(argv)?;
        let mut leaf = &matches;
        for node in route {
            leaf = leaf.subcommand_matches(node).ok_or("no route")?;
        }
        Ok(Rotate::parse(leaf))
    };
    for (args, message) in [
        (
            ["--force", "--reissue"].as_slice(),
            "--reissue requires --output <path>",
        ),
        (
            &["--force", "--output", "file"],
            "--output requires --reissue",
        ),
    ] {
        let failure = parse(args)?.err().ok_or("not refused")?;
        assert_eq!(
            (failure.code, failure.message.as_ref()),
            (Code::Invalid, message)
        );
    }

    let request = parse(&[])??;
    let failure = request.require_consent(false).err().ok_or("not refused")?;
    assert_eq!(failure.code, Code::Invalid);
    assert!(failure.message.contains("--force"));
    request.require_consent(true)?;
    parse(&["--force"])??.require_consent(false)?;

    let site = Site::new(|_| {})?;
    let mut asked = None;
    let report = site.run(request, |question| {
        asked = Some(question.to_owned());
        Ok(false)
    })??;
    assert_eq!(
        asked.as_deref(),
        Some("This will invalidate ALL outstanding ix-local scoped kubeconfigs. Proceed?")
    );
    assert!(report.status.is_none() && report.summary.contains("unchanged"));
    assert_eq!(site.writes(), []);

    site.run(parse(&[])??, |_| Ok(true))??;
    assert_eq!(site.writes().len(), 3);
    Ok(())
}

#[test]
#[trace("FR-045-AC-14", "FR-150-AC-6")]
fn a_refused_request_writes_nothing() -> Test {
    for right in [
        "get",
        "create",
        "delete",
        "serviceaccounts",
        "secrets",
        "serviceaccounts/ix-cli-admin",
        "secrets/ix-cli-admin-token",
    ] {
        let site = Site::new(|_| {})?;
        *site
            .host
            .denied_permission
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(right.to_owned());
        assert_eq!(site.refused()?.code, Code::RotationForbidden, "{right}");
        assert_eq!(site.writes(), [], "{right}");
    }

    let absent = Site::new(|world| world.account = None)?;
    assert_eq!(absent.refused()?.code, Code::NotProvisioned);
    assert_eq!(absent.writes(), []);

    for (pointer, value) in [
        ("/type", "Opaque"),
        (
            "/metadata/annotations/kubernetes.io~1service-account.name",
            "other",
        ),
    ] {
        let site = Site::new(|world| {
            if let Some(field) = world
                .secret
                .as_mut()
                .and_then(|secret| secret.pointer_mut(pointer))
            {
                *field = value.into();
            }
        })?;
        assert_eq!(site.refused()?.code, Code::Conflict, "{pointer}");
        assert_eq!(site.writes(), [], "{pointer}");
    }

    let site = Site::new(|_| {})?;
    let folder = site.root.path().to_owned();
    let failure = site.rotate(Some(folder))?.err().ok_or("not refused")?;
    assert_eq!(failure.code, Code::Conflict);
    assert_eq!(site.writes(), []);

    let mut operator = Site::new(|_| {})?;
    operator.api = Fake::operator();
    assert_eq!(operator.refused()?.code, Code::Denied);
    assert_eq!(operator.writes(), []);
    Ok(())
}

#[test]
#[trace("FR-045-AC-15")]
fn an_interruption_never_leaves_the_release_without_its_account() -> Test {
    let site = Site::new(|_| {})?;
    site.world().cancel = Some(Arc::clone(&site.host.cancelled));
    assert_eq!(site.refused()?.code, Code::Interrupted);
    assert_eq!(site.posts(), 2);
    {
        let world = site.world();
        assert!(world.account.is_some() && world.secret.is_some());
    }

    let site = Site::new(|_| {})?;
    let request = Rotate {
        reissue: None,
        force: false,
    };
    let result = site.run(request, |_| {
        site.host.cancelled.store(true, Ordering::SeqCst);
        Ok(true)
    })?;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(Code::Interrupted)
    );
    assert_eq!(site.writes(), []);
    Ok(())
}

#[test]
#[trace("FR-045-AC-3", "FR-045-AC-16")]
fn a_reissue_follows_the_rotation_and_reports_its_own_failure() -> Test {
    let site = Site::new(|_| {})?;
    let output = site.output()?;
    let report = site.rotate(Some(output.clone()))??;
    assert!(report.status.is_none());
    let written = std::fs::read_to_string(&output)?;
    assert!(written.contains(ISSUED) && !written.contains("previous"));

    let mut site = Site::new(|_| {})?;
    site.host.namespaces = None;
    let output = site.output()?;
    let report = site.rotate(Some(output.clone()))??;
    let failure = report.status.ok_or("no failure")?;
    assert_eq!(failure.code, Code::ReissueFailed);
    assert!(failure.message.contains("rotation succeeded"));
    assert!(
        failure
            .message
            .contains("earlier operator kubeconfig is invalid")
    );
    assert_eq!(site.writes().len(), 3);
    assert_eq!(std::fs::read(&output)?, b"previous");
    Ok(())
}

#[test]
#[trace("FR-045-AC-17")]
fn a_lost_reply_never_repeats_a_write() -> Test {
    const LIVE: &str = "/api/v1/namespaces/system/serviceaccounts/ix-cli-admin";
    for status in [None, Some(500), Some(504)] {
        let done = Site::new(|world| {
            world.lost = Some((ApiMethod::Delete, LIVE, true));
            world.status = status;
        })?;
        done.rotate(None)??;
        assert_eq!(done.writes().len(), 3, "{status:?}");

        for (lost, writes) in [
            ((ApiMethod::Delete, LIVE, false), 1),
            ((ApiMethod::Post, ACCOUNTS, true), 2),
            ((ApiMethod::Post, SECRETS, true), 3),
        ] {
            let site = Site::new(|world| {
                world.lost = Some(lost);
                world.status = status;
            })?;
            let failure = site.refused()?;
            assert_eq!(failure.code, Code::Unresolved, "{status:?} {lost:?}");
            assert!(!failure.message.contains("Nothing was changed"));
            assert_eq!(site.writes().len(), writes, "{status:?} {lost:?}");
        }
    }

    // A refusal of the API server proves that nothing was deleted.
    let site = Site::new(|world| {
        world.lost = Some((ApiMethod::Delete, LIVE, false));
        world.status = Some(422);
    })?;
    let failure = site.refused()?;
    assert_eq!(failure.code, Code::Failed);
    assert!(failure.message.contains("Nothing was changed"));
    assert!(site.world().account.is_some());
    Ok(())
}

#[test]
#[trace("FR-045-AC-19")]
fn a_missing_account_names_the_upgrade_that_restores_it() -> Test {
    for site in [
        Site::new(|world| world.account = None)?,
        Site::new(|world| world.removed_after = None)?,
        Site::new(|world| {
            world.lost = Some((ApiMethod::Post, ACCOUNTS, false));
            world.status = Some(403);
        })?,
    ] {
        let failure = site.refused()?;
        assert!(site.world().account.is_none());
        assert!(
            failure
                .message
                .contains("`helm upgrade auth <chart> -n auth --reuse-values`"),
            "{failure:?}"
        );
    }
    Ok(())
}

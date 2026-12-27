// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::io::Cursor;
use std::sync::Mutex;

use ix_trace_rs::trace;

use super::*;

#[derive(Default)]
struct Recorded(Mutex<Vec<Instant>>);

impl KubernetesApi for Recorded {
    fn send(&self, _request: ApiRequest<'_>) -> Result<ApiReply, Error> {
        Err(Error::new(
            ErrorCode::Invalid,
            "Expected a deadline for this request.",
        ))
    }

    fn send_until(&self, _request: ApiRequest<'_>, deadline: Instant) -> Result<ApiReply, Error> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(deadline);
        Ok(ApiReply {
            status: 200,
            content_type: None,
            body: Box::new(Cursor::new(Vec::new())),
        })
    }
}

#[test]
#[trace("FR-160-AC-7")]
fn upstream_calls_share_the_remaining_budget_and_stop_with_the_endpoint() -> Result<(), Error> {
    let api = Recorded::default();
    let stopped = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(1);
    let scoped = RequestApi::new(&api, &stopped, deadline);
    for _ in 0..2 {
        assert_eq!(scoped.send(ApiRequest::get("/version"))?.status, 200);
    }
    let expired = RequestApi::new(&api, &stopped, Instant::now());
    assert_eq!(
        expired
            .send(ApiRequest::get("/version"))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Timeout)
    );
    stopped.store(true, Ordering::Release);
    assert_eq!(
        scoped
            .send(ApiRequest::get("/version"))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert_eq!(
        *api.0.lock().unwrap_or_else(PoisonError::into_inner),
        [deadline, deadline]
    );
    Ok(())
}

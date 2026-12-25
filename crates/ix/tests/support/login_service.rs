// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A synthetic device-login service on a loopback port.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

/// How the service treats the next logins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Behavior {
    /// Report one pending poll, then grant tokens that live for an hour.
    Approve,
    /// Grant tokens that have already expired.
    ApproveExpired,
    Deny,
    /// Redirect the service document to the same path elsewhere.
    Redirect(SocketAddr),
    /// Serve a service document above the client's size limit.
    Oversized,
}

struct State {
    behavior: Behavior,
    polls: usize,
    requests: Vec<(String, Value)>,
}

pub(crate) struct LoginService {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
}

impl LoginService {
    /// Serves `name` as the audience and in every token until the process ends.
    pub(crate) fn start(name: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            behavior: Behavior::Approve,
            polls: 0,
            requests: Vec::new(),
        }));
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), name, address, &shared);
            }
        });
        Self { address, state }
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn host(&self) -> String {
        self.address.to_string()
    }

    pub(crate) fn behave(&self, behavior: Behavior) {
        let mut state = self.state.lock().unwrap();
        state.behavior = behavior;
        state.polls = 0;
    }

    /// Returns the requests since the last call.
    pub(crate) fn requests(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }
}

fn serve(mut stream: TcpStream, name: &str, address: SocketAddr, state: &Mutex<State>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        match line.trim_end().split_once(':') {
            None => break,
            Some((header, value)) if header.eq_ignore_ascii_case("content-length") => {
                length = value.trim().parse().unwrap();
            }
            Some(_) => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body = serde_json::from_slice(&body).unwrap_or_default();

    let mut state = state.lock().unwrap();
    state.requests.push((path.clone(), body));
    let origin = format!("http://{address}");
    let (status, headers, body) = match path.as_str() {
        "/.well-known/agentix-service.json" => match state.behavior {
            Behavior::Redirect(target) => {
                let location = format!("Location: http://{target}{path}\r\n");
                ("302 Found", location, json!({}))
            }
            Behavior::Oversized => ("200 OK", String::new(), json!("x".repeat(2 * 1024 * 1024))),
            _ => ("200 OK", String::new(), document(&origin, name)),
        },
        "/device/authorize" => {
            let grant = json!({
                "device_code": format!("device-code-{name}"), "user_code": "WXYZ-1234",
                "verification_uri": format!("{origin}/device"), "expires_in": 60, "interval": 1,
            });
            ("200 OK", String::new(), grant)
        }
        "/device/token" => {
            state.polls += 1;
            let (status, body) = answer(name, state.behavior, state.polls);
            (status, String::new(), body)
        }
        _ => ("404 Not Found", String::new(), json!({})),
    };
    drop(state);
    let body = body.to_string();
    // A client that refuses the size closes the connection early.
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn document(origin: &str, name: &str) -> Value {
    json!({
        "schema_version": "1", "service": {"name": name}, "issuer": origin, "audience": name,
        "scopes_supported": ["openid", "fixture:read"],
        "device_authorization_endpoint": format!("{origin}/device/authorize"),
        "device_token_endpoint": format!("{origin}/device/token"),
        "device_request_endpoint": format!("{origin}/device/request"),
        "approval_uri": format!("{origin}/approve"),
        "token_refresh_endpoint": format!("{origin}/refresh"),
    })
}

fn answer(name: &str, behavior: Behavior, polls: usize) -> (&'static str, Value) {
    let tokens = |lifetime: u32| {
        json!({
            "access_token": format!("access-{name}"), "refresh_token": format!("refresh-{name}"),
            "token_type": "Bearer", "expires_in": lifetime,
        })
    };
    match behavior {
        Behavior::Deny => (
            "403 Forbidden",
            json!({"error": "access_denied", "error_description": "service-detail"}),
        ),
        Behavior::ApproveExpired => ("200 OK", tokens(0)),
        _ if polls == 1 => (
            "428 Precondition Required",
            json!({"error": "authorization_pending"}),
        ),
        _ => ("200 OK", tokens(3600)),
    }
}

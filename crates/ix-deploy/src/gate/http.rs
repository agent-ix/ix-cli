// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The part of HTTP/1.1 that a Kubernetes client needs for one request.

use std::io::{self, BufRead as _, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use ix_cluster::ApiMethod;
use zeroize::Zeroizing;

use super::policy::Answer;

const MAX_HEAD: u64 = 64 * 1024;
/// Upper bound of a request, above the size limit of any stored object.
const MAX_BODY: usize = 8 * 1024 * 1024;
const CLIENT_LIMIT: Duration = Duration::from_secs(60);

/// One complete request.
pub(super) struct Request {
    pub(super) method: ApiMethod,
    pub(super) path: String,
    pub(super) query: Vec<(String, String)>,
    pub(super) accept: Option<String>,
    pub(super) content_type: Option<String>,
    pub(super) body: Vec<u8>,
}

impl Request {
    /// Read one request, or nothing when it is outside the supported protocol.
    pub(super) fn read(connection: &mut TcpStream) -> io::Result<Option<Self>> {
        connection.set_read_timeout(Some(CLIENT_LIMIT))?;
        connection.set_write_timeout(Some(CLIENT_LIMIT))?;
        let mut reader = BufReader::new(connection);
        let mut head = Zeroizing::new(String::new());
        {
            let mut limited = reader.by_ref().take(MAX_HEAD);
            while !head.ends_with("\r\n\r\n") {
                if limited.read_line(&mut head)? == 0 {
                    return Ok(None);
                }
            }
        }
        let Some((mut request, length)) = Self::head(&head) else {
            return Ok(None);
        };
        request.body = vec![0; length];
        reader.read_exact(&mut request.body)?;
        Ok(Some(request))
    }

    fn head(head: &str) -> Option<(Self, usize)> {
        let mut lines = head.split("\r\n");
        let mut start = lines.next()?.split(' ');
        let method = match start.next()? {
            "GET" => ApiMethod::Get,
            "POST" => ApiMethod::Post,
            "PUT" => ApiMethod::Put,
            "PATCH" => ApiMethod::Patch,
            "DELETE" => ApiMethod::Delete,
            _ => return None,
        };
        let target = start.next()?;
        if start.next() != Some("HTTP/1.1") || start.next().is_some() {
            return None;
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut request = Self {
            method,
            path: path.to_owned(),
            query: form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect(),
            accept: None,
            content_type: None,
            body: Vec::new(),
        };
        let mut length = 0;
        for line in lines.filter(|line| !line.is_empty()) {
            let (name, value) = line.split_once(':')?;
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "accept" => request.accept = Some(value.to_owned()),
                "content-type" => request.content_type = Some(value.to_owned()),
                "content-length" => {
                    length = value
                        .parse::<usize>()
                        .ok()
                        .filter(|length| *length <= MAX_BODY)?;
                }
                "transfer-encoding" | "upgrade" => return None,
                _ => {}
            }
        }
        Some((request, length))
    }

    /// Remove the token of this invocation from the path, or report that it is missing.
    pub(super) fn redeem(&mut self, token: &str) -> bool {
        let Some((presented, path)) = self
            .path
            .strip_prefix('/')
            .and_then(|rest| rest.split_once('/'))
        else {
            return false;
        };
        if verify_slices_are_equal(presented.as_bytes(), token.as_bytes()).is_err() {
            return false;
        }
        self.path = format!("/{path}");
        true
    }
}

/// Send one answer and end the connection.
pub(super) fn respond(connection: &mut impl Write, answer: Answer) -> io::Result<()> {
    write!(
        connection,
        "HTTP/1.1 {} IX\r\nContent-Type: {}\r\nConnection: close\r\n",
        answer.status, answer.content_type,
    )?;
    match answer.body {
        super::policy::Body::Whole(bytes) => {
            write!(connection, "Content-Length: {}\r\n\r\n", bytes.len())?;
            connection.write_all(&bytes)
        }
        super::policy::Body::Stream(mut stream) => {
            connection.write_all(b"\r\n")?;
            let mut chunk = vec![0; 16 * 1024];
            loop {
                let count = stream.read(&mut chunk)?;
                let Some(received) = chunk.get(..count).filter(|received| !received.is_empty())
                else {
                    return Ok(());
                };
                connection.write_all(received)?;
                connection.flush()?;
            }
        }
    }
}

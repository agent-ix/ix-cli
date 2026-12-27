// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The tunnel receives guarded Helm authority only for its observed release.

use std::io::{Read as _, Write as _};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};

use super::*;

/// An installed release whose record names chart version 1.2.3, and its storage path.
fn installed() -> Result<(Fixture, String), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    let storage = format!("{REVISION}.v1");
    let mut object = fixture
        .api
        .state()
        .get(&storage)
        .cloned()
        .ok_or("missing release")?;
    let encoded = object
        .pointer("/data/release")
        .and_then(Value::as_str)
        .ok_or("missing release body")?;
    let bytes = STANDARD.decode(STANDARD.decode(encoded)?)?;
    let mut decoded = Vec::new();
    GzDecoder::new(bytes.as_slice()).read_to_end(&mut decoded)?;
    let mut record: Value = serde_json::from_slice(&decoded)?;
    record["chart"]["metadata"]["version"] = json!("1.2.3");
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(&serde_json::to_vec(&record)?)?;
    object["data"]["release"] = json!(STANDARD.encode(STANDARD.encode(gzip.finish()?)));
    fixture
        .api
        .state()
        .update(&storage, |value| *value = object);
    fixture.api.take_writes();
    Ok((fixture, storage))
}

#[test]
#[trace("FR-160-AC-4", "FR-160-AC-7")]
fn tunnel_halt_requires_exact_revision_chart_name_and_version() -> Test {
    let (mut fixture, storage) = installed()?;

    let key = ReleaseKey::new(
        ReleaseName::try_new("demo")?,
        ix_discovery::Namespace::try_new("apps")?,
    );
    for (number, name, version) in [
        (2, "demo", "1.2.3"),
        (1, "foreign", "1.2.3"),
        (1, "demo", "1.2.4"),
    ] {
        assert!(
            fixture
                .session(
                    |session, _, _| session.observe_tunnel_revision(&key, number, name, version)
                )
                .is_err()
        );
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    }
    let api = fixture.api.clone();
    fixture.session(|session, _, _| {
        let expected = session.observe_tunnel_revision(&key, 1, "demo", "1.2.3")?;
        api.state().update(&storage, |object| {
            object["metadata"]["annotations"] = json!({"changed": "same-secret"});
        });
        assert!(session.remove_tunnel_release(&key, &expected).is_err());
        assert_eq!(api.take_writes(), [] as [String; 0]);

        let expected = session.observe_tunnel_revision(&key, 1, "demo", "1.2.3")?;
        {
            let mut state = api.state();
            let original = state
                .remove(&storage)
                .ok_or_else(|| crate::error::conflict("missing release"))?;
            state.insert(&storage, original);
        }
        assert!(session.remove_tunnel_release(&key, &expected).is_err());
        assert_eq!(api.take_writes(), [] as [String; 0]);
        Ok(())
    })?;
    let report = fixture.session(|session, _, _| {
        let expected = session.observe_tunnel_revision(&key, 1, "demo", "1.2.3")?;
        session.remove_tunnel_release(&key, &expected)
    })?;
    assert_eq!(report, HaltOutcome::Removed);
    assert_eq!(fixture.api.state().unguarded, [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-160-AC-10")]
fn tunnel_removal_refuses_before_a_request_or_command_without_a_private_kubeconfig() -> Test {
    let (mut fixture, storage) = installed()?;
    let releases = targets(&[("demo", "apps")])?;
    let key = &releases.first().ok_or("missing release")?.key;
    let api = fixture.api.clone();
    let (code, before, after) = fixture.session(|session, host, _| {
        let expected = session.observe_tunnel_revision(key, 1, "demo", "1.2.3")?;
        session.without_private_kubeconfig();
        let (_, before) = unsupported::effects(&api, host);
        let code = session
            .remove_tunnel_release(key, &expected)
            .err()
            .map(|error| error.code());
        Ok((code, before, unsupported::effects(&api, host)))
    })?;
    assert_eq!(code, Some(DeployErrorCode::Unavailable));
    assert_eq!(after, (Vec::new(), before));
    assert!(fixture.api.state().get(&storage).is_some());
    Ok(())
}

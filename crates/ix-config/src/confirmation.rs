// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Confirmation of settings for which the npm `ix` stores `true` for any text (FR-204).

use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::schema::Document;
use crate::{ConfigError, NamespaceId};

/// Directory of Rust-owned state below the user root.
pub const STATE_DIRECTORY: &str = "rust-state";

const RECORD_VERSION: u8 = 2;
const REVISION_HEADER: &[u8] = b"# ix settings revision: ";

/// Stamp a fresh comment that the npm configuration serializer will discard.
#[implements("FR-204-AC-9")]
pub(crate) fn stamp_revision(settings: &[u8]) -> io::Result<Vec<u8>> {
    let mut generation = [0_u8; 16];
    getrandom::fill(&mut generation).map_err(|error| io::Error::other(error.to_string()))?;
    let generation = hex::encode(generation);
    let settings = without_revision(settings).unwrap_or(settings);
    Ok([REVISION_HEADER, generation.as_bytes(), b"\n", settings].concat())
}

fn without_revision(settings: &[u8]) -> Option<&[u8]> {
    let (generation, tail) = settings
        .strip_prefix(REVISION_HEADER)?
        .split_at_checked(32)?;
    if !generation.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    tail.strip_prefix(b"\n")
}

/// A boolean setting that the npm `ix config set` stores as `true` for every nonempty text.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum CoercedSetting {
    /// Operator consent for telemetry.
    #[serde(rename = "telemetry.enabled")]
    Telemetry,
    /// The check for a newer version.
    #[serde(rename = "updateCheck.enabled")]
    UpdateCheck,
    /// Public routing of local services.
    #[serde(rename = "domain.enableExternal")]
    ExternalDomain,
}

impl CoercedSetting {
    /// All settings with this fault.
    pub const ALL: [Self; 3] = [Self::Telemetry, Self::UpdateCheck, Self::ExternalDomain];

    /// Namespace whose file stores the setting.
    #[must_use]
    pub const fn namespace(self) -> &'static str {
        match self {
            Self::Telemetry | Self::UpdateCheck => "core",
            Self::ExternalDomain => "local",
        }
    }

    /// Dot-notated field in the namespace.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Telemetry => "telemetry.enabled",
            Self::UpdateCheck => "updateCheck.enabled",
            Self::ExternalDomain => "domain.enableExternal",
        }
    }

    /// The command that stores and confirms `value`.
    #[must_use]
    pub fn command(self, value: bool) -> String {
        let namespace = match self {
            Self::Telemetry | Self::UpdateCheck => "",
            Self::ExternalDomain => "local ",
        };
        format!("ix config set {namespace}{} {value}", self.key())
    }

    /// Whether an edit of `key` to `raw` names a value for this setting.
    pub(crate) fn stated_by(self, key: &str, raw: &str) -> bool {
        let Some(rest) = self.key().strip_prefix(key) else {
            return false;
        };
        if rest.is_empty() {
            return true;
        }
        rest.strip_prefix('.').is_some_and(|rest| {
            serde_json::from_str::<Value>(raw).is_ok_and(|value| field(&value, rest).is_some())
        })
    }
}

/// The settings of one namespace that a document stores as a boolean `true`.
pub(crate) fn stored_true(namespace: NamespaceId, document: &Document) -> BTreeSet<CoercedSetting> {
    CoercedSetting::ALL
        .into_iter()
        .filter(|setting| {
            let Some((section, rest)) = setting.key().split_once('.') else {
                return false;
            };
            setting.namespace() == namespace.as_str()
                && document
                    .get(section)
                    .and_then(|section| field(section, rest))
                    == Some(&Value::Bool(true))
        })
        .collect()
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.')
        .try_fold(value, |value, part| value.get(part))
}

/// File name of a namespace's confirmation record in [`STATE_DIRECTORY`].
#[must_use]
pub fn confirmation_record(namespace: NamespaceId) -> String {
    format!("confirmed-{namespace}.json")
}

/// The settings that the operator confirmed, and the file state to which that applies.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    /// Modification time of the settings file, as whole seconds after the Unix epoch.
    modified_seconds: u64,
    modified_nanoseconds: u32,
    sha256: [u8; 32],
    settings: BTreeSet<CoercedSetting>,
}

fn since_epoch(modified: SystemTime) -> Option<Duration> {
    modified.duration_since(UNIX_EPOCH).ok()
}

pub(crate) fn encode_record(
    contents: &[u8],
    modified: SystemTime,
    settings: BTreeSet<CoercedSetting>,
) -> Result<Vec<u8>, ConfigError> {
    let modified =
        since_epoch(modified).ok_or(ConfigError::InvalidDeclaration("modification time"))?;
    let record = Record {
        version: RECORD_VERSION,
        modified_seconds: modified.as_secs(),
        modified_nanoseconds: modified.subsec_nanos(),
        sha256: Sha256::digest(contents).into(),
        settings,
    };
    let mut bytes = serde_json::to_vec(&record)
        .map_err(|_| ConfigError::InvalidDeclaration("confirmation record"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Settings confirmed for these exact bytes and modification time of a Rust revision.
#[implements("FR-204-AC-9")]
pub(crate) fn confirmed(
    record: &[u8],
    contents: &[u8],
    modified: SystemTime,
) -> BTreeSet<CoercedSetting> {
    serde_json::from_slice::<Record>(record)
        .ok()
        .filter(|record| {
            record.version == RECORD_VERSION
                && without_revision(contents).is_some()
                && since_epoch(modified).is_some_and(|modified| {
                    (record.modified_seconds, record.modified_nanoseconds)
                        == (modified.as_secs(), modified.subsec_nanos())
                })
                && record.sha256 == <[u8; 32]>::from(Sha256::digest(contents))
        })
        .map(|record| record.settings)
        .unwrap_or_default()
}

/// Reads the operator's explicit YAML consent from verified configuration bytes.
///
/// The caller supplies the protected contents of the settings file, the modification time
/// of the same open file and the protected contents of its confirmation record. General
/// settings coercions and project or environment precedence do not apply to this field.
#[must_use]
#[implements("FR-087-AC-2", "FR-204-AC-8")]
pub fn telemetry_opt_in(settings: &[u8], modified: SystemTime, record: &[u8]) -> bool {
    if !confirmed(record, settings, modified).contains(&CoercedSetting::Telemetry) {
        return false;
    }
    let Ok(document) = yaml_serde::from_slice::<yaml_serde::Value>(settings) else {
        return false;
    };
    let stored = document
        .get("telemetry")
        .and_then(|section| section.get("enabled"))
        .and_then(yaml_serde::Value::as_bool);
    stored == Some(true)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::{Duration, UNIX_EPOCH};

    use ix_trace_rs::trace;

    use super::{
        CoercedSetting as Setting, confirmed, encode_record, stamp_revision, telemetry_opt_in,
    };

    #[trace("FR-204-AC-8", "FR-204-AC-9", "FR-087-AC-2")]
    #[test]
    fn a_record_confirms_only_the_file_state_that_it_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let modified = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        let both = BTreeSet::from([Setting::Telemetry, Setting::UpdateCheck]);
        let npm = b"telemetry: { enabled: true }\n";
        let yes = stamp_revision(npm)?;
        let record = encode_record(&yes, modified, both.clone())?;
        assert_eq!(confirmed(&record, &yes, modified), both);
        assert!(telemetry_opt_in(&yes, modified, &record));
        let next = stamp_revision(&yes)?;
        let pending = encode_record(&next, modified, both.clone())?;
        assert!(telemetry_opt_in(&next, modified, &pending));
        assert!(!telemetry_opt_in(&yes, modified, &pending));
        assert!(!telemetry_opt_in(&next, modified, &record));
        assert!(!telemetry_opt_in(npm, modified, &record));
        let mut edited = yes.clone();
        edited.extend_from_slice(b"# a comment from another editor\n");
        assert!(!telemetry_opt_in(&edited, modified, &record));
        for other in [
            modified + Duration::from_nanos(1),
            modified + Duration::from_secs(1),
        ] {
            assert!(confirmed(&record, &yes, other).is_empty());
            assert!(!telemetry_opt_in(&yes, other, &record));
        }
        let unrelated = encode_record(&yes, modified, BTreeSet::from([Setting::UpdateCheck]))?;
        assert!(!telemetry_opt_in(&yes, modified, &unrelated));
        for settings in [
            &b"telemetry: { enabled: false }\n"[..],
            b"telemetry: { enabled: 'true' }\n",
            b"telemetry: [",
            b"telemetry: { enabled: true, enabled: true }\n",
            b"telemetry: { enabled: true }\ntelemetry: { enabled: true }\n",
        ] {
            let settings = stamp_revision(settings)?;
            let matching = encode_record(&settings, modified, both.clone())?;
            assert!(!telemetry_opt_in(&settings, modified, &matching));
        }
        let text = String::from_utf8_lossy(&record).into_owned();
        for malformed in [
            String::new(),
            text.replace("\"version\":2", "\"version\":1"),
            text.replace("\"version\":2", "\"version\":2,\"extra\":1"),
            text.replace("updateCheck.enabled", "unknown.setting"),
        ] {
            assert_ne!(malformed, text);
            assert!(confirmed(malformed.as_bytes(), &yes, modified).is_empty());
        }
        Ok(())
    }

    #[trace("FR-204-AC-9")]
    #[test]
    fn an_edit_states_a_setting_only_if_it_gives_its_value() {
        for (key, raw, stated) in [
            ("telemetry.enabled", "true", true),
            ("telemetry", r#"{"enabled":true}"#, true),
            ("telemetry", "{}", false),
            ("tele", r#"{"enabled":true}"#, false),
            ("theme", "dark", false),
        ] {
            assert_eq!(Setting::Telemetry.stated_by(key, raw), stated, "{key}");
        }
        assert!(!Setting::UpdateCheck.stated_by("updateCheck", r#"{"intervalHours":5}"#));
        assert!(!Setting::UpdateCheck.stated_by("updateCheck.intervalHours", "5"));
    }
}

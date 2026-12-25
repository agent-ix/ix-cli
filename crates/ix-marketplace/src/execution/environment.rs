// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::ffi::{OsStr, OsString};

use ix_trace_rs::implements;

const CONFIG_ROOT: &str = "IX_CONFIG_ROOT";

/// Session settings that a child needs to find programs, its user and its terminal.
const INHERITED: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "IX_THEME",
    "LANG",
    "LANGUAGE",
    "LC_*",
    "TZ",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    CONFIG_ROOT,
    #[cfg(windows)]
    "APPDATA",
    #[cfg(windows)]
    "COMSPEC",
    #[cfg(windows)]
    "LOCALAPPDATA",
    #[cfg(windows)]
    "PATHEXT",
    #[cfg(windows)]
    "PROGRAMDATA",
    #[cfg(windows)]
    "SYSTEMDRIVE",
    #[cfg(windows)]
    "SYSTEMROOT",
    #[cfg(windows)]
    "TEMP",
    #[cfg(windows)]
    "TMP",
    #[cfg(windows)]
    "USERNAME",
    #[cfg(windows)]
    "USERPROFILE",
];

/// Select the variables a module child may see from the host's environment.
///
/// `config_root` is the invocation's explicit root and replaces an inherited one.
/// `additional` names further variables that the host admits for the selected route. A name
/// that ends in `*` matches by prefix.
#[implements("FR-049-AC-9")]
pub fn child_environment(
    host: impl IntoIterator<Item = (OsString, OsString)>,
    config_root: Option<&OsStr>,
    additional: &[&str],
) -> Vec<(OsString, OsString)> {
    host.into_iter()
        .filter(|(name, _)| {
            INHERITED
                .iter()
                .chain(additional)
                .any(|allowed| matches_name(name, allowed))
                && !(config_root.is_some() && matches_name(name, CONFIG_ROOT))
        })
        .chain(config_root.map(|root| (CONFIG_ROOT.into(), root.to_owned())))
        .collect()
}

fn matches_name(name: &OsStr, allowed: &str) -> bool {
    let equal = |name: &OsStr, allowed: &str| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(allowed)
        } else {
            name == allowed
        }
    };
    match allowed.strip_suffix('*') {
        Some(prefix) => name
            .to_str()
            .and_then(|name| name.get(..prefix.len()))
            .is_some_and(|start| equal(OsStr::new(start), prefix)),
        None => equal(name, allowed),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use ix_trace_rs::trace;

    use super::child_environment;

    #[trace("FR-049-AC-9", "FR-201-AC-1")]
    #[test]
    fn allowlist_withholds_credentials_and_explicit_root_wins() {
        let host = [
            ("PATH", "/bin"),
            ("LC_TIME", "C"),
            ("IX_CONFIG_ROOT", "/inherited"),
            ("GITHUB_TOKEN", "sentinel"),
            ("PATH_EXTRA", "sentinel"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)));
        let expected = |root: &str| {
            [("PATH", "/bin"), ("LC_TIME", "C"), ("IX_CONFIG_ROOT", root)]
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .to_vec()
        };
        assert_eq!(
            child_environment(host.clone(), None, &[]),
            expected("/inherited")
        );
        assert_eq!(
            child_environment(host.clone(), Some(OsStr::new("/explicit")), &[]),
            expected("/explicit")
        );
        let mut admitted = expected("/inherited");
        admitted.push(("PATH_EXTRA".into(), "sentinel".into()));
        for pattern in ["PATH_EXTRA", "PATH_*"] {
            assert_eq!(child_environment(host.clone(), None, &[pattern]), admitted);
        }
        assert_eq!(
            child_environment(host, None, &["PATH_EXTRA_*", "PATH_EXTR"]),
            expected("/inherited")
        );
    }
}

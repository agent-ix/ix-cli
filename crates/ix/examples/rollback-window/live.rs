// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Resolve the fixture through the enrolled scope and its published generation.

use super::*;

#[implements("FR-214-AC-5", "FR-214-AC-11")]
pub(super) fn generation(state: &Path, project: Option<&Path>) -> Test<(PathBuf, Value)> {
    let root = state.canonicalize()?;
    let project = project.map(Path::canonicalize).transpose()?;
    let expected = json!({"root": root, "project": project});
    let lifecycle = root.join("module-lifecycle/v1");
    let mut selected = None;
    for entry in lifecycle.join("enrolled").read_dir()? {
        let entry = entry?;
        let scope: Value = serde_json::from_slice(&fs::read(entry.path())?)?;
        if scope == expected && selected.replace(entry.file_name()).is_some() {
            return Err("duplicate scope enrollment".into());
        }
    }
    let directory = lifecycle
        .join("scopes")
        .join(selected.ok_or("missing enrollment")?);
    let pointer: Value = serde_json::from_slice(&fs::read(directory.join("current.json"))?)?;
    let id = pointer
        .get("id")
        .and_then(Value::as_u64)
        .ok_or("missing current ID")?;
    let path = directory.join("generations").join(format!("{id}.json"));
    let current: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(current.get("scope"), Some(&expected));
    assert_eq!(current.get("id"), Some(&json!(id)));
    Ok((path, current))
}

/// Resolve precisely one active binding, then match its full scoped receipt ID.
#[implements("FR-214-AC-5", "FR-214-AC-11")]
pub(super) fn demo_receipt(current: &Value) -> Test<usize> {
    let mut active = current
        .get("active")
        .and_then(Value::as_array)
        .ok_or("missing active bindings")?
        .iter()
        .filter(|row| row.get("module").and_then(Value::as_str) == Some(DEMO));
    let binding = active.next().ok_or("demo is inactive")?;
    assert!(active.next().is_none(), "ambiguous demo activation");
    let id = binding
        .get("receipt")
        .filter(|value| value.is_object())
        .ok_or("missing receipt ID")?;
    let mut matches = current
        .get("receipts")
        .and_then(Value::as_array)
        .ok_or("missing receipts")?
        .iter()
        .enumerate()
        .filter(|(_, row)| row.get("id") == Some(id));
    let (index, row) = matches.next().ok_or("active receipt missing")?;
    assert!(matches.next().is_none(), "duplicate receipt ID");
    assert_eq!(
        row.pointer("/artifact/module").and_then(Value::as_str),
        Some(DEMO)
    );
    Ok(index)
}

#[implements("FR-214-AC-5")]
pub(super) fn damage_verification(current: &mut Value) -> Test {
    let index = demo_receipt(current)?;
    let verification = current
        .get_mut("receipts")
        .and_then(|rows| rows.get_mut(index))
        .and_then(|row| row.get_mut("verification"))
        .ok_or("missing verification")?;
    assert!(verification.is_u64(), "expected a valid trust decision");
    *verification = Value::Null;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    #[test]
    #[trace("FR-214-AC-5", "FR-214-AC-11")]
    fn damage_follows_the_selected_scope_generation_and_active_receipt() -> Test {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let project = root.join("project");
        fs::create_dir(&project)?;
        let lifecycle = root.join("module-lifecycle/v1");
        fs::create_dir_all(lifecycle.join("enrolled"))?;
        let old = json!({"scope":[1],"generation":1,"index":0});
        let active = json!({"scope":[1],"generation":2,"index":0});
        for (key, scope) in [
            ("user", json!({"root":root,"project":null})),
            ("project", json!({"root":root,"project":project})),
        ] {
            fs::write(lifecycle.join("enrolled").join(key), scope.to_string())?;
            let directory = lifecycle.join("scopes").join(key);
            let files = directory.join("generations");
            fs::create_dir_all(&files)?;
            fs::write(directory.join("current.json"), br#"{"id":3}"#)?;
            let retained = json!({"id":1,"scope":scope,"active":[{"module":DEMO,"receipt":old}],
            "receipts":[{"artifact":{"module":DEMO},"id":old,"verification":5}]});
            fs::write(files.join("1.json"), retained.to_string())?;
            let live = json!({"id":3,"scope":scope,"active":[{"module":DEMO,"receipt":active}],
            "receipts":[{"artifact":{"module":DEMO},"id":old,"verification":5},
            {"artifact":{"module":DEMO},"id":active,"verification":7}]});
            fs::write(files.join("3.json"), live.to_string())?;
        }
        let before = snapshot(&root)?;
        let (path, mut current) = generation(&root, None)?;
        assert_eq!(path, lifecycle.join("scopes/user/generations/3.json"));
        let (other, _) = generation(&root, Some(&project))?;
        assert_eq!(other, lifecycle.join("scopes/project/generations/3.json"));
        damage_verification(&mut current)?;
        assert_eq!(current.pointer("/receipts/0/verification"), Some(&json!(5)));
        assert_eq!(
            current.pointer("/receipts/1/verification"),
            Some(&Value::Null)
        );
        fs::write(&path, serde_json::to_vec(&current)?)?;
        let mut expected = before;
        expected.insert(
            path.strip_prefix(&root)?.to_owned(),
            Evidence::Bytes(fs::read(path)?),
        );
        assert_eq!(snapshot(&root)?, expected);
        Ok(())
    }
}

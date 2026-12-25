// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Inert `cookiecutter` and `gh` doubles selected by the invoked file name.
//!
//! Each start appends its name, arguments and environment variable names to `calls`
//! beside the directory that holds the double.

use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let program = std::env::current_exe()?;
    let calls = program
        .parent()
        .and_then(Path::parent)
        .ok_or("no fixture directory")?
        .join("calls");
    let program = program
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("no program name")?;
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let variables: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    let call = json!([program, arguments, variables]);
    writeln!(
        OpenOptions::new().create(true).append(true).open(calls)?,
        "{call}"
    )?;
    println!("{program} progress");
    if std::env::var("IX_TEST_FAIL").is_ok_and(|failing| failing == program) {
        return Err("requested failure".into());
    }
    if program == "cookiecutter" {
        render(&arguments)?;
    }
    Ok(())
}

/// Entries of `cookiecutter.json` in file order, which is their evaluation order.
struct Declaration(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Declaration {
    fn deserialize<D: Deserializer<'de>>(source: D) -> std::result::Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Declaration;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a cookiecutter declaration")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Declaration(entries))
            }
        }
        source.deserialize_map(Entries)
    }
}

/// Declared variables with their final text.
struct Variables(Vec<(String, String)>);

impl Variables {
    /// Evaluates the declaration. As in Cookiecutter, an argument replaces a declared
    /// variable and is ignored when the template does not declare it.
    fn evaluate(template: &Path, arguments: &[(&str, &str)]) -> Result<Self> {
        let source = fs::read_to_string(template.join("cookiecutter.json"))?;
        let Declaration(entries) = serde_json::from_str(&source)?;
        let mut variables = Self(Vec::new());
        for (name, value) in entries {
            if name.starts_with('_') {
                continue;
            }
            let text = arguments
                .iter()
                .find(|(argument, _)| *argument == name)
                .map(|(_, text)| *text)
                .or_else(|| value.as_str())
                .ok_or("only text variables are supported")?;
            let text = variables.expand(text)?;
            variables.0.push((name, text));
        }
        Ok(variables)
    }

    /// Replaces each `{{ cookiecutter.<name>|<filter> }}` and refuses an undeclared name.
    fn expand(&self, mut text: &str) -> Result<String> {
        let mut expanded = String::new();
        while let Some((before, rest)) = text.split_once("{{") {
            let (expression, after) = rest.split_once("}}").ok_or("an open expression")?;
            let mut parts = expression.split('|').map(str::trim);
            let name = parts
                .next()
                .and_then(|name| name.strip_prefix("cookiecutter."))
                .ok_or("an unsupported expression")?;
            let (_, value) = self
                .0
                .iter()
                .find(|(declared, _)| declared == name)
                .ok_or_else(|| format!("undefined variable {name}"))?;
            let mut value = value.clone();
            for filter in parts {
                value = apply(filter, &value)?;
            }
            expanded.push_str(before);
            expanded.push_str(&value);
            text = after;
        }
        expanded.push_str(text);
        Ok(expanded)
    }
}

fn apply(filter: &str, value: &str) -> Result<String> {
    if filter == "lower" {
        return Ok(value.to_lowercase());
    }
    let (from, to) = filter
        .strip_prefix("replace('")
        .and_then(|filter| filter.strip_suffix("')"))
        .and_then(|arguments| arguments.split_once("', '"))
        .ok_or_else(|| format!("unsupported filter {filter}"))?;
    Ok(value.replace(from, to))
}

fn render(arguments: &[String]) -> Result<()> {
    let [template, no_input, output_flag, output, name, org] = arguments else {
        return Err("unexpected cookiecutter arguments".into());
    };
    if no_input != "--no-input" || output_flag != "--output-dir" {
        return Err("unexpected cookiecutter options".into());
    }
    let template = Path::new(template);
    let variables = Variables::evaluate(
        template,
        &[
            (
                "project_name",
                name.strip_prefix("project_name=").ok_or("project_name")?,
            ),
            ("org", org.strip_prefix("org=").ok_or("org")?),
        ],
    )?;
    let output = Path::new(output);
    let mut generated = None;
    for entry in fs::read_dir(template)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().contains("{{") {
            generated = Some(copy(&entry.path(), output, &variables)?);
        }
    }
    let generated = generated.ok_or("no project directory")?;
    match std::env::var("IX_TEST_RENDER").as_deref() {
        Ok("second") => fs::create_dir(output.join("second"))?,
        Ok("none") => fs::remove_dir_all(&generated)?,
        Ok("file") => {
            fs::remove_dir_all(&generated)?;
            fs::write(&generated, "file")?;
        }
        #[cfg(unix)]
        Ok("link") => {
            fs::remove_dir_all(&generated)?;
            std::os::unix::fs::symlink(template, &generated)?;
        }
        Ok("hidden") => fs::rename(&generated, output.join(".hidden"))?,
        Ok("repository") => fs::create_dir(generated.join(".git"))?,
        Ok("occupy") => {
            let destination = output
                .parent()
                .ok_or("no output directory")?
                .join(generated.file_name().ok_or("no project name")?);
            fs::create_dir(&destination)?;
            fs::write(destination.join("theirs"), "kept")?;
        }
        _ => {}
    }
    Ok(())
}

fn copy(source: &Path, parent: &Path, variables: &Variables) -> Result<PathBuf> {
    let name = source.file_name().ok_or("no file name")?.to_string_lossy();
    let destination = parent.join(variables.expand(&name)?);
    if source.is_dir() {
        fs::create_dir(&destination)?;
        for entry in fs::read_dir(source)? {
            copy(&entry?.path(), &destination, variables)?;
        }
    } else {
        fs::write(
            &destination,
            variables.expand(&fs::read_to_string(source)?)?,
        )?;
        fs::set_permissions(&destination, source.metadata()?.permissions())?;
    }
    Ok(destination)
}

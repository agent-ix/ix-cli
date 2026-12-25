// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Inert `cookiecutter` and `gh` doubles selected by the invoked file name.
//!
//! Each start appends its name, directory and arguments to `IX_TEST_CALLS`.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args();
    let program = PathBuf::from(arguments.next().ok_or("no program name")?);
    let program = program
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("no program name")?
        .to_owned();
    let arguments: Vec<_> = arguments.collect();
    let calls = std::env::var_os("IX_TEST_CALLS").ok_or("IX_TEST_CALLS is required")?;
    let call = json!([program, std::env::current_dir()?, arguments]);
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

fn render(arguments: &[String]) -> Result<(), Box<dyn Error>> {
    let [template, no_input, output_flag, output, name, org] = arguments else {
        return Err("unexpected cookiecutter arguments".into());
    };
    if no_input != "--no-input" || output_flag != "--output-dir" {
        return Err("unexpected cookiecutter options".into());
    }
    let name = name.strip_prefix("project_name=").ok_or("project_name")?;
    let org = org.strip_prefix("org=").ok_or("org")?;
    let slug = name.to_lowercase().replace(' ', "-");
    let variables = [
        ("{{ cookiecutter.project_slug }}", slug.as_str()),
        ("{{ cookiecutter.project_name }}", name),
        ("{{ cookiecutter.org }}", org),
    ];
    let expand = |text: &str| {
        variables
            .iter()
            .fold(text.to_owned(), |text, (variable, value)| {
                text.replace(variable, value)
            })
    };
    let output = Path::new(output);
    for entry in fs::read_dir(template)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().contains("{{") {
            copy(&entry.path(), output, &expand)?;
        }
    }
    let generated = output.join(&slug);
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
            let destination = output.parent().ok_or("no output directory")?.join(&slug);
            fs::create_dir(&destination)?;
            fs::write(destination.join("theirs"), "kept")?;
        }
        _ => {}
    }
    Ok(())
}

fn copy(
    source: &Path,
    parent: &Path,
    expand: &dyn Fn(&str) -> String,
) -> Result<(), Box<dyn Error>> {
    let name = source.file_name().ok_or("no file name")?.to_string_lossy();
    let destination = parent.join(expand(&name));
    if source.is_dir() {
        fs::create_dir(&destination)?;
        for entry in fs::read_dir(source)? {
            copy(&entry?.path(), &destination, expand)?;
        }
    } else {
        fs::write(&destination, expand(&fs::read_to_string(source)?))?;
        fs::set_permissions(&destination, source.metadata()?.permissions())?;
    }
    Ok(())
}

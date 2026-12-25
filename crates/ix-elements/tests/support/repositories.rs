// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local Git origins that stand in for `https://github.com/`, and tool doubles.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// Declaration and project directory of a minimal template.
pub const TEMPLATE: [(&str, &str); 3] = [
    (
        "cookiecutter.json",
        r#"{
    "project_name": "Demo",
    "project_slug": "{{ cookiecutter.project_name|lower|replace(' ', '-') }}",
    "org": "agent-ix"
}"#,
    ),
    (
        "{{ cookiecutter.project_slug }}/README.md",
        "# {{ cookiecutter.project_name }} by {{ cookiecutter.org }}\n",
    ),
    ("spec/spec.md", "---\ncomponent_type: template\n---\n"),
];

pub struct Repositories {
    root: TempDir,
    environment: Vec<(&'static str, OsString)>,
}

impl Repositories {
    /// `example` names the tool double built for the calling package.
    pub fn new(example: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let tests = std::env::current_exe().unwrap();
        let double = tests
            .parent()
            .unwrap()
            .with_file_name("examples")
            .join(example);
        for name in ["cookiecutter", "gh"] {
            fs::copy(&double, bin.join(name)).unwrap();
        }
        // Cookiecutter writes a replay file below the home directory.
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let origins = root.path().join("origins");
        fs::create_dir(&origins).unwrap();
        let config = root.path().join("gitconfig");
        fs::write(
            &config,
            format!(
                "[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n[user]\n\tname = Fixture\n\temail = fixture@example.test\n",
                origins.display()
            ),
        )
        .unwrap();
        let path = std::env::join_paths([bin].into_iter().chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        Self {
            root,
            environment: vec![
                ("PATH", path),
                ("GIT_CONFIG_GLOBAL", config.into()),
                ("GIT_CONFIG_NOSYSTEM", "1".into()),
                ("HOME", home.into()),
            ],
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    pub fn environment(&self) -> &[(&'static str, OsString)] {
        &self.environment
    }

    /// Commits `files` as the whole content of `<owner>/<name>` and returns the commit.
    pub fn commit(&self, repository: &str, files: &[(&str, &str)]) -> String {
        let work = self.origin(repository);
        if work.exists() {
            for entry in fs::read_dir(&work).unwrap() {
                let path = entry.unwrap().path();
                if path.ends_with(".git") {
                    continue;
                }
                if path.is_dir() {
                    fs::remove_dir_all(path).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
        } else {
            fs::create_dir_all(&work).unwrap();
            self.git(&work, &["init", "--quiet", "--initial-branch=main"]);
        }
        for (path, content) in files {
            let path = work.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        self.commit_all(repository)
    }

    /// Commits the current files of an origin, including links and modes.
    pub fn commit_all(&self, repository: &str) -> String {
        let work = self.origin(repository);
        self.git(&work, &["add", "--all"]);
        self.git(
            &work,
            &["commit", "--quiet", "--allow-empty", "--message=fixture"],
        );
        self.git(&work, &["rev-parse", "HEAD"])
    }

    pub fn origin(&self, repository: &str) -> PathBuf {
        self.path("origins").join(repository)
    }

    /// Makes every repository unreachable.
    pub fn disconnect(&self) {
        fs::remove_dir_all(self.path("origins")).unwrap();
    }

    pub fn git(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// Arguments of every start of one double.
    pub fn calls(&self, program: &str) -> Vec<Vec<String>> {
        self.starts(program)
            .map(|(arguments, _)| arguments)
            .collect()
    }

    /// Names of the environment variables that every start of one double received.
    pub fn variables(&self, program: &str) -> Vec<Vec<String>> {
        self.starts(program)
            .map(|(_, variables)| variables)
            .collect()
    }

    fn starts(&self, program: &str) -> impl Iterator<Item = (Vec<String>, Vec<String>)> {
        let log = fs::read_to_string(self.path("calls")).unwrap_or_default();
        let starts: Vec<(String, Vec<String>, Vec<String>)> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        starts
            .into_iter()
            .filter(move |(name, ..)| name == program)
            .map(|(_, arguments, variables)| (arguments, variables))
    }
}

/// Names of the entries directly below a directory, or nothing when it is absent.
pub fn entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

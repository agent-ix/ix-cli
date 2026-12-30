// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Publication with a script as npm. No test contacts a registry.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_dist::Code;
use ix_dist::release::{Package, check, publish};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256, Sha512};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const REGISTRY: &str = "--@agent-ix:registry=https://registry.npmjs.org/";
const PLATFORM: &str = "ix-linux-x64";
const LAUNCHER: &str = "ix";

/// An approved candidate with one platform, and an npm whose registry is a directory.
struct Fixture(TempDir);

impl Fixture {
    fn new() -> TestResult<Self> {
        let fixture = Self(tempfile::tempdir()?);
        fs::create_dir(fixture.path("candidate"))?;
        fs::create_dir(fixture.path("registry"))?;
        let mut packages = Vec::new();
        for name in [PLATFORM, LAUNCHER] {
            let file = format!("{name}.tgz");
            let manifest = json!({"name": format!("@agent-ix/{name}"), "version": "1.0.0"});
            fs::create_dir_all(fixture.path("package"))?;
            fs::write(fixture.path("package/package.json"), manifest.to_string())?;
            let packed = Command::new("tar")
                .arg("-czf")
                .arg(fixture.path("candidate").join(&file))
                .arg("-C")
                .arg(fixture.0.path())
                .arg("package/package.json")
                .status()?;
            assert!(packed.success());
            let digest = Sha256::digest(fs::read(fixture.path("candidate").join(&file))?);
            packages.push(json!({"file": file, "sha256": hex::encode(digest)}));
        }
        fixture.manifest(&json!({
            "source_availability": {"approved": "https://tracker.example.test/decision"},
            "previous": {"tag": "v0.12.1", "revision": "aa"},
            "platforms": [],
            "npm": packages,
        }))?;
        // `registry/<name>` holds the integrity of a package that was staged and approved.
        fixture.npm(&format!(
            r#"case "$1" in
view) name=${{2#@agent-ix/}}; name=${{name%@1.0.0}}
  if [ -f '{registry}'/"$name" ]; then echo "\"$(cat '{registry}'/"$name")\""
  else echo '{{"error":{{"code":"E404"}}}}'; exit 1; fi ;;
stage) [ "$2" = publish ] || exit 1
  name=$(basename "$3" .tgz); [ ! -f '{registry}'/"refuse-$name" ] || exit 1
  printf 'sha512-%s' "$(openssl dgst -sha512 -binary "$3" | openssl base64 -A)" > '{registry}'/"$name" ;;
esac"#,
            registry = fixture.path("registry").display(),
        ))?;
        Ok(fixture)
    }

    fn path(&self, location: &str) -> PathBuf {
        self.0.path().join(location)
    }

    fn manifest(&self, candidate: &Value) -> TestResult {
        Ok(fs::write(
            self.path("candidate/candidate.json"),
            candidate.to_string(),
        )?)
    }

    fn npm(&self, body: &str) -> TestResult {
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n",
            self.path("calls").display()
        );
        // Another process writes the script, so no test holds a write handle of it.
        fs::write(self.path("script"), script)?;
        fs::set_permissions(self.path("script"), fs::Permissions::from_mode(0o755))?;
        let status = Command::new("cp")
            .arg(self.path("script"))
            .arg(self.path("npm"))
            .status()?;
        assert!(status.success());
        Ok(())
    }

    /// The uploads since the last call, as the arguments of npm.
    fn uploads(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.path("calls")).unwrap_or_default();
        let _ = fs::remove_file(self.path("calls"));
        calls
            .lines()
            .filter(|call| !call.starts_with("view "))
            .map(str::to_owned)
            .collect()
    }

    fn upload(&self, name: &str) -> TestResult<String> {
        let directory = self.path("candidate").canonicalize()?;
        Ok(format!(
            "stage publish {}/{name}.tgz --access public --tag next --provenance=false {REGISTRY}",
            directory.display()
        ))
    }

    fn check(&self) -> Result<Vec<Package>, ix_dist::Error> {
        check(&self.path("candidate"), &self.path("npm"))
    }

    fn publish(&self) -> Result<Vec<Package>, ix_dist::Error> {
        publish(&self.path("candidate"), &self.path("npm"))
    }

    #[track_caller]
    fn uploads_nothing(&self, expected: Code) {
        assert_eq!(self.check().err().map(|error| error.code()), Some(expected));
        assert_eq!(
            self.publish().err().map(|error| error.code()),
            Some(expected)
        );
        assert_eq!(self.uploads(), [""; 0]);
    }
}

#[test]
#[trace("FR-214-AC-14")]
fn the_platform_package_is_uploaded_before_the_launcher_and_only_once() -> TestResult {
    let fixture = Fixture::new()?;
    let state = |packages: Vec<Package>| -> Vec<(String, bool)> {
        packages
            .into_iter()
            .map(|package| (package.name, package.published))
            .collect()
    };
    let named =
        |published| [PLATFORM, LAUNCHER].map(|name| (format!("@agent-ix/{name}"), published));
    assert_eq!(state(fixture.check()?), named(false));
    assert_eq!(fixture.uploads(), [""; 0]);

    // The first upload succeeds and the launcher fails, so nobody gets half a release.
    let stop = fixture.path("registry").join(format!("refuse-{LAUNCHER}"));
    fs::write(&stop, "")?;
    let failed = fixture.publish().err().ok_or("the launcher was refused")?;
    assert_eq!(failed.code(), Code::Registry);
    assert_eq!(
        fixture.uploads(),
        [fixture.upload(PLATFORM)?, fixture.upload(LAUNCHER)?]
    );
    fs::remove_file(stop)?;

    assert_eq!(state(fixture.publish()?), named(false)[1..]);
    assert_eq!(fixture.uploads(), [fixture.upload(LAUNCHER)?]);
    assert_eq!(fixture.publish()?, []);
    assert_eq!(state(fixture.check()?), named(true));
    assert_eq!(fixture.uploads(), [""; 0]);
    Ok(())
}

#[test]
#[trace("FR-214-AC-14")]
fn a_failed_platform_upload_keeps_the_launcher_back() -> TestResult {
    let fixture = Fixture::new()?;
    let stop = fixture.path("registry").join(format!("refuse-{PLATFORM}"));
    fs::write(stop, "")?;
    let failed = fixture.publish().err().ok_or("the platform was refused")?;
    assert_eq!(failed.code(), Code::Registry);
    assert_eq!(fixture.uploads(), [fixture.upload(PLATFORM)?]);
    Ok(())
}

#[test]
#[trace("FR-214-AC-14", "FR-057-AC-4")]
fn an_unapproved_changed_or_conflicting_candidate_uploads_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let manifest = fixture.path("candidate/candidate.json");
    let approved: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    let mut pending = approved.clone();
    *pending
        .pointer_mut("/source_availability")
        .ok_or("no availability")? = json!("pending");
    fixture.manifest(&pending)?;
    fixture.uploads_nothing(Code::Approval);
    fixture.manifest(&approved)?;

    // The launcher is the last package, and it is refused before the first upload.
    let launcher = fixture.path("candidate").join(format!("{LAUNCHER}.tgz"));
    let bytes = fs::read(&launcher)?;
    fs::write(&launcher, [&bytes[..], b"x"].concat())?;
    fixture.uploads_nothing(Code::Mismatch);
    fs::write(&launcher, &bytes)?;

    let published = fixture.path("registry").join(LAUNCHER);
    let other = STANDARD.encode(Sha512::digest(b"other contents"));
    fs::write(&published, format!("sha512-{other}"))?;
    fixture.uploads_nothing(Code::Mismatch);
    fs::remove_file(published)?;

    for answer in [
        r#"echo '{"error":{"code":"ECONNREFUSED"}}'; exit 1"#,
        "exit 1",
        "exit 0",
    ] {
        fixture.npm(answer)?;
        fixture.uploads_nothing(Code::Registry);
    }
    fs::remove_file(Path::new(&fixture.path("npm")))?;
    fixture.uploads_nothing(Code::Storage);
    Ok(())
}

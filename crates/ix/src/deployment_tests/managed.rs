// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Only the test systems can choose a temporary policy directory.
use super::*;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

const PROFILE: &str = "agent-ix/stack:development";
fn policy(digest: &ArtifactDigest) -> String {
    format!(
        r#"schema = 1
[profiles."{PROFILE}"]
digest = "{}"
namespace = "apps"
tag = "v1"
[profiles."{PROFILE}".settings]
"global.imageRegistry" = "ghcr.io/agent-ix"
"features.manualExport" = "false"
"#,
        digest.as_str()
    )
}

fn request(fixture: &Fixture, options: &[&str]) -> Ran {
    let args = fixture.parse(&[&["local", "up"][..], options].concat())?;
    Ok(Streams::capture(|output| {
        super::super::run(fixture, &args, output)
    }))
}

#[test]
#[trace("FR-181-AC-12")]
fn managed_profile_rejects_unsafe_policy_and_alternate_routes() -> Test {
    let fixture = Arc::new(Fixture::new()?);
    let dir = fixture.root.path().join("managed");
    assert!(fixture.up_policy()?.is_none());
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    assert!(fixture.up_policy().is_err());
    let path = dir.join("local-up.toml");
    symlink("missing", &path)?;
    assert!(fixture.up_policy().is_err());
    fs::remove_file(&path)?;
    for text in [
        "schema = 2\n[profiles]",
        "schema = 1\nunknown = true\n[profiles]",
        "broken",
    ] {
        fs::write(&path, text)?;
        assert!(fixture.up_policy().is_err());
    }
    fs::write(&path, "schema = 1\n[profiles]\n")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    assert!(fixture.up_policy().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    let uid = dir.metadata()?.uid();
    assert!(super::super::managed::load(&dir, uid.wrapping_add(1)).is_err());
    for args in [
        &["--server", "agent-ix/stack:api"][..],
        &["--bundle", "agent-ix/stack:full"],
        &["--profile", PROFILE],
        &["demo"],
        &["--from-source", "demo"],
    ] {
        assert!(request(&fixture, args)?.0.is_err());
    }
    assert_eq!(
        fixture.operate("ix.local.up", &json!({"services":["demo"]}), None)?,
        Err(BrokerFailure::OperationFailed)
    );
    assert_eq!(fixture.reached(), 0);
    Ok(())
}

#[test]
#[trace("FR-181-AC-12", "FR-181-AC-13")]
fn managed_profile_restart_and_administrator_recovery() -> Test {
    let fixture = Fixture::new()?;
    let (_, digest) = install_profile(&fixture)?;
    let dir = fixture.root.path().join("managed");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    let path = dir.join("local-up.toml");
    let approved = policy(&digest);
    let restart = |expected: &str| -> Test {
        let child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "deployment::tests::managed::policy_child",
                "--test-threads=1",
            ])
            .env("TEST_MANAGED_DIRECTORY", &dir)
            .env("TEST_EXPECT_POLICY", expected)
            .env("IX_IMAGE_REGISTRY", "ghcr.io/agent-ix")
            .output()?;
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{child:?}"
        );
        Ok(())
    };
    fs::write(&path, &approved)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    restart("approved")?;
    fs::write(&path, "schema = 1\n[profiles]\n")?;
    restart("denied")?;
    restart("denied")?;
    fs::write(
        &path,
        approved.replace(digest.as_str(), &format!("sha256:{}", "0".repeat(64))),
    )?;
    restart("denied")?;
    fs::write(&path, approved.replace("ghcr.io/agent-ix", "other.invalid"))?;
    restart("denied")?;
    fs::write(&path, approved)?;
    restart("approved")
}

#[test]
#[ignore = "child of managed_profile_restart_and_administrator_recovery"]
#[trace("FR-181-AC-13")]
fn policy_child() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.policy_dir = Some(
        std::env::var_os("TEST_MANAGED_DIRECTORY")
            .ok_or("no policy directory")?
            .into(),
    );
    install_profile(&fixture)?;
    let options = ["--profile", PROFILE, "--plan"];
    let approved = std::env::var("TEST_EXPECT_POLICY")? == "approved";
    let (result, _, _) = request(&fixture, &options)?;
    assert_eq!(result.is_ok(), approved, "{result:?}");
    if approved {
        {
            let calls = locked(&fixture.host.calls);
            let templates: Vec<_> = calls.iter().filter(|c| c.contains(" template ")).collect();
            assert_eq!(templates.len(), 2, "{calls:?}");
            for call in templates {
                assert!(
                    call.contains("features.manualExport=false")
                        && call.contains("ix-service.image.tag=v1")
                        && call.contains("--namespace apps")
                        && !call.contains("global.hostMounts"),
                    "{call}"
                );
            }
        }
        let args = fixture.parse(&["local", "up", "--profile", PROFILE])?;
        let selection = Selected::deployment(&fixture, &args)?;
        let rule = selection.rule.ok_or("no rule")?;
        assert_eq!(rule.settings["features.manualExport"], "false");
        assert_eq!(rule.tag, "v1");
        for extra in [
            &["--tag", "v2"][..],
            &["--namespace", "other"],
            &["--exclude-tag", "ui"],
            &["--project"],
            &["--expose"],
        ] {
            assert!(
                request(&fixture, &[&options[..], extra].concat())?
                    .0
                    .is_err()
            );
        }
        assert!(
            request(
                &fixture,
                &["--profile", "agent-ix/stack:alternate", "--plan"]
            )?
            .0
            .is_err()
        );
        let values = fixture.root.path().join("config/values.d");
        fs::create_dir_all(&values)?;
        let site = values.join("api.yaml");
        fs::write(&site, "features:\n  manualExport: true\n")?;
        assert!(request(&fixture, &options)?.0.is_err());
        assert!(up_profile(&fixture)?.0.is_err());
        fs::remove_file(site)?;
    }
    assert!(fixture.api.take_writes().is_empty());
    let (status, stdout, stderr) = up_profile(&fixture)?;
    assert_eq!(status.is_ok(), approved, "{status:?} {stdout} {stderr}");
    assert_eq!(fixture.api.take_writes().is_empty(), !approved);
    Ok(())
}

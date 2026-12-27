// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Only the test systems can choose a temporary policy directory.
use super::*;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

const PROFILE: &str = "agent-ix/stack:development";
fn policy(fixture: &Fixture, digest: &ArtifactDigest) -> Result<String, Box<dyn Error>> {
    let hash = |name: &str| {
        fs::read(fixture.root.path().join("profile").join(name)).map(|bytes| sha256(&bytes))
    };
    Ok(format!(
        r#"schema = 1
[profiles."{PROFILE}"]
digest = "{}"
namespace = "apps"
tag = "v1"
[profiles."{PROFILE}".settings]
"global.imageRegistry" = "ghcr.io/agent-ix"
"features.manualExport" = "false"
[profiles."{PROFILE}".servers.api]
chart = "{}"
defaults = "{}"
[profiles."{PROFILE}".servers.store]
chart = "{}"
defaults = "{}"
"#,
        digest.as_str(),
        hash("charts/api.tgz")?,
        hash("defaults/api.yaml")?,
        hash("charts/store.tgz")?,
        hash("defaults/store.yaml")?
    ))
}

fn request(fixture: &Fixture, options: &[&str]) -> Ran {
    let args = fixture.parse(&[&["local", "up"][..], options].concat())?;
    Ok(Streams::capture(|output| {
        super::super::run_observed(fixture, &args, output, &mut |_| {})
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
    let approved = policy(&fixture, &digest)?;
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
    for key in ["chart", "defaults"] {
        let changed: toml::Table = toml::from_str(&approved)?;
        let old = ["profiles", PROFILE, "servers", "api"]
            .into_iter()
            .try_fold(&changed, |table, name| table.get(name)?.as_table())
            .and_then(|server| server.get(key)?.as_str())
            .ok_or("no approved digest")?;
        fs::write(
            &path,
            approved.replace(old, &format!("sha256:{}", "f".repeat(64))),
        )?;
        restart("denied")?;
    }
    fs::write(&path, approved)?;
    restart("approved")
}

#[test]
#[ignore = "child of managed_profile_restart_and_administrator_recovery"]
fn policy_child() -> Test {
    let mut fixture = Fixture::new()?;
    let directory = std::path::PathBuf::from(
        std::env::var_os("TEST_MANAGED_DIRECTORY").ok_or("no policy directory")?,
    );
    let config = directory.with_file_name("config");
    fixture.policy_dir = Some(directory);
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
        let (selection, _, _) =
            Streams::capture(|output| Selected::deployment(&fixture, &args, output));
        let selection = selection?;
        let rule = selection.rule.ok_or("no rule")?;
        assert_eq!(
            rule.settings
                .get("features.manualExport")
                .map(String::as_str),
            Some("false")
        );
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
        let values = config.join("values.d");
        fs::create_dir_all(&values)?;
        let site = values.join("api.yaml");
        fs::write(&site, "features:\n  manualExport: true\n")?;
        assert!(request(&fixture, &options)?.0.is_err());
        assert!(up_profile(&fixture)?.0.is_err());
        fs::remove_file(site)?;
    }
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    let (status, stdout, stderr) = up_profile(&fixture)?;
    assert_eq!(status.is_ok(), approved, "{status:?} {stdout} {stderr}");
    assert_eq!(fixture.api.take_writes().is_empty(), !approved);
    if approved {
        let calls = locked(&fixture.host.calls);
        let upgrades: Vec<_> = calls.iter().filter(|s| s.contains(" upgrade ")).collect();
        assert_eq!(upgrades.len(), 2, "{calls:?}");
        assert!(
            upgrades
                .iter()
                .all(|call| call.contains("features.manualExport=false")
                    && call.contains("ix-service.image.tag=v1")
                    && call.contains("--namespace apps"))
        );
    }
    Ok(())
}

#[test]
#[trace("FR-181-AC-13")]
fn managed_profile_refuses_app_release_outside_workload_namespace() -> Test {
    let fixture = Fixture::new()?;
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, text) in [
        (
            "api/Chart.yaml",
            "apiVersion: v2\nname: api\nversion: 1.0.0\nannotations:\n  org.agent-ix.deployable: app\n  org.agent-ix.namespace: foreign\n  org.agent-ix.tags: core\ndependencies:\n  - name: child\n    version: 1.0.0\n",
        ),
        (
            "api/charts/child/Chart.yaml",
            "apiVersion: v2\nname: child\nversion: 1.0.0\n",
        ),
        ("api/charts/child/templates/main.yaml", CONFIG),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len().try_into()?);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, path, text.as_bytes())?;
    }
    let (_, digest) = install_profile_with(&fixture, Some(archive.into_inner()?.finish()?))?;
    let dir = fixture.root.path().join("managed");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    let file = dir.join("local-up.toml");
    fs::write(&file, policy(&fixture, &digest)?)?;
    fs::set_permissions(file, fs::Permissions::from_mode(0o644))?;
    let (status, _, _) = request(&fixture, &["--profile", PROFILE, "--plan"])?;
    let error = status.err().ok_or("foreign release was admitted")?;
    assert!(error.to_string().contains("machine policy"), "{error}");
    assert!(
        locked(&fixture.host.calls)
            .iter()
            .all(|c| !c.starts_with("Helm "))
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

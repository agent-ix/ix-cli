// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Module author commands against synthetic modules.
//!
//! `cargo test -p ix` builds the `module-fixture` example that these tests link.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod authoring;

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_marketplace::MAX_INDEX_BYTES;
use ix_trace_rs::trace;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};

use authoring::{CASES, DECLARATIVE, EXECUTABLE, Workspace, result, set_mode, success, tree};

/// Returns the last diagnostic, after any that a module's own output produced.
fn failure(output: &Output, outcome: Outcome, kind: &str) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(outcome.code())),
        "{stderr}"
    );
    let record: Value =
        serde_json::from_str(stderr.lines().last().expect("diagnostic")).expect("JSON diagnostic");
    assert_eq!(record["kind"], kind, "{stderr}");
    record
}

fn refusal(output: &Output, kind: &str, reason: &str) {
    let record = failure(output, Outcome::Refused, kind);
    assert_eq!(record["reason"], reason, "{record}");
}

fn replace(path: &Path, from: &str, to: &str) {
    let source = fs::read_to_string(path).expect("source");
    assert!(source.contains(from), "{from}");
    fs::write(path, source.replacen(from, to, 1)).expect("edited source");
}

#[trace("FR-135-AC-1")]
#[test]
fn a_new_module_passes_every_author_command_without_edits() {
    let workspace = Workspace::new();
    let parent = workspace.path("");
    for (name, kind) in [("tool", "command"), ("service", "server")] {
        success(
            &workspace
                .command()
                .current_dir(&parent)
                .args(["module", "new", &format!("acme/{name}"), "--kind", kind])
                .output()
                .expect("run native ix"),
        );
        let module = workspace.path(name);
        let report = result(&workspace.module("validate", &module, &["--json"]));
        assert_eq!(report["module"], format!("acme/{name}"));
        assert_eq!(
            report["contributions"][0]["key"],
            json!({"kind": kind, "name": name})
        );
        success(&workspace.module("test", &module, &[]));
        result(&workspace.package(&module, &[]));
    }
}

#[trace("FR-135-AC-2")]
#[test]
fn a_refused_new_module_leaves_no_directory() {
    let workspace = Workspace::new();
    let out = workspace.out();
    let create = |id: &str| {
        workspace.ix([
            "module",
            "new",
            id,
            "--output-dir",
            out.to_str().expect("UTF-8 workspace"),
        ])
    };
    for (id, reason) in [
        ("tool", "invalid_identity"),
        ("acme/Tool", "invalid_identity"),
        ("acme/config", "reserved_route"),
        ("acme/module", "reserved_route"),
    ] {
        refusal(&create(id), "admission_rejected", reason);
        assert!(tree(&out).is_empty(), "{id}");
    }
    fs::create_dir(out.join("tool")).expect("occupied destination");
    fs::write(out.join("tool/keep"), "kept").expect("existing file");
    let before = tree(&out);
    failure(&create("acme/tool"), Outcome::Refused, "destination_exists");
    assert_eq!(tree(&out), before);
}

#[trace("FR-136-AC-1")]
#[test]
fn a_directory_and_its_package_have_one_report() {
    let workspace = Workspace::new();
    let module = workspace.declarative("api");
    let before = tree(&module);
    let report = result(&workspace.module("validate", &module, &["--json"]));
    assert_eq!(report["module"], "acme/api");
    assert_eq!(report["version"], "1.0.0");
    assert_eq!(report["protocol"], Value::Null);
    let keys: Vec<_> = report["contributions"]
        .as_array()
        .expect("contributions")
        .iter()
        .map(|item| (item["key"]["kind"].as_str(), item["key"]["name"].as_str()))
        .collect();
    assert_eq!(
        keys,
        [
            ("server", "api"),
            ("element", "starter"),
            ("profile", "dev")
        ]
        .map(|(kind, name)| (Some(kind), Some(name)))
    );
    let package = result(&workspace.package(&module, &[]));
    let package = Path::new(package["package"].as_str().expect("package path"));
    assert_eq!(
        result(&workspace.module("validate", package, &["--json"])),
        report
    );
    assert_eq!(tree(&module), before);
    assert!(tree(&workspace.path("root")).is_empty());
    assert!(!workspace.path("started").exists());
}

fn archive(members: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    for (name, kind, bytes) in members {
        let mut header = tar::Header::new_ustar();
        // Written directly, because the checked setter refuses an escaping path.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(*kind);
        header.set_mode(0o755);
        header.set_size(bytes.len() as u64);
        if *kind == tar::EntryType::Symlink {
            header.set_link_name("/etc/passwd").expect("link name");
        }
        header.set_cksum();
        archive.append(&header, *bytes).expect("archive member");
    }
    archive.into_inner().expect("archive")
}

#[trace("FR-136-AC-2")]
#[test]
fn unfit_package_files_are_refused() {
    use tar::EntryType::{Regular, Symlink};
    let workspace = Workspace::new();
    let package = workspace.path("candidate.tar");
    failure(
        &workspace.module("validate", &package, &[]),
        Outcome::Refused,
        "artifact_unavailable",
    );
    let manifest = ("ix-module.toml", Regular, DECLARATIVE.as_bytes());
    let mut truncated = archive(&[manifest]);
    truncated.truncate(700);
    for (case, bytes) in [
        ("truncated", truncated),
        ("symlink", archive(&[manifest, ("bin", Symlink, b"")])),
        (
            "escape",
            archive(&[manifest, ("../escaped", Regular, b"x")]),
        ),
        ("duplicate", archive(&[manifest, manifest])),
    ] {
        fs::write(&package, bytes).expect("candidate");
        let output = workspace.module("validate", &package, &[]);
        let record = failure(&output, Outcome::Refused, "unsafe_artifact");
        assert!(record["message"].is_string(), "{case}");
    }
    assert!(!workspace.path("escaped").exists());
}

type Defect = (&'static str, fn(&Path), &'static str, Option<&'static str>);

/// Every defect that a module directory can have, with its refusal.
const DEFECTS: [Defect; 11] = [
    (
        "missing manifest",
        |module| fs::remove_file(module.join("ix-module.toml")).expect("remove"),
        "admission_rejected",
        Some("missing_manifest"),
    ),
    (
        "malformed manifest",
        |module| fs::write(module.join("ix-module.toml"), "id = ").expect("write"),
        "admission_rejected",
        Some("invalid_document"),
    ),
    (
        "unknown field",
        |module| {
            replace(
                &module.join("ix-module.toml"),
                "manifest_version = 1",
                "manifest_version = 1\nextra = true",
            );
        },
        "admission_rejected",
        Some("invalid_document"),
    ),
    (
        "reserved root",
        |module| {
            replace(
                &module.join("ix-module.toml"),
                "root = \"demo\"",
                "root = \"config\"",
            );
        },
        "admission_rejected",
        Some("reserved_route"),
    ),
    (
        "newer host",
        |module| replace(&module.join("ix-module.toml"), ">=0.1.0", ">=999.0.0"),
        "admission_rejected",
        Some("incompatible_host"),
    ),
    (
        "other platform",
        |module| {
            replace(
                &module.join("ix-module.toml"),
                "protocols = [1]",
                "protocols = [1]\nplatforms = [\"plan9/mips\"]",
            );
        },
        "admission_rejected",
        Some("incompatible_platform"),
    ),
    (
        "missing entrypoint",
        |module| fs::remove_file(module.join("bin/demo")).expect("remove"),
        "admission_rejected",
        Some("artifact_unavailable"),
    ),
    (
        "entrypoint without permission",
        |module| {
            // The original is a hard link to the shared fixture.
            fs::remove_file(module.join("bin/demo")).expect("unlink");
            fs::write(module.join("bin/demo"), "#!/bin/sh\n").expect("write");
            set_mode(&module.join("bin/demo"), 0o644);
        },
        "entrypoint_not_executable",
        None,
    ),
    (
        "no contribution",
        |module| {
            let source = EXECUTABLE.split("[[commands]]").next().expect("header");
            fs::write(module.join("ix-module.toml"), source).expect("write");
        },
        "catalog_index_invalid",
        None,
    ),
    (
        "version control",
        |module| fs::create_dir(module.join(".git")).expect("create"),
        "version_control_present",
        None,
    ),
    (
        "symlink",
        |module| symlink("/etc/passwd", module.join("link")).expect("link"),
        "unsafe_artifact",
        None,
    ),
];

#[trace("FR-136-AC-3", "FR-136-AC-4", "FR-138-AC-4")]
#[test]
fn an_invalid_directory_is_refused_by_validation_and_packaging() {
    let workspace = Workspace::new();
    for (index, (case, damage, kind, reason)) in DEFECTS.into_iter().enumerate() {
        let module = workspace.executable(&format!("module-{index}"), CASES);
        success(&workspace.module("validate", &module, &[]));
        damage(&module);
        for output in [
            workspace.module("validate", &module, &[]),
            workspace.module("test", &module, &[]),
            workspace.package(&module, &[]),
        ] {
            let record = failure(&output, Outcome::Refused, kind);
            assert_eq!(record["reason"].as_str(), reason, "{case}: {record}");
            assert_eq!(output.stdout, b"", "{case}");
        }
        assert!(tree(&workspace.out()).is_empty(), "{case}");
    }
}

#[trace("FR-137-AC-1")]
#[test]
fn declared_cases_pass_and_servers_stay_unstarted() {
    let workspace = Workspace::new();
    let module = workspace.executable("demo", CASES);
    let output = workspace.module("test", &module, &[]);
    success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Passed answers\nPassed refuses\nPassed exits\n\
         Module acme/demo 1.2.0 passed 3 fixture case(s)\n"
    );
    let output = workspace.module("test", &workspace.declarative("api"), &[]);
    success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Server api was not started\nModule acme/api 1.0.0 passed 0 fixture case(s)\n"
    );
    assert!(!workspace.path("started").exists());
}

#[trace("FR-137-AC-2")]
#[test]
fn an_invalid_case_is_refused_before_any_child_starts() {
    let workspace = Workspace::new();
    let marker = workspace.path("marker");
    // This valid case comes first and would leave the marker.
    let first = format!(
        "[[cases]]\nname = \"first\"\ncommand = [\"demo\", \"raw\"]\n\
         arguments = [\"record\", \"{}\"]\nexpect = {{ exit = 0 }}\n",
        marker.display()
    );
    let ask = "[[cases]]\nname = \"ask\"\ncommand = [\"demo\", \"ask\"]\n";
    let ok = "expect = { report = \"ok\" }\n";
    let covered = format!("{first}{ask}{ok}");
    for (index, (kind, subject, cases)) in [
        ("fixture_invalid", None, format!("{covered}surprise = 1\n")),
        (
            "fixture_invalid",
            Some("ask"),
            format!("{covered}{ask}{ok}"),
        ),
        (
            "fixture_invalid",
            Some("lost"),
            format!("{covered}[[cases]]\nname = \"lost\"\ncommand = [\"demo\", \"gone\"]\n{ok}"),
        ),
        (
            "fixture_invalid",
            Some("ask"),
            format!("{first}{ask}arguments = [\"ok\", \"--loud\"]\n{ok}"),
        ),
        (
            "fixture_invalid",
            Some("ask"),
            format!("{first}{ask}arguments = [\"--help\"]\n{ok}"),
        ),
        (
            "fixture_invalid",
            Some("ask"),
            format!("{first}{ask}expect = {{ exit = 0 }}\n"),
        ),
        (
            "fixture_invalid",
            Some("ask"),
            format!("{first}{ask}timeout_seconds = 0\n{ok}"),
        ),
        ("fixture_missing", Some("demo ask"), first.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        let module = workspace.executable(&format!("module-{index}"), &cases);
        let output = workspace.module("test", &module, &[]);
        let record = failure(&output, Outcome::Invalid, kind);
        assert_eq!(record["subject"].as_str(), subject, "{cases}\n{record}");
        assert_eq!(output.stdout, b"", "{cases}");
        assert!(!marker.exists(), "{cases}");
    }
    success(&workspace.module("test", &workspace.executable("valid", &covered), &[]));
    assert!(marker.exists());
}

fn case(name: &str, route: &str, arguments: &[&str], expect: &str) -> String {
    format!(
        "[[cases]]\nname = \"{name}\"\ncommand = [\"demo\", \"{route}\"]\n\
         arguments = {arguments:?}\nexpect = {expect}\n"
    )
}

fn recorded_pid(path: &Path) -> Pid {
    let started = Instant::now();
    loop {
        match fs::read_to_string(path) {
            Ok(text) => return Pid::from_raw(text.parse().expect("process ID")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                assert!(started.elapsed() < Duration::from_secs(20), "no child ID");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

#[trace("FR-137-AC-3")]
#[test]
fn a_failed_case_ends_the_run() {
    let workspace = Workspace::new();
    let (marker, held) = (workspace.path("marker"), workspace.path("held"));
    let marker_text = marker.to_str().expect("UTF-8 workspace");
    let after = case("after", "raw", &["record", marker_text], "{ exit = 0 }");
    let holding = |route: &str, scenario: &[&str], expect: &str| {
        format!(
            "{}timeout_seconds = 1\n",
            case("bad", route, scenario, expect)
        )
    };
    let held_text = held.to_str().expect("UTF-8 workspace");
    let hang = format!("ignore={held_text}");
    for (index, (bad, limited)) in [
        (case("bad", "raw", &["exit", "3"], "{ exit = 0 }"), false),
        (
            case("bad", "ask", &["partial"], "{ report = \"ok\" }"),
            false,
        ),
        (case("bad", "ask", &["crash"], "{ report = \"ok\" }"), false),
        (
            holding("raw", &["ignore-signal", held_text], "{ exit = 0 }"),
            true,
        ),
        (holding("ask", &[&hang], "{ report = \"ok\" }"), true),
    ]
    .into_iter()
    .enumerate()
    {
        let cover = case("cover", "ask", &["ok"], "{ report = \"ok\" }");
        let module =
            workspace.executable(&format!("module-{index}"), &format!("{bad}{after}{cover}"));
        let output = workspace.module("test", &module, &[]);
        let record = failure(&output, Outcome::Refused, "fixture_failed");
        assert_eq!(record["subject"], "bad", "{record}");
        assert_eq!(output.stdout, b"", "{bad}");
        assert!(!marker.exists(), "{bad}");
        if limited {
            assert!(
                record["message"]
                    .as_str()
                    .expect("message")
                    .contains("1 seconds")
            );
            assert!(kill(recorded_pid(&held), None).is_err(), "{bad}");
            fs::remove_file(&held).expect("remove child ID");
        }
    }
}

#[trace("FR-137-AC-3")]
#[test]
fn a_signal_cancels_the_run_even_when_the_child_exits_as_expected() {
    let workspace = Workspace::new();
    let (marker, waiting) = (workspace.path("marker"), workspace.path("waiting"));
    let cases = [
        case(
            "waits",
            "raw",
            &["await-signal", waiting.to_str().expect("UTF-8 workspace")],
            "{ exit = 7 }",
        ),
        case(
            "after",
            "raw",
            &["record", marker.to_str().expect("UTF-8 workspace")],
            "{ exit = 0 }",
        ),
        case("cover", "ask", &["ok"], "{ report = \"ok\" }"),
    ];
    let module = workspace.executable("demo", &cases.concat());
    let host = workspace
        .command()
        .args(["module", "test"])
        .arg(&module)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start native ix");
    recorded_pid(&waiting);
    let id = Pid::from_raw(i32::try_from(host.id()).expect("process ID"));
    kill(id, Signal::SIGTERM).expect("signal the host");
    let output = host.wait_with_output().expect("native ix");
    assert_eq!(output.status.code(), Some(143));
    let record: Value = serde_json::from_slice(&output.stderr).expect("JSON diagnostic");
    assert_eq!(record["kind"], "operation_cancelled");
    assert!(!marker.exists());
}

/// Writes a module whose only route runs `program` as a passthrough script.
fn script(workspace: &Workspace, name: &str, program: &str, cases: &str) -> PathBuf {
    let module = workspace.path(name);
    fs::create_dir_all(module.join("bin")).expect("module directory");
    fs::write(module.join("bin/demo"), program).expect("program");
    set_mode(&module.join("bin/demo"), 0o755);
    let split = "[[commands.routes]]";
    let (header, _) = EXECUTABLE.split_once(split).expect("header");
    let (_, raw) = EXECUTABLE.rsplit_once(split).expect("route");
    fs::write(
        module.join("ix-module.toml"),
        format!("{header}{split}{raw}"),
    )
    .expect("manifest");
    fs::write(module.join("ix-module-test.toml"), cases).expect("fixtures");
    module
}

#[trace("FR-137-AC-5")]
#[test]
fn a_case_leaves_no_background_process() {
    let workspace = Workspace::new();
    let left = workspace.path("left");
    let text = left.to_str().expect("UTF-8 workspace");
    // The background process keeps the inherited standard output open.
    let program = "#!/bin/sh\ncase \"$1\" in\n\
                   leave) sleep 60 & echo $! > \"$2\"; exit \"$3\" ;;\n\
                   gone) if kill -0 \"$(cat \"$2\")\"; then exit 1; fi ;;\nesac\n";
    let passing = [
        case("leaves", "raw", &["leave", text, "0"], "{ exit = 0 }"),
        case("follows", "raw", &["gone", text], "{ exit = 0 }"),
    ];
    let started = Instant::now();
    success(&workspace.module(
        "test",
        &script(&workspace, "passing", program, &passing.concat()),
        &[],
    ));
    let failing = case("leaves", "raw", &["leave", text, "3"], "{ exit = 0 }");
    let output = workspace.module(
        "test",
        &script(&workspace, "failing", program, &failing),
        &[],
    );
    failure(&output, Outcome::Refused, "fixture_failed");
    let id = fs::read_to_string(&left).expect("process ID");
    let id = Pid::from_raw(id.trim().parse().expect("process ID"));
    assert!(kill(id, None).is_err());
    assert!(started.elapsed() < Duration::from_secs(50));
}

#[trace("FR-137-AC-4")]
#[test]
fn a_case_sees_scratch_configuration_and_no_operation() {
    let workspace = Workspace::new();
    fs::write(workspace.path("root/secret"), "sentinel").expect("caller configuration");
    let report = workspace.path("report");
    let program = format!(
        "#!/bin/sh\nls -A \"$IX_CONFIG_ROOT\" > '{0}.files' && printf %s \"$IX_CONFIG_ROOT\" > '{0}'\n",
        report.display()
    );
    let looks = case("looks", "raw", &[], "{ exit = 0 }");
    let module = script(&workspace, "scratch", &program, &looks);
    success(&workspace.module("test", &module, &[]));
    let scratch = fs::read_to_string(&report).expect("configuration root");
    assert_ne!(Path::new(&scratch), workspace.path("root"));
    assert!(Path::new(&scratch).is_absolute());
    assert!(!Path::new(&scratch).exists());
    assert_eq!(
        fs::read(report.with_extension("files")).expect("listing"),
        b""
    );

    // The fixture asks for one operation and returns the reply as its report.
    let cases = [
        case(
            "asks",
            "ask",
            &["broker-denied"],
            "{ report = \"refused\" }",
        ),
        case("cover", "raw", &["exit", "0"], "{ exit = 0 }"),
    ];
    let module = workspace.executable("broker", &cases.concat());
    let output = workspace.module("test", &module, &[]);
    success(&output);
}

#[trace("FR-138-AC-1")]
#[test]
fn a_package_depends_only_on_paths_bytes_and_executable_flags() {
    let digest = |edit: &dyn Fn(&Path)| {
        let workspace = Workspace::new();
        let module = workspace.path("api");
        // Creation order and times differ from the other copies.
        fs::create_dir_all(module.join("empty")).expect("directory");
        fs::write(module.join("notes"), "one").expect("file");
        set_mode(&module.join("notes"), 0o640);
        let module = workspace.declarative("api");
        fs::write(module.join("bin/server"), "#!/bin/sh\nexit 0\n").expect("server");
        edit(&module);
        let report = result(&workspace.package(&module, &[]));
        let package = report["package"].as_str().expect("package path");
        (
            report["digest"].clone(),
            fs::read(package).expect("package bytes"),
        )
    };
    let baseline = digest(&|_| {});
    let retouched = digest(&|module| {
        fs::remove_file(module.join("notes")).expect("remove");
        fs::write(module.join("notes"), "one").expect("write");
        fs::File::options()
            .write(true)
            .open(module.join("notes"))
            .and_then(|file| file.set_modified(std::time::UNIX_EPOCH))
            .expect("modification time");
    });
    assert_eq!(baseline, retouched);
    let byte = digest(&|module| fs::write(module.join("notes"), "two").expect("write"));
    let flag = digest(&|module| set_mode(&module.join("notes"), 0o755));
    assert_ne!(baseline.0, byte.0);
    assert_ne!(baseline.0, flag.0);
    assert_ne!(byte.0, flag.0);
}

#[trace("FR-138-AC-3")]
#[test]
fn a_published_release_only_gains_platforms() {
    let workspace = Workspace::new();
    let module = workspace.declarative("api");
    let out = workspace.out();
    let package = |platform: &str| workspace.package(&module, &["--platform", platform]);
    result(&package("linux/x86_64"));
    let index = out.join("ix-index.json");
    let read = || -> Value {
        serde_json::from_slice(&fs::read(&index).expect("index")).expect("JSON index")
    };
    // An author's own version requirement survives later packages. Its module ID
    // reuses the spelling that the index gave to a profile member.
    let mut edited = read();
    let release = &mut edited["entries"][0]["release"];
    let owner = release["contributions"][2]["members"][0]["module"].to_string();
    let base: Value = serde_json::from_str(&owner.replace("api", "base")).expect("module ID");
    release["dependencies"] = json!([{"module": base, "version": "^1.0"}]);
    let requirement = release["dependencies"].clone();
    fs::write(&index, edited.to_string()).expect("edited index");
    let before = tree(&out);
    result(&package("linux/x86_64"));
    assert_eq!(tree(&out), before);

    result(&package("linux/aarch64"));
    let platforms: Vec<_> = read()["entries"][0]["release"]["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .map(|artifact| artifact["platform"].clone())
        .collect();
    assert_eq!(read()["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(platforms, ["linux/aarch64", "linux/x86_64"]);
    assert_eq!(read()["entries"][0]["release"]["dependencies"], requirement);

    // The index states the host requirement of the manifest.
    assert_eq!(read()["entries"][0]["release"]["host"], json!(">=0.1.0"));

    let before = tree(&out);
    let manifest = module.join("ix-module.toml");
    for (edit, platform, kind) in [
        (
            ("host = \">=0.1.0\"", "host = \">=0.0.1\""),
            "darwin/aarch64",
            "release_conflict",
        ),
        (("integer", "string"), "linux/x86_64", "release_conflict"),
        (
            ("name = \"starter\"\nrepo", "name = \"other\"\nrepo"),
            "darwin/aarch64",
            "release_conflict",
        ),
        (
            ("id = \"acme/api\"", "id = \"rival/api\""),
            "linux/x86_64",
            "catalog_publisher_mismatch",
        ),
    ] {
        let mut source = DECLARATIVE.replacen(edit.0, edit.1, 1);
        if kind == "catalog_publisher_mismatch" {
            source = source.replace("module = \"acme/api\"", "module = \"rival/api\"");
        }
        if edit.1.contains("other") {
            source = source.replace(
                "kind = \"element\", name = \"starter\"",
                "kind = \"element\", name = \"other\"",
            );
        }
        fs::write(&manifest, source).expect("manifest");
        failure(&package(platform), Outcome::Refused, kind);
        assert_eq!(tree(&out), before, "{edit:?}");
    }
}

#[trace("FR-138-AC-3")]
#[test]
fn an_index_past_its_limit_refuses_the_package() {
    let workspace = Workspace::new();
    let module = workspace.declarative("api");
    let index = workspace.out().join("ix-index.json");
    result(&workspace.package(&module, &[]));
    let alone = fs::read(&index).expect("index").len();
    for (excess, fits) in [(0, true), (1, false)] {
        fs::remove_dir_all(workspace.out()).expect("remove output");
        fs::create_dir(workspace.out()).expect("output directory");
        let padded = |padding: usize| {
            format!(
                r#"{{"name":"edge","version":"1.0.0+{}","contributions":["command"]}}"#,
                "a".repeat(padding)
            )
        };
        // One comma separates the padded entry from the new one.
        let padding = MAX_INDEX_BYTES + excess - alone - padded(0).len() - 1;
        let source = format!(
            r#"{{"schema_version":1,"publisher":"acme","entries":[{}]}}"#,
            padded(padding)
        );
        fs::write(&index, source).expect("padded index");
        let before = tree(&workspace.out());
        let output = workspace.package(&module, &[]);
        if fits {
            result(&output);
            assert_eq!(fs::read(&index).expect("index").len(), MAX_INDEX_BYTES);
        } else {
            failure(&output, Outcome::Refused, "catalog_index_too_large");
            // Printing a difference would repeat the padding.
            assert!(
                tree(&workspace.out()) == before,
                "the refusal changed the output"
            );
        }
    }
}

#[trace("FR-138-AC-6")]
#[test]
fn concurrent_runs_publish_every_package() {
    const RUNS: usize = 6;
    let workspace = Workspace::new();
    let module = workspace.declarative("api");
    let out = workspace.out();
    let held = fs::File::open(&out).expect("output directory");
    held.lock().expect("directory lock");
    let runs: Vec<_> = (0..RUNS)
        .map(|run| {
            workspace
                .command()
                .args(["module", "package"])
                .arg(&module)
                .arg("--output-dir")
                .arg(&out)
                .args(["--platform", &format!("linux/arch{run}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start native ix")
        })
        .collect();
    // Gives a run that ignores the lock time to publish. A run that respects it
    // publishes nothing however long this takes.
    thread::sleep(Duration::from_secs(2));
    let published = tree(&out);
    drop(held);
    for run in runs {
        success(&run.wait_with_output().expect("native ix"));
    }
    assert!(published.is_empty(), "{:?}", published.keys());
    let index: Value = serde_json::from_slice(&fs::read(out.join("ix-index.json")).expect("index"))
        .expect("JSON index");
    let artifacts = index["entries"][0]["release"]["artifacts"]
        .as_array()
        .expect("artifacts");
    assert_eq!(artifacts.len(), RUNS);
    for artifact in artifacts {
        let location = artifact["location"].as_str().expect("location");
        assert!(out.join(location).is_file(), "{location}");
    }
}

#[trace("FR-138-AC-4")]
#[test]
fn unsuitable_output_and_paths_are_refused() {
    let workspace = Workspace::new();
    let module = workspace.declarative("api");
    for output in [module.clone(), module.join("bin")] {
        let before = tree(&module);
        let output = output.to_str().expect("UTF-8 workspace").to_owned();
        failure(
            &workspace.module("package", &module, &["--output-dir", &output]),
            Outcome::Refused,
            "output_inside_module",
        );
        assert_eq!(tree(&module), before);
    }
    fs::write(module.join("n".repeat(101)), "").expect("long name");
    success(&workspace.module("validate", &module, &[]));
    failure(
        &workspace.package(&module, &[]),
        Outcome::Refused,
        "unsafe_artifact",
    );
    assert!(tree(&workspace.out()).is_empty());
}

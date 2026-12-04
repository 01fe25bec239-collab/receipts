use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use receipts_cli::legacy_product::{Operation, retirement_reply};

const BIN: &str = env!("CARGO_BIN_EXE_receipts");
const NAMES: [&str; 4] = [
    "PRODUCT_LOGIN",
    "PRODUCT_LOGOUT",
    "PRODUCT_ENTITLEMENT_STATUS",
    "UPGRADE_INFO",
];

fn golden(name: &str) -> String {
    format!(
        concat!(
            "{{\"protocol_version\":1,\"operation\":\"{}\",\"status\":\"RETIRED\",",
            "\"reason\":\"PUBLIC_SOURCE_CAPABILITIES\",\"provider_setup\":",
            "\"Configure provider credentials locally; provider authorization and policy still apply.\"}}\n"
        ),
        name
    )
}

#[test]
fn typed_replies_match_the_wire_contract() {
    for (name, operation) in NAMES.into_iter().zip([
        Operation::ProductLogin,
        Operation::ProductLogout,
        Operation::ProductEntitlementStatus,
        Operation::UpgradeInfo,
    ]) {
        assert_eq!(Operation::from_token(OsStr::new(name)), Some(operation));
        let json = serde_json::to_string(&retirement_reply(operation)).unwrap();
        assert_eq!(format!("{json}\n"), golden(name));
    }
    assert_eq!(
        Operation::from_token(OsStr::from_bytes(b"PRODUCT_LOGIN\xff")),
        None
    );
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("receipts-legacy-fixture-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            entries.insert(path.clone(), None);
            entries.extend(snapshot(&path));
        } else {
            assert!(kind.is_file(), "unexpected fixture entry type");
            entries.insert(path.clone(), Some(fs::read(path).unwrap()));
        }
    }
    entries
}

fn with_open_stdin(command: &mut Command) -> Output {
    let (reader, mut writer) = UnixStream::pair().unwrap();
    writer.write_all(b"SYNTHETIC_STDIN_CANARY\n").unwrap();
    let mut child = command
        .stdin(Stdio::from(OwnedFd::from(reader)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("legacy CLI must exit while stdin remains open");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    drop(writer);
    output
}

#[test]
fn headless_retirement_ignores_inputs_and_preserves_local_files() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    for (path, bytes) in [
        ("home/.receipts/install.db", "SYNTHETIC_LEGACY_CACHE"),
        ("home/.claude/.credentials.json", "SYNTHETIC_CLAUDE_STORE"),
        ("home/.codex/auth.json", "SYNTHETIC_CODEX_STORE"),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    for provider in ["claude", "codex"] {
        let path = bin.join(provider);
        fs::write(
            &path,
            b"#!/bin/sh\nprintf 'invoked\\n' >> \"$0.invocations\"\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Command::new(&path).env_clear().status().unwrap().success());
        let counter = bin.join(format!("{provider}.invocations"));
        assert_eq!(fs::read(&counter).unwrap(), b"invoked\n");
        fs::remove_file(counter).unwrap();
    }
    let original = snapshot(root);
    let missing_project = root.join("nonexistent-project");
    for name in NAMES {
        let mut cli = Command::new(BIN);
        cli.current_dir(root).env_clear().arg(name);
        let clean = with_open_stdin(&mut cli);
        let hostile = with_open_stdin(
            cli.args(["--project-dir"])
                .arg(&missing_project)
                .arg("SYNTHETIC_ARGV_CANARY")
                .arg(OsStr::from_bytes(b"\xffSYNTHETIC_RAW_ARGV_CANARY"))
                .env("HOME", root.join("home"))
                .env("CLAUDE_PROJECT_DIR", &missing_project)
                .env("RECEIPTS_CODEX_ENROLLMENT", "malformed-relative-enrollment")
                .env("CLAUDECODE", "malformed")
                .env("PATH", &bin)
                .env("RECEIPTS_CLAUDE_EXECUTABLE", bin.join("claude"))
                .env("RECEIPTS_CODEX_EXECUTABLE", bin.join("codex"))
                .env("ANTHROPIC_API_KEY", "SYNTHETIC_ANTHROPIC_ENV_CANARY")
                .env(
                    "OPENAI_API_KEY",
                    OsStr::from_bytes(b"\xffSYNTHETIC_OPENAI_ENV_CANARY"),
                ),
        );
        for output in [clean, hostile] {
            assert_eq!(output.status.code(), Some(0), "{name}");
            assert!(output.stderr.is_empty(), "{name}");
            assert!(
                output.stdout == golden(name).as_bytes(),
                "{name} wire mismatch"
            );
        }
        assert!(snapshot(root) == original, "{name} changed the fixture");
    }
}

#[test]
fn only_an_exact_first_token_selects_retirement() {
    for args in [
        &["product-login"][..],
        &["PRODUCT_LOGIN_EXTRA"],
        &[" PRODUCT_LOGOUT"],
        &["unknown", "UPGRADE_INFO"],
        &["unknown", "PRODUCT_LOGIN", "SYNTHETIC_ARGV_CANARY"],
    ] {
        let output = with_open_stdin(Command::new(BIN).env_clear().args(args));
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(output.stderr.starts_with(b"usage: receipts hook "));
        assert!(
            !output
                .stderr
                .windows(b"SYNTHETIC_".len())
                .any(|w| w == b"SYNTHETIC_")
        );
    }
}

#[test]
fn native_enrollment_preserves_its_argument_refusal() {
    let output = with_open_stdin(Command::new(BIN).env_clear().args([
        "codex-native-enroll",
        "relative-directory",
        "relative-executable",
        "relative-project",
        "relative-plugin",
    ]));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"receipts: enrollment paths must be canonical and absolute\n"
    );
}

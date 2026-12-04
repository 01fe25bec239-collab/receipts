use receipts_cli::panel::{
    Acceptance, Activity, ActivityKind, AttemptKey, Lifecycle, Panel, PanelError, ProcessResult,
    PublicId, Snapshot,
};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const FIXTURE: &str = include_str!("fixtures/panel/controlled.json");

fn id(name: &str) -> PublicId {
    PublicId::new(name).unwrap()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn fixture(stage: &str, now: u64) -> Snapshot {
    let mut snapshot: Snapshot = serde_json::from_str(FIXTURE).unwrap();
    snapshot.observed_at_ms = now;
    match stage {
        "running" => snapshot.rows.truncate(2),
        "first-finished" | "both-finished" | "restart" => {
            snapshot.revision = 2;
            let first = &mut snapshot.rows[0];
            first.revision = 2;
            first.lifecycle = Lifecycle::Finished {
                at_ms: now,
                result: ProcessResult::Succeeded,
            };
            first.activity.push(Activity {
                sequence: 3,
                kind: ActivityKind::Verification,
            });
            if stage != "first-finished" {
                snapshot.revision = 3;
                let second = &mut snapshot.rows[1];
                second.revision = 2;
                second.lifecycle = Lifecycle::Finished {
                    at_ms: now,
                    result: ProcessResult::Failed,
                };
                second.acceptance = Acceptance::Rejected;
                second.activity.push(Activity {
                    sequence: 3,
                    kind: ActivityKind::ToolFailed,
                });
            }
        }
        _ => panic!("unknown controlled fixture stage"),
    }
    snapshot
}

fn append_finished_history(snapshot: &mut Snapshot, now: u64) {
    for n in 100..136 {
        let mut row = snapshot.rows[0].clone();
        row.key.task = id(&format!("historical-{n}"));
        row.key.attempt = id(&format!("attempt-{n}"));
        row.session_alias = None;
        row.lifecycle = Lifecycle::Finished {
            at_ms: now - n,
            result: ProcessResult::Succeeded,
        };
        snapshot.rows.push(row);
    }
    let mut expired = snapshot.rows[2].clone();
    expired.key.attempt = id("expired-attempt");
    expired.lifecycle = Lifecycle::Finished {
        at_ms: now - 86_400_000,
        result: ProcessResult::Unknown,
    };
    snapshot.rows.push(expired);
}

fn members(snapshot: &Snapshot) -> Vec<AttemptKey> {
    snapshot.rows.iter().map(|row| row.key.clone()).collect()
}

struct PrivateDir(PathBuf);
impl PrivateDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = root.join(format!(
            "receipts-panel-test-{}-{}-{}",
            std::process::id(),
            now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn panel(&self) -> Panel {
        Panel::open(&self.0, id("harbor-rebuild")).unwrap()
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn publishes_one_project_document_and_reopens_monotonic_state() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let running = fixture("running", now);
    let path = dir.panel().publish(&running, &members(&running)).unwrap();
    let first = fs::read_to_string(&path).unwrap();
    assert_eq!(first.matches("<article ").count(), 2);
    assert_eq!(first.matches("<dd>openai</dd>").count(), 2);
    assert_eq!(first.matches("<dd>Unknown</dd>").count(), 2);
    assert!(first.contains("<dd>Session 1</dd>"));
    assert!(first.contains("<dd>Session 2</dd>"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );

    let reattached = dir.panel();
    let mut next = fixture("first-finished", now + 1);
    reattached.publish(&next, &members(&next)).unwrap();
    let mixed = fs::read_to_string(&path).unwrap();
    assert_eq!(mixed.matches("<article ").count(), 3);
    assert!(mixed.contains("<dd>Succeeded</dd>"));
    assert!(!mixed.contains("<dd>Accepted</dd>"));
    assert!(mixed.contains("<dd>anthropic</dd><"));
    assert_eq!(
        reattached.publish(&running, &members(&running)),
        Err(PanelError::StaleRevision)
    );
    assert_eq!(
        reattached.publish(&next, &members(&next)),
        Err(PanelError::DuplicateRevision)
    );

    next.generation = 2;
    next.revision = 1;
    next.rows[0].acceptance = Acceptance::Accepted;
    reattached.publish(&next, &members(&next)).unwrap();
    let renewed = fs::read_to_string(&path).unwrap();
    assert_eq!(renewed.matches("<article ").count(), 3);
    assert!(renewed.contains("Some earlier activity may be missing."));
    assert!(renewed.contains("<dd>Accepted</dd>"));
    assert_eq!(
        reattached.publish(&running, &members(&running)),
        Err(PanelError::StaleGeneration)
    );
}

#[test]
fn retains_still_admitted_active_rows_and_their_cursors_across_reopen() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let mut snapshot = fixture("running", now);
    let keys = members(&snapshot);
    let older = snapshot.rows[0].clone();
    snapshot.rows[0].lifecycle = Lifecycle::Finishing;
    snapshot.rows[0].revision = 7;
    let path = dir.panel().publish(&snapshot, &keys).unwrap();
    let original = fs::read(&path).unwrap();

    let finishing = snapshot.rows.remove(0);
    snapshot.revision = 2;
    snapshot.observed_at_ms += 1;
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::InvalidSnapshot)
    );
    snapshot.generation = 2;
    snapshot.revision = 1;
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::InvalidSnapshot)
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    snapshot.generation = 1;
    snapshot.revision = 3;
    snapshot.rows.insert(0, older);
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::ContradictoryAttempt)
    );
    snapshot.rows[0].lifecycle = Lifecycle::Finishing;
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::StaleRevision)
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    snapshot.generation = 2;
    snapshot.revision = 1;
    dir.panel().publish(&snapshot, &keys).unwrap();
    let restarted = fs::read_to_string(&path).unwrap();
    assert!(restarted.contains("Some earlier activity may be missing."));
    assert!(restarted.contains("<dd>attempt-1</dd>"));

    snapshot.revision += 1;
    snapshot.rows[0] = finishing;
    snapshot.rows[0].lifecycle = Lifecycle::Finished {
        at_ms: now,
        result: ProcessResult::Succeeded,
    };
    dir.panel().publish(&snapshot, &keys).unwrap();
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("<dd>Succeeded</dd>")
    );

    snapshot.revision += 1;
    snapshot.observed_at_ms = now + 86_400_000;
    snapshot.rows.clear();
    // The controller withdraws the other active attempt's binding. The
    // finished row can leave the bounded view even if its key remains.
    dir.panel().publish(&snapshot, &keys[..1]).unwrap();
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("No agent attempts")
    );
}

#[test]
fn refuses_same_generation_session_alias_transfer_at_terminal_expiry() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let mut snapshot = fixture("running", now);
    snapshot.rows[0].lifecycle = Lifecycle::Finished {
        at_ms: now - 86_400_000 + 1,
        result: ProcessResult::Succeeded,
    };
    snapshot.rows[1].session_alias = None;
    let path = dir.panel().publish(&snapshot, &members(&snapshot)).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert!(original.contains("<dd>attempt-1</dd>"));
    assert!(original.contains("<dd>Session 1</dd>"));

    snapshot.rows.remove(0);
    snapshot.rows[0].revision = 2;
    snapshot.rows[0].session_alias = Some(1);
    snapshot.revision = 2;
    snapshot.observed_at_ms += 1;
    let keys = members(&snapshot);
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::ContradictoryAttempt)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    snapshot.generation = 2;
    snapshot.revision = 1;
    dir.panel().publish(&snapshot, &keys).unwrap();
    let page = fs::read_to_string(path).unwrap();
    assert!(!page.contains("attempt-1"));
    assert!(page.contains("<dd>attempt-2</dd>") && page.contains("<dd>Session 1</dd>"));
}

#[test]
fn rejects_foreign_unbound_duplicate_late_and_contradictory_updates() {
    let dir = PrivateDir::new();
    let panel = dir.panel();
    let now = now_ms();
    let mut running = fixture("running", now);
    let keys = members(&running);
    let path = panel.publish(&running, &keys).unwrap();
    let original = fs::read(&path).unwrap();
    running.revision = 2;
    running.rows[0].key.project = id("outside");
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::ForeignProject)
    );
    running.rows[0].key = keys[0].clone();
    running.rows[0].key.workspace = id("wrong-worktree");
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::UnboundAttempt)
    );
    running.rows[0].key = keys[0].clone();
    running.rows[0].key.handle_generation = 2;
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::UnboundAttempt)
    );
    running.rows[0].key = keys[0].clone();
    running.rows.push(running.rows[0].clone());
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::DuplicateAttempt)
    );
    running.rows.pop();
    running.rows[0].session_alias = Some(2);
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::ContradictoryAttempt)
    );
    running.rows[0].session_alias = Some(1);
    running.rows[0].revision = 2;
    let event = running.rows[0].activity[1];
    running.rows[0].activity.push(event);
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::DuplicateActivity)
    );
    running.rows[0].activity.swap(0, 1);
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::LateActivity)
    );
    running.rows[0].activity = vec![Activity {
        sequence: 1,
        kind: ActivityKind::Started,
    }];
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::LateActivity)
    );
    running.rows[0].activity.push(Activity {
        sequence: 2,
        kind: ActivityKind::ToolFailed,
    });
    assert_eq!(
        panel.publish(&running, &keys),
        Err(PanelError::ContradictoryAttempt)
    );
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn rejects_rewriting_terminal_process_result_and_foreign_project_file() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let mut snapshot = fixture("both-finished", now);
    let panel = dir.panel();
    let keys = members(&snapshot);
    let path = panel.publish(&snapshot, &keys).unwrap();
    let original = fs::read(&path).unwrap();
    snapshot.revision += 1;
    snapshot.rows[0].revision += 1;
    snapshot.rows[0].lifecycle = Lifecycle::Finished {
        at_ms: now,
        result: ProcessResult::Failed,
    };
    assert_eq!(
        panel.publish(&snapshot, &keys),
        Err(PanelError::ContradictoryAttempt)
    );
    for row in &mut snapshot.rows {
        row.key.project = id("new-project");
    }
    let second = Panel::open(&dir.0, id("new-project")).unwrap();
    assert_eq!(
        second.publish(&snapshot, &members(&snapshot)),
        Err(PanelError::ForeignProject)
    );
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn bounds_history_and_activity_without_evicting_active_attempts() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let mut snapshot = fixture("running", now);
    append_finished_history(&mut snapshot, now);
    snapshot.rows[0].activity = (6..38)
        .map(|sequence| Activity {
            sequence,
            kind: ActivityKind::Progress,
        })
        .collect();
    let panel = dir.panel();
    let keys = members(&snapshot);
    let path = panel.publish(&snapshot, &keys).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert_eq!(original.matches("<article ").count(), 34);
    assert!(original.contains("<dd>attempt-1</dd>") && original.contains("<dd>attempt-2</dd>"));
    assert!(original.contains("<dd>attempt-131</dd>"));
    assert!(!original.contains("attempt-132") && !original.contains("expired-attempt"));
    assert!(original.contains("Activity history is incomplete."));
    assert!(original.contains("Older finished attempts were omitted."));
    snapshot.revision += 1;
    snapshot.rows[0].activity.push(Activity {
        sequence: 38,
        kind: ActivityKind::Progress,
    });
    assert_eq!(
        panel.publish(&snapshot, &keys),
        Err(PanelError::InvalidSnapshot)
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

fn assert_private_input_refused() {
    let canaries = [
        "<img src=https://invalid.example/SYNTHETIC_MARKUP>",
        "direction\u{202e}suffix",
        "line\nSYNTHETIC_TOKEN",
        "/private/session-store",
        "https://invalid.example",
    ];
    for canary in canaries {
        assert!(matches!(
            PublicId::new(canary),
            Err(PanelError::InvalidPublicId)
        ));
    }
    assert!(PublicId::new(&"a".repeat(129)).is_err());
    for field in [
        "prompt",
        "transcript",
        "raw_error",
        "native_session",
        "tool_args",
        "secret",
    ] {
        let mut data: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        data["rows"][0][field] = "SYNTHETIC_SESSION_OR_SECRET".into();
        assert!(serde_json::from_value::<Snapshot>(data).is_err());
    }
}

#[test]
fn only_bounded_public_fields_and_no_payload_slots() {
    let dir = PrivateDir::new();
    let panel = dir.panel();
    let snapshot = fixture("running", now_ms());
    let path = panel.publish(&snapshot, &members(&snapshot)).unwrap();
    assert_private_input_refused();
    let html = fs::read_to_string(path).unwrap();
    assert!(!html.contains("SYNTHETIC_") && !html.contains("invalid.example"));
    assert!(!html.contains("<img") && !html.contains('\u{202e}'));
    assert!(html.contains("default-src 'none'") && html.contains("script-src 'sha256-"));
}

#[test]
fn refuses_unsafe_directory_snapshot_and_lock_without_repair() {
    let dir = PrivateDir::new();
    let snapshot = fixture("running", now_ms());
    let keys = members(&snapshot);
    let destination = dir.0.join("agents.html");
    let lock = dir.0.join(".agents.lock");
    let outside = dir.0.join("target");
    fs::write(&outside, "untouched").unwrap();
    symlink(&outside, &destination).unwrap();
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::UnsafeStorage)
    );
    assert!(destination.is_symlink());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
    fs::remove_file(&destination).unwrap();
    fs::hard_link(&outside, &destination).unwrap();
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::UnsafeStorage)
    );
    fs::remove_file(&destination).unwrap();

    fs::write(&destination, "not a snapshot").unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::UnsafeStorage)
    );
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::InvalidDocument)
    );
    assert_eq!(fs::read_to_string(destination).unwrap(), "not a snapshot");

    fs::remove_file(&lock).unwrap();
    symlink(&outside, &lock).unwrap();
    assert_eq!(
        dir.panel().publish(&snapshot, &keys),
        Err(PanelError::UnsafeStorage)
    );
    assert!(lock.is_symlink());
    let already_open = dir.panel();
    let link = dir.0.join("linked-directory");
    symlink(&dir.0, &link).unwrap();
    assert!(matches!(
        Panel::open(&link, id("harbor-rebuild")),
        Err(PanelError::UnsafeStorage)
    ));
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(
        Panel::open(&dir.0, id("harbor-rebuild")),
        Err(PanelError::UnsafeStorage)
    ));
    assert_eq!(
        already_open.publish(&snapshot, &keys),
        Err(PanelError::UnsafeStorage)
    );
}

#[test]
fn refuses_oversize_frame_instead_of_dropping_active_rows() {
    let dir = PrivateDir::new();
    let panel = dir.panel();
    let now = now_ms();
    let mut snapshot = fixture("running", now);
    let path = panel.publish(&snapshot, &members(&snapshot)).unwrap();
    let old = fs::read(&path).unwrap();
    snapshot.revision += 1;
    for n in 3..1500 {
        let mut row = snapshot.rows[0].clone();
        row.key.attempt = id(&format!("attempt-{n}"));
        row.key.task = id(&"x".repeat(128));
        row.session_alias = None;
        row.activity = (1..=32)
            .map(|sequence| Activity {
                sequence,
                kind: ActivityKind::EvidenceUnavailable,
            })
            .collect();
        snapshot.rows.push(row);
    }
    assert_eq!(
        panel.publish(&snapshot, &members(&snapshot)),
        Err(PanelError::OutputTooLarge)
    );
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn competing_publishers_commit_one_revision_and_readers_see_whole_documents() {
    let dir = PrivateDir::new();
    let now = now_ms();
    let old = fixture("running", now);
    let path = dir.panel().publish(&old, &members(&old)).unwrap();
    let old_bytes = fs::read(&path).unwrap();
    let template = PrivateDir::new();
    let next = fixture("first-finished", now + 1);
    let expected = template.panel().publish(&next, &members(&next)).unwrap();
    let new_bytes = fs::read(expected).unwrap();
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let panel = dir.panel();
                let barrier = &barrier;
                let next = &next;
                scope.spawn(move || {
                    barrier.wait();
                    panel.publish(next, &members(next))
                })
            })
            .collect();
        barrier.wait();
        for _ in 0..128 {
            let seen = fs::read(&path).unwrap();
            assert!(seen == old_bytes || seen == new_bytes);
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results.contains(&Err(PanelError::DuplicateRevision)));
    });
    assert_eq!(fs::read(path).unwrap(), new_bytes);
}

#[test]
#[ignore = "explicit controlled browser fixture publisher"]
fn browser_publish_snapshot() {
    let output = std::env::var_os("RECEIPTS_PANEL_FIXTURE_DIR").expect("private fixture directory");
    let stage = std::env::var("RECEIPTS_PANEL_FIXTURE_STAGE").expect("fixture stage");
    let now = std::env::var("RECEIPTS_PANEL_FIXTURE_TIME")
        .ok()
        .map_or_else(now_ms, |ms| ms.parse().unwrap());
    let mut snapshot = fixture(
        if stage == "history" {
            "restart"
        } else {
            &stage
        },
        now,
    );
    assert_private_input_refused();
    if let Ok(ended) = std::env::var("RECEIPTS_PANEL_FIXTURE_END") {
        let at_ms = ended.parse().unwrap();
        for row in &mut snapshot.rows {
            if let Lifecycle::Finished { result, .. } = row.lifecycle {
                row.lifecycle = Lifecycle::Finished { at_ms, result };
            }
        }
    }
    if matches!(stage.as_str(), "restart" | "history") {
        snapshot.generation = 2;
        snapshot.rows.truncate(2);
        let mut active = fixture("first-finished", now).rows.pop().unwrap();
        active.observed = None;
        active.session_alias = None;
        active.revision = 2;
        active.activity.clear();
        snapshot.rows.push(active);
        snapshot.revision = 1;
        if stage == "history" {
            snapshot.revision = 2;
            append_finished_history(&mut snapshot, now);
        }
    }
    Panel::open(&PathBuf::from(output), id("harbor-rebuild"))
        .unwrap()
        .publish(&snapshot, &members(&snapshot))
        .unwrap();
}

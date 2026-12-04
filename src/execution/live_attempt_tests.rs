//! Real-process lifecycle and ownership tests. Gates control claim ordering;
//! file readiness barriers prove child behavior is installed before cancellation.
use super::live_attempt::{AFTER_CLAIM, BEFORE_MONITOR, TestGate};
use super::unix_signal::{caller_process_group, process_alive, recorded_group_is_empty};
use super::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(10);
const GRACE: Duration = Duration::from_millis(100);

fn expected_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("receipts-live-{}-{n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn write(&self, name: &str, value: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), value).unwrap();
    }
    fn ready(&self) {
        until(|| self.0.join("ready").exists());
    }
    fn value(&self, name: &str) -> u32 {
        fs::read_to_string(self.0.join(name))
            .unwrap()
            .parse()
            .unwrap()
    }
    fn request(&self) -> ProcessRunRequest {
        ProcessRunRequest::new(
            std::env::current_exe().unwrap(),
            [
                "execution::live_attempt_tests::live_probe",
                "--exact",
                "--ignored",
                "--nocapture",
            ],
            &self.0,
            &self.0,
        )
        .unwrap()
    }
    fn start(&self, timeout: Duration) -> LiveProcessAttempt {
        start_live_process_attempt(
            &self.request(),
            &ProcessTimeoutPolicy::new(timeout, GRACE).unwrap(),
        )
        .unwrap()
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn until(mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(start.elapsed() < LIMIT, "bounded condition was not reached");
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn gate(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Option<TestGate>>>,
) -> (Receiver<()>, SyncSender<()>) {
    let (reached, arrival) = sync_channel(1);
    let (release, permit) = sync_channel(1);
    slot.set(Some(TestGate {
        reached,
        release: permit,
    }));
    (arrival, release)
}
fn arrive(arrival: &Receiver<()>) {
    arrival.recv_timeout(LIMIT).unwrap();
}
fn outcome(
    attempt: &LiveProcessAttempt,
    expected: LiveProcessTerminalCause,
    forced: bool,
) -> LiveProcessOutcome {
    let result = attempt.wait_collect().unwrap();
    assert_eq!(result.terminal_cause(), expected);
    assert_eq!(attempt.terminal_cause(), Some(expected));
    assert_eq!(result.forced_kill_required(), forced);
    if expected != LiveProcessTerminalCause::Completed {
        assert!(!result.success());
    }
    assert_eq!(
        attempt.cancel(),
        LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
    );
    assert!(matches!(
        attempt.wait_collect(),
        Err(LiveProcessAttemptError::AlreadyCollectedOrCollecting)
    ));
    let snapshot = attempt.snapshot_output().unwrap();
    for (running, terminal) in [
        (snapshot.stdout(), result.stdout()),
        (snapshot.stderr(), result.stderr()),
    ] {
        assert_eq!(running.digest(), None);
        assert!(terminal.digest().is_some());
        assert_eq!(running.head(), terminal.head());
        assert_eq!(running.tail(), terminal.tail());
        assert_eq!(running.total_bytes(), terminal.total_bytes());
        assert_eq!(running.captured_bytes(), terminal.captured_bytes());
        assert_eq!(running.truncated(), terminal.truncated());
    }
    result
}
fn prove_empty(ws: &Workspace, caller: i32) {
    let pid = ws.value("pid");
    assert_eq!(pid, ws.value("pgid"));
    assert_ne!(pid, caller as u32);
    assert!(!process_alive(pid), "direct child must already be reaped");
    assert_eq!(recorded_group_is_empty(pid), Some(true));
    if ws.0.join("descendant-pid").exists() {
        let descendant = ws.value("descendant-pid");
        assert_ne!(descendant, pid);
        assert_eq!(ws.value("descendant-pgid"), pid);
        assert!(!process_alive(descendant));
    }
    assert_eq!(caller_process_group(), caller);
    assert!(process_alive(std::process::id()));
}

#[test]
#[ignore]
#[allow(clippy::zombie_processes)] // The parent is terminated; the test independently proves descendant death/reap.
fn live_probe() {
    assert!(std::env::vars_os().next().is_none());
    assert_eq!(std::io::stdin().read(&mut [0u8]).unwrap(), 0);
    let descendant =
        Path::new("spawn-descendant").exists() && !Path::new("parent-spawned").exists();
    let is_descendant = Path::new("parent-spawned").exists();
    let ignore =
        Path::new("ignore").exists() || (is_descendant && Path::new("descendant-ignore").exists());
    if ignore {
        unsafe extern "C" {
            fn signal(signal: i32, handler: usize) -> usize;
        }
        unsafe {
            signal(15, 1);
        }
    }
    let prefix = if is_descendant { "descendant-" } else { "" };
    fs::write(format!("{prefix}pid"), std::process::id().to_string()).unwrap();
    fs::write(format!("{prefix}pgid"), caller_process_group().to_string()).unwrap();
    if descendant {
        fs::write("parent-spawned", b"1").unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "execution::live_attempt_tests::live_probe",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .spawn()
            .unwrap();
        until(|| Path::new("descendant-ready").exists());
        assert_eq!(
            child.id(),
            fs::read_to_string("descendant-pid")
                .unwrap()
                .parse::<u32>()
                .unwrap()
        );
    }
    let emit = |stream: &str, sink: &mut dyn Write, byte: u8| {
        let n = fs::read_to_string(format!("{stream}-bytes"))
            .ok()
            .map(|n| n.parse::<usize>().unwrap())
            .unwrap_or(0);
        let chunk = [byte; 8192];
        for _ in 0..n / chunk.len() {
            sink.write_all(&chunk).unwrap();
        }
        sink.write_all(&chunk[..n % chunk.len()]).unwrap();
        sink.flush().unwrap();
    };
    std::thread::scope(|scope| {
        scope.spawn(|| emit("stdout", &mut std::io::stdout(), b'O'));
        scope.spawn(|| emit("stderr", &mut std::io::stderr(), b'E'));
    });
    if Path::new("close-output").exists() {
        unsafe extern "C" {
            fn close(fd: i32) -> i32;
        }
        assert_eq!(unsafe { close(1) }, 0);
        assert_eq!(unsafe { close(2) }, 0);
    }
    fs::write(format!("{prefix}ready"), b"1").unwrap();
    if Path::new("exit-now").exists() {
        let code = fs::read_to_string("exit-now").unwrap().parse().unwrap();
        std::process::exit(code);
    }
    until(|| Path::new("release-child").exists());
    std::process::exit(0);
}

#[test]
fn live_natural_success_nonzero_and_exit_before_first_poll() {
    for code in [0, 7] {
        let ws = Workspace::new();
        ws.write("exit-now", code.to_string());
        ws.write("stdout-bytes", b"17");
        ws.write("stderr-bytes", b"23");
        let (arrived, release) = gate(&BEFORE_MONITOR);
        let attempt = ws.start(LIMIT);
        arrive(&arrived);
        ws.ready();
        // Establish real child exit non-reapingly before the first output poll.
        until(|| {
            super::unix_signal::observe_leader_without_reaping(ws.value("pid")).unwrap()
                == super::unix_signal::LeaderState::Exited
        });
        release.send(()).unwrap();
        let result = outcome(&attempt, LiveProcessTerminalCause::Completed, false);
        assert_eq!(result.success(), code == 0);
        assert_eq!(result.exit_code(), Some(code));
        assert!(result.stdout().head().ends_with(&[b'O'; 17]));
        assert_eq!(result.stderr().head(), &[b'E'; 23]);
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn live_cancel_graceful_force_double_cancel_and_poll_running() {
    for forced in [false, true] {
        let ws = Workspace::new();
        if forced {
            ws.write("ignore", b"1");
        }
        ws.write("stderr-bytes", b"23");
        let attempt = ws.start(LIMIT);
        ws.ready();
        until(|| attempt.snapshot_output().unwrap().stderr().total_bytes() == 23);
        assert_eq!(attempt.terminal_cause(), None);
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::CancelAccepted
        );
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
        );
        outcome(&attempt, LiveProcessTerminalCause::Cancelled, forced);
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn live_timeout_graceful_force_and_cancel_after_timeout_ownership() {
    for forced in [false, true] {
        let ws = Workspace::new();
        if forced {
            ws.write("ignore", b"1");
        }
        let (arrived, release) = gate(&BEFORE_MONITOR);
        let (claimed, finish) = gate(&AFTER_CLAIM);
        let attempt = ws.start(Duration::from_millis(150));
        let started = Instant::now();
        arrive(&arrived);
        ws.ready();
        until(|| started.elapsed() >= Duration::from_millis(200));
        release.send(()).unwrap();
        arrive(&claimed);
        assert_eq!(
            attempt.terminal_cause(),
            Some(LiveProcessTerminalCause::TimedOut)
        );
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
        );
        finish.send(()).unwrap();
        outcome(&attempt, LiveProcessTerminalCause::TimedOut, forced);
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn live_cancel_wins_over_completion_and_expired_deadline() {
    let ws = Workspace::new();
    let (arrived, release) = gate(&BEFORE_MONITOR);
    let attempt = ws.start(Duration::from_millis(150));
    let started = Instant::now();
    arrive(&arrived);
    ws.ready();
    assert_eq!(
        attempt.cancel(),
        LiveProcessCancelAcceptance::CancelAccepted
    );
    ws.write("release-child", b"1");
    until(|| {
        super::unix_signal::observe_leader_without_reaping(ws.value("pid")).unwrap()
            == super::unix_signal::LeaderState::Exited
    });
    until(|| started.elapsed() >= Duration::from_millis(200));
    release.send(()).unwrap();
    let result = outcome(&attempt, LiveProcessTerminalCause::Cancelled, false);
    assert_eq!(result.exit_code(), Some(0));
    assert!(!result.success());
}

#[test]
fn live_completion_wins_over_cancel_and_later_deadline() {
    let ws = Workspace::new();
    ws.write("exit-now", b"0");
    let (claimed, release) = gate(&AFTER_CLAIM);
    let attempt = ws.start(Duration::from_secs(2));
    let started = Instant::now();
    arrive(&claimed);
    assert_eq!(
        attempt.terminal_cause(),
        Some(LiveProcessTerminalCause::Completed)
    );
    assert_eq!(
        attempt.cancel(),
        LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
    );
    until(|| started.elapsed() >= Duration::from_millis(2100));
    release.send(()).unwrap();
    assert!(outcome(&attempt, LiveProcessTerminalCause::Completed, false).success());
}

#[test]
fn live_timeout_wins_over_already_exited_but_unclaimed_completion() {
    let ws = Workspace::new();
    ws.write("exit-now", b"0");
    let (arrived, release) = gate(&BEFORE_MONITOR);
    let attempt = ws.start(Duration::from_millis(150));
    let started = Instant::now();
    arrive(&arrived);
    ws.ready();
    until(|| {
        super::unix_signal::observe_leader_without_reaping(ws.value("pid")).unwrap()
            == super::unix_signal::LeaderState::Exited
    });
    until(|| started.elapsed() >= Duration::from_millis(200));
    release.send(()).unwrap();
    let result = outcome(&attempt, LiveProcessTerminalCause::TimedOut, false);
    assert_eq!(result.exit_code(), Some(0));
    assert!(!result.success());
}

#[test]
fn live_stdout_heavy_stderr_heavy_and_simultaneous_bounded_retention() {
    let big = STREAM_CAPTURE_LIMIT_BYTES as usize * 3 + 19;
    for (out, err) in [(big, 0), (0, big), (big, big)] {
        let ws = Workspace::new();
        ws.write("stdout-bytes", out.to_string());
        ws.write("stderr-bytes", err.to_string());
        let attempt = ws.start(LIMIT);
        ws.ready();
        until(|| attempt.snapshot_output().unwrap().stderr().total_bytes() == err as u64);
        let snapshot = attempt.snapshot_output().unwrap();
        for stream in [snapshot.stdout(), snapshot.stderr()] {
            assert!(stream.captured_bytes() <= STREAM_CAPTURE_LIMIT_BYTES);
            assert_eq!(stream.digest(), None);
        }
        ws.write("release-child", b"1");
        let result = outcome(&attempt, LiveProcessTerminalCause::Completed, false);
        assert_eq!(result.stderr().total_bytes(), err as u64);
        // Libtest adds a small stdout banner before the probe's raw bytes.
        let banner = result.stdout().total_bytes() - out as u64;
        assert!(banner > 0 && banner < 512);
        let mut expected_stdout = result.stdout().head()[..banner as usize].to_vec();
        expected_stdout.extend(std::iter::repeat_n(b'O', out));
        assert_eq!(
            result.stdout().digest(),
            Some(expected_digest(&expected_stdout).as_str())
        );
        let expected_stderr = vec![b'E'; err];
        assert_eq!(
            result.stderr().digest(),
            Some(expected_digest(&expected_stderr).as_str())
        );
        for (stream, count, byte) in [(result.stdout(), out, b'O'), (result.stderr(), err, b'E')] {
            assert!(stream.captured_bytes() <= STREAM_CAPTURE_LIMIT_BYTES);
            assert_eq!(
                stream.truncated(),
                count > STREAM_CAPTURE_LIMIT_BYTES as usize
            );
            if count == big {
                assert_eq!(stream.captured_bytes(), STREAM_CAPTURE_LIMIT_BYTES);
                assert_eq!(stream.tail(), vec![byte; STREAM_TAIL_RETENTION_BYTES]);
                assert!(stream.head().ends_with(&[byte; 8192]));
            }
        }
    }
}

#[test]
fn live_owned_descendants_cancel_and_timeout_leave_group_empty() {
    for timeout in [false, true] {
        for forced in [false, true] {
            let caller = caller_process_group();
            let ws = Workspace::new();
            ws.write("spawn-descendant", b"1");
            if forced {
                ws.write("descendant-ignore", b"1");
            }
            let (arrived, release) = gate(&BEFORE_MONITOR);
            let attempt = ws.start(if timeout {
                Duration::from_millis(200)
            } else {
                LIMIT
            });
            let started = Instant::now();
            arrive(&arrived);
            ws.ready();
            assert!(process_alive(ws.value("descendant-pid")));
            assert_eq!(ws.value("descendant-pgid"), ws.value("pgid"));
            if timeout {
                until(|| started.elapsed() >= Duration::from_millis(250));
            } else {
                assert_eq!(
                    attempt.cancel(),
                    LiveProcessCancelAcceptance::CancelAccepted
                );
            }
            release.send(()).unwrap();
            outcome(
                &attempt,
                if timeout {
                    LiveProcessTerminalCause::TimedOut
                } else {
                    LiveProcessTerminalCause::Cancelled
                },
                forced,
            );
            prove_empty(&ws, caller);
        }
    }
}

#[test]
fn live_concurrent_collect_is_typed_and_cancel_remains_available() {
    let ws = Workspace::new();
    let (claimed, release) = gate(&AFTER_CLAIM);
    let attempt = ws.start(LIMIT);
    ws.ready();
    assert_eq!(
        attempt.cancel(),
        LiveProcessCancelAcceptance::CancelAccepted
    );
    arrive(&claimed);
    std::thread::scope(|scope| {
        let collecting = scope.spawn(|| attempt.wait_collect());
        // The first collector's consumption is independently observable through the
        // explicit AlreadyCollecting result; the controller is held at a barrier.
        until(|| super::live_attempt::collection_started_for_test(&attempt));
        assert!(matches!(
            attempt.wait_collect(),
            Err(LiveProcessAttemptError::AlreadyCollectedOrCollecting)
        ));
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
        );
        release.send(()).unwrap();
        assert_eq!(
            collecting.join().unwrap().unwrap().terminal_cause(),
            LiveProcessTerminalCause::Cancelled
        );
    });
}

#[test]
fn live_drop_cancels_and_reaps_owned_group() {
    let ws = Workspace::new();
    ws.write("spawn-descendant", b"1");
    ws.write("descendant-ignore", b"1");
    let caller = caller_process_group();
    let attempt = ws.start(LIMIT);
    ws.ready();
    drop(attempt);
    prove_empty(&ws, caller);
}

#[test]
fn live_shell_cwd_and_unsupported_platform_fail_closed() {
    let ws = Workspace::new();
    let policy = ProcessTimeoutPolicy::new(LIMIT, GRACE).unwrap();
    let shell = ProcessRunRequest::new("/bin/sh", ["-c", "exit 0"], &ws.0, &ws.0).unwrap();
    assert!(matches!(
        start_live_process_attempt(&shell, &policy),
        Err(LiveProcessStartError::Execution(
            ExecutionError::ShellExecutableRejected { .. }
        ))
    ));
    let outside = Workspace::new();
    std::os::unix::fs::symlink(&outside.0, ws.0.join("escape")).unwrap();
    for cwd in [ws.0.join("escape"), ws.0.join("..")] {
        let req = ProcessRunRequest::new(std::env::current_exe().unwrap(), ["--list"], &ws.0, cwd)
            .unwrap();
        assert!(matches!(
            start_live_process_attempt(&req, &policy),
            Err(LiveProcessStartError::Execution(
                ExecutionError::CwdOutsideWorkspace { .. }
            ))
        ));
    }
    let _unsupported = super::runner::inject_unsupported_timeout_platform();
    assert!(matches!(
        start_live_process_attempt(&ws.request(), &policy),
        Err(LiveProcessStartError::Execution(
            ExecutionError::UnsupportedTimeoutPlatform
        ))
    ));
    assert!(!ws.0.join("ready").exists());
}

#[test]
fn live_control_failures_are_typed_consumed_and_do_not_report_success() {
    for fault in [
        super::runner::CAPTURE_TEST_FAIL_FORCE_KILL,
        super::runner::TEST_FAIL_POST_REAP_GROUP_EMPTY,
    ] {
        let ws = Workspace::new();
        ws.write("ignore", b"1");
        super::live_attempt::CONTROLLER_FAULTS.set(fault);
        let attempt = ws.start(LIMIT);
        ws.ready();
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::CancelAccepted
        );
        let error = attempt.wait_collect().unwrap_err();
        if fault == super::runner::CAPTURE_TEST_FAIL_FORCE_KILL {
            assert!(matches!(
                error,
                LiveProcessAttemptError::Execution(ExecutionError::ForceKillFailed { .. })
            ));
        } else {
            assert!(matches!(
                error,
                LiveProcessAttemptError::Execution(
                    ExecutionError::ProcessGroupControlFailed { .. }
                )
            ));
        }
        assert_eq!(
            attempt.terminal_cause(),
            Some(LiveProcessTerminalCause::Cancelled)
        );
        assert_eq!(
            attempt.cancel(),
            LiveProcessCancelAcceptance::AlreadyTerminalOrTerminating
        );
        assert!(matches!(
            attempt.wait_collect(),
            Err(LiveProcessAttemptError::AlreadyCollectedOrCollecting)
        ));
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn live_incremental_snapshot_matches_retention_across_ring_wraps() {
    for (head, tail) in [(7, 11), (0, 11), (7, 0), (0, 0)] {
        let mut retention = super::capture::BoundedStreamRetention::new(head, tail).unwrap();
        let bytes: Vec<u8> = (0..200).collect();
        let mut count = 0;
        for chunk in bytes.chunks(13) {
            retention.push(chunk).unwrap();
            count += chunk.len();
            let snapshot = retention.snapshot().unwrap();
            assert_eq!(snapshot.total_bytes(), count as u64);
            assert_eq!(snapshot.captured_bytes(), count.min(head + tail) as u64);
            assert_eq!(snapshot.truncated(), count > head + tail);
            assert_eq!(snapshot.head(), &bytes[..head.min(count)]);
            let tail_start = head.min(count).max(count.saturating_sub(tail));
            assert_eq!(snapshot.tail(), &bytes[tail_start..count]);
        }
        let snapshot = retention.snapshot().unwrap();
        assert_eq!(snapshot.digest(), None);
        let finished = retention.finish();
        assert_eq!(finished.digest(), Some(expected_digest(&bytes).as_str()));
        assert_eq!(snapshot.head(), finished.head());
        assert_eq!(snapshot.tail(), finished.tail());
    }
}

// Real reader threads drain real child pipes, then wait at EOF. The observation
// hook runs only after join_readers has observed an unfinished reader. Moving
// its private clock makes expiry ordering deterministic without timing sleeps.
fn eof_boundary_case(finish_at_boundary: &[&'static str], expired: bool) {
    use super::live_attempt::{EOF_OBSERVATION, READER_EOF_GATES};
    let ws = Workspace::new();
    ws.write("stderr-bytes", b"23");
    ws.write("spawn-descendant", b"1");
    let mut arrivals = Vec::new();
    let mut releases = Vec::new();
    for stream in ["stdout", "stderr"] {
        let (reached, arrival) = sync_channel(1);
        let (release, permit) = sync_channel(1);
        READER_EOF_GATES.with_borrow_mut(|gates| {
            gates.push((
                stream,
                TestGate {
                    reached,
                    release: permit,
                },
            ))
        });
        arrivals.push(arrival);
        releases.push((stream, release));
    }
    let finished = finish_at_boundary.to_vec();
    let (observed, observation) = sync_channel(1);
    EOF_OBSERVATION.set(Some(Box::new(move |readers, started| {
        for arrival in arrivals {
            arrive(&arrival);
        }
        assert_eq!(readers.len(), 2);
        assert!(readers.iter().all(|(_, reader)| !reader.is_finished()));
        for (stream, release) in &releases {
            if finished.contains(stream) {
                release.send(()).unwrap();
            }
        }
        until(|| {
            readers
                .iter()
                .all(|(stream, reader)| reader.is_finished() == finished.contains(stream))
        });
        *started = Instant::now();
        if expired {
            *started -= Duration::from_secs(2);
        }
        observed.send(()).unwrap();
        if finished.len() != readers.len() {
            // Keep the wedge through the error decision. Resources::drop then
            // releases and joins the test readers, retaining the original error.
            EOF_OBSERVATION.set(Some(Box::new(move |readers, _| {
                assert!(readers.iter().any(|(_, reader)| !reader.is_finished()));
                for (stream, release) in releases {
                    if !finished.contains(&stream) {
                        release.send(()).unwrap();
                    }
                }
                until(|| readers.iter().all(|(_, reader)| reader.is_finished()));
            })));
        }
    })));
    let (arrived, release) = gate(&BEFORE_MONITOR);
    let attempt = ws.start(LIMIT);
    arrive(&arrived);
    ws.ready();
    assert_eq!(
        attempt.cancel(),
        LiveProcessCancelAcceptance::CancelAccepted
    );
    release.send(()).unwrap();
    let result = attempt.wait_collect();
    arrive(&observation);
    if finish_at_boundary.len() == 2 {
        let result = result.expect("EOF completion must collect without ControllerFailed");
        assert_eq!(result.terminal_cause(), LiveProcessTerminalCause::Cancelled);
        // Both the leader and its descendant emit 23 bytes.
        assert_eq!(result.stderr().total_bytes(), 46);
        assert_eq!(attempt.snapshot_output().unwrap().stderr().digest(), None);
        assert!(result.stderr().digest().is_some());
    } else {
        let expected = ["stdout", "stderr"]
            .into_iter()
            .find(|stream| !finish_at_boundary.contains(stream))
            .unwrap();
        match result {
            Err(LiveProcessAttemptError::Execution(ExecutionError::CaptureReaderFailed {
                stream,
                detail,
            })) => {
                assert_eq!(stream, expected);
                assert_eq!(detail, "live reader EOF verification exceeded two seconds");
            }
            other => panic!("expected typed failure for {expected}, got {other:?}"),
        }
    }
    prove_empty(&ws, caller_process_group());
}

#[test]
fn live_eof_boundary_readers_finish_before_deadline() {
    eof_boundary_case(&["stdout", "stderr"], false);
}

#[test]
fn live_eof_boundary_all_readers_finish_between_observations() {
    eof_boundary_case(&["stdout", "stderr"], true);
}

#[test]
fn live_eof_boundary_wedged_reader_is_typed_through_wait_collect() {
    for finished in ["stdout", "stderr"] {
        eof_boundary_case(&[finished], true);
    }
}

#[test]
fn prepared_cancel_keeps_capture_and_rejects_foreign_attempt_without_cancelling_it() {
    let ws = Workspace::new();
    ws.write("stderr-bytes", b"23");
    let attempt = ws.start(LIMIT);
    ws.ready();
    until(|| attempt.snapshot_output().unwrap().stderr().total_bytes() == 23);
    let prepared = attempt.prepare_cancellation().unwrap().unwrap();
    let other_ws = Workspace::new();
    let other = other_ws.start(LIMIT);
    other_ws.ready();
    assert_eq!(
        other.cancel_prepared(&prepared),
        LiveProcessPreparedCancelAcceptance::ForeignAttempt
    );
    assert_eq!(other.terminal_cause(), None);
    // A failed persistence operation cannot keep cancellation from cleaning up.
    use crate::{AttemptEvidenceSinkV1, TrustedAttemptEvidenceSinkV1};
    use std::os::unix::fs::DirBuilderExt;
    let state_dir = ws.0.join("state");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&state_dir)
        .unwrap();
    let mut store =
        receipts_state::TrustedCoreStore::open_exclusive(state_dir.join("state.db")).unwrap();
    let checkpoint=receipts_state::CheckpointRecord::parse_json("p",&serde_json::json!({
        "checkpoint_id":"pre-cancel","workspace_id":"w","attempt_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "head_sha":"a".repeat(40),"captured_at":"2026-11-11T00:00:00Z","kind":"PRE_TERMINATION"
    }).to_string()).unwrap();
    // No admitted attempt exists: the real trusted sink must refuse this write.
    let persistence =
        TrustedAttemptEvidenceSinkV1::new(&mut store).persist_checkpoint(&checkpoint, &[]);
    assert!(matches!(
        persistence,
        Err(receipts_state::StateError::SetupRefused {
            reason: receipts_state::SetupRefusalV1::MissingEvidence
        })
    ));
    assert!(
        store
            .reader()
            .find_checkpoint("p", "pre-cancel")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        attempt.cancel_prepared(&prepared),
        LiveProcessPreparedCancelAcceptance::CancelAccepted
    );
    outcome(&attempt, LiveProcessTerminalCause::Cancelled, false);
    assert_eq!(prepared.output().stderr().head(), &[b'E'; 23]);
    assert_eq!(
        attempt.cancel_prepared(&prepared),
        LiveProcessPreparedCancelAcceptance::AlreadyTerminalOrTerminating
    );
    assert!(attempt.prepare_cancellation().unwrap().is_none());
    prove_empty(&ws, caller_process_group());
    drop(other);
    prove_empty(&other_ws, caller_process_group());
}

#[test]
fn persistence_without_ack_never_delays_timeout_or_drop_cleanup() {
    let ws = Workspace::new();
    ws.write("ignore", b"1");
    let attempt = ws.start(Duration::from_millis(300));
    ws.ready();
    let prepared = attempt.prepare_cancellation().unwrap().unwrap();
    let result = outcome(&attempt, LiveProcessTerminalCause::TimedOut, true);
    assert!(!result.success());
    assert_eq!(
        attempt.cancel_prepared(&prepared),
        LiveProcessPreparedCancelAcceptance::AlreadyTerminalOrTerminating
    );
    prove_empty(&ws, caller_process_group());
    let ws = Workspace::new();
    let attempt = ws.start(LIMIT);
    ws.ready();
    let _prepared = attempt.prepare_cancellation().unwrap().unwrap();
    drop(attempt);
    prove_empty(&ws, caller_process_group());
}

#[test]
fn prepared_cancel_expiry_cannot_steal_the_timeout_claim() {
    let ws = Workspace::new();
    let (arrived, release) = gate(&BEFORE_MONITOR);
    let attempt = ws.start(Duration::from_millis(200));
    arrive(&arrived);
    ws.ready();
    let prepared = attempt.prepare_cancellation().unwrap().unwrap();
    until(|| Instant::now() >= prepared.deadline());
    assert_eq!(
        attempt.cancel_prepared(&prepared),
        LiveProcessPreparedCancelAcceptance::PreparationExpired
    );
    assert_eq!(attempt.terminal_cause(), None);
    release.send(()).unwrap();
    outcome(&attempt, LiveProcessTerminalCause::TimedOut, false);
    prove_empty(&ws, caller_process_group());
}

#[test]
fn cleanup_evidence_acknowledgement_precedes_cancel_and_timeout_signals() {
    for timeout in [false, true] {
        let ws = Workspace::new();
        ws.write("stdout-bytes", b"37");
        let (barrier, requests) = CleanupEvidenceBarrier::channel();
        let report = barrier.report();
        let attempt = start_live_process_attempt_with_cleanup_evidence(
            &ws.request(),
            &ProcessTimeoutPolicy::new(
                if timeout {
                    Duration::from_millis(500)
                } else {
                    LIMIT
                },
                GRACE,
            )
            .unwrap(),
            barrier,
        )
        .unwrap();
        ws.ready();
        if !timeout {
            attempt.cancel();
        }
        let request = requests.recv_timeout(LIMIT).unwrap();
        assert_eq!(
            request.reason,
            if timeout {
                CleanupEvidenceReason::Timeout
            } else {
                CleanupEvidenceReason::Cancellation
            }
        );
        assert!(request.output.stdout().head().ends_with(&[b'O'; 37]));
        assert_eq!(request.output.stdout().digest(), None);
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            process_alive(ws.value("pid")),
            "no signal before acknowledgement"
        );
        assert_eq!(report.status(), CleanupEvidenceStatus::Pending);
        assert!(request.acknowledge());
        let terminal = attempt.wait_collect().unwrap();
        assert_eq!(
            terminal.cleanup_evidence_status(),
            CleanupEvidenceStatus::Acknowledged
        );
        assert_eq!(report.status(), CleanupEvidenceStatus::Acknowledged);
        assert_eq!(
            terminal.terminal_cause(),
            if timeout {
                LiveProcessTerminalCause::TimedOut
            } else {
                LiveProcessTerminalCause::Cancelled
            }
        );
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn cleanup_evidence_missing_or_late_acknowledgement_still_terminates_owned_process() {
    for late in [false, true] {
        let ws = Workspace::new();
        let (barrier, requests) = CleanupEvidenceBarrier::channel();
        let report = barrier.report();
        let attempt = start_live_process_attempt_with_cleanup_evidence(
            &ws.request(),
            &ProcessTimeoutPolicy::new(LIMIT, GRACE).unwrap(),
            barrier,
        )
        .unwrap();
        ws.ready();
        attempt.cancel();
        let request = requests.recv_timeout(LIMIT).unwrap();
        let started = Instant::now();
        if late {
            until(|| report.status() == CleanupEvidenceStatus::Failed);
            assert!(!request.acknowledge());
        } else {
            drop(request);
        }
        let terminal = attempt.wait_collect().unwrap();
        assert!(started.elapsed() < CLEANUP_EVIDENCE_TIMEOUT + Duration::from_secs(3));
        assert_eq!(
            terminal.cleanup_evidence_status(),
            CleanupEvidenceStatus::Failed
        );
        assert_eq!(
            terminal.terminal_cause(),
            LiveProcessTerminalCause::Cancelled
        );
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn cleanup_evidence_covers_natural_completion_and_drop() {
    for natural in [false, true] {
        let ws = Workspace::new();
        let (barrier, requests) = CleanupEvidenceBarrier::channel();
        let report = barrier.report();
        let attempt = start_live_process_attempt_with_cleanup_evidence(
            &ws.request(),
            &ProcessTimeoutPolicy::new(LIMIT, GRACE).unwrap(),
            barrier,
        )
        .unwrap();
        ws.ready();
        if natural {
            ws.write("release-child", b"");
        }
        std::thread::scope(|scope| {
            let finish = scope.spawn(|| {
                if natural {
                    let terminal = attempt.wait_collect().unwrap();
                    assert!(terminal.success());
                    assert_eq!(
                        terminal.cleanup_evidence_status(),
                        CleanupEvidenceStatus::Acknowledged
                    );
                } else {
                    drop(attempt);
                }
            });
            let request = requests.recv_timeout(LIMIT).unwrap();
            assert_eq!(
                request.reason,
                if natural {
                    CleanupEvidenceReason::NaturalCompletion
                } else {
                    CleanupEvidenceReason::Cancellation
                }
            );
            assert!(request.acknowledge());
            finish.join().unwrap();
        });
        assert_eq!(report.status(), CleanupEvidenceStatus::Acknowledged);
        prove_empty(&ws, caller_process_group());
    }
}

#[test]
fn cleanup_evidence_covers_setup_failure_and_controller_unwind() {
    for setup in [false, true] {
        let ws = Workspace::new();
        let (barrier, requests) = CleanupEvidenceBarrier::channel();
        let report = barrier.report();
        // A failed pre-exec hook is an actual post-fork setup failure. The
        // unwind is injected only after a real owned child has been created.
        let customization = super::live_attempt::LaunchCustomization {
            cleanup_evidence: Some(barrier),
            pre_exec: setup.then(|| {
                Box::new(|| Err(std::io::Error::other("owned setup failure")))
                    as super::live_attempt::PreExecHook
            }),
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let controller = scope.spawn(|| {
                let monitor_gate = (!setup).then(|| gate(&BEFORE_MONITOR));
                if !setup {
                    super::live_attempt::START_CONTROLLER_PANIC.set(true);
                }
                match super::live_attempt::start_customized_attempt(
                    &ws.request(),
                    &ProcessTimeoutPolicy::new(LIMIT, GRACE).unwrap(),
                    customization,
                ) {
                    Ok(attempt) => {
                        if let Some((arrived, release)) = monitor_gate {
                            arrive(&arrived);
                            // Publish the complete child identity before injecting its unwind.
                            ws.ready();
                            release.send(()).unwrap();
                        }
                        assert!(attempt.wait_collect().is_err());
                    }
                    Err(_) => assert!(setup),
                }
            });
            let request = requests.recv_timeout(LIMIT).unwrap();
            assert_eq!(
                request.reason,
                if setup {
                    CleanupEvidenceReason::SetupFailure
                } else {
                    CleanupEvidenceReason::ControllerFault
                }
            );
            assert!(request.acknowledge());
            controller.join().unwrap();
        });
        assert_eq!(report.status(), CleanupEvidenceStatus::Acknowledged);
        if !setup {
            prove_empty(&ws, caller_process_group());
        }
    }
}

#[test]
fn cleanup_evidence_child_exit_between_eligibility_and_probe_cannot_bypass_ack() {
    let ws = Workspace::new();
    ws.write("close-output", b"");
    let (arrived, release) = gate(&super::live_attempt::AFTER_COMPLETION_ELIGIBILITY);
    let (barrier, requests) = CleanupEvidenceBarrier::channel();
    let attempt = start_live_process_attempt_with_cleanup_evidence(
        &ws.request(),
        &ProcessTimeoutPolicy::new(LIMIT, GRACE).unwrap(),
        barrier,
    )
    .unwrap();
    ws.ready();
    arrive(&arrived); // Both pipes closed, but the leader was observed alive.
    ws.write("release-child", b"");
    until(|| {
        super::unix_signal::observe_leader_without_reaping(ws.value("pid")).unwrap()
            == super::unix_signal::LeaderState::Exited
    });
    release.send(()).unwrap();
    let request = requests.recv_timeout(LIMIT).unwrap();
    assert_eq!(request.reason, CleanupEvidenceReason::NaturalCompletion);
    assert_eq!(
        super::unix_signal::observe_leader_without_reaping(ws.value("pid")).unwrap(),
        super::unix_signal::LeaderState::Exited,
        "the leader must remain waitable until acknowledgement"
    );
    assert!(request.acknowledge());
    assert!(attempt.wait_collect().unwrap().success());
    prove_empty(&ws, caller_process_group());
}

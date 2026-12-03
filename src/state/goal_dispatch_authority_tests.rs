use std::sync::{Arc, Barrier, Mutex};

use crate::{
    atomic_publication_tests::{Dir, fingerprint},
    recovery_tests::{
        ARTIFACT_BYTES, Artifacts, NoRepository, PROJECT, Supplier, T_AFTER, T_BEFORE, T_BOUND,
        T_DEADLINE, T_LEASE2, authority, binding, digest_of, manifest, rehydration_request,
    },
    tests::{state_epoch, trusted_clock_at},
    write_fault::with_fault,
    *,
};

const GRAPH: &str = "graph";
const ATTEMPT: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const OTHER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const MANIFEST: &str = "manifest-role-1";
const BEFORE_NS: &str = "2026-11-08T09:59:59.999999999Z";
const AFTER_NS: &str = "2026-11-08T10:00:00.000000001Z";
use SetupRefusalV1 as Refusal;
use SetupWriteOutcomeV1 as Outcome;
use StateWriteOperationV1 as Op;

fn grant(store: &TrustedCoreStore, operation: Op) -> StateWriteAdmission {
    let graph_id = matches!(operation, Op::Goal | Op::GoalDispatch).then(|| GRAPH.into());
    store.admit(StateWriteSubjectV1 {
        operation,
        project_id: PROJECT.into(),
        graph_id,
        source_ref: None,
        compiler_id: None,
        policy_id: None,
    })
}

fn graph_grant(
    store: &TrustedCoreStore,
    operation: Op,
    graph: &StateGraphGenesisV1,
) -> StateWriteAdmission {
    let provenance = graph.genesis_provenance();
    store.admit(StateWriteSubjectV1 {
        operation,
        project_id: PROJECT.into(),
        graph_id: Some(GRAPH.into()),
        source_ref: Some(provenance.source_ref().as_str().into()),
        compiler_id: Some(provenance.compiler_id().as_str().into()),
        policy_id: Some("policy".into()),
    })
}

fn graph_fixture() -> StateGraphGenesisV1 {
    let provenance = crate::graph_repository_tests::request(PROJECT, GRAPH)
        .genesis_provenance()
        .clone();
    let node = StateGraphNodeV1::new(
        "n2".into(),
        GRAPH.into(),
        "TASK".into(),
        "PLANNED".into(),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    StateGraphGenesisV1::new(
        PROJECT.into(),
        GRAPH.into(),
        "goal".into(),
        "policy".into(),
        None,
        None,
        None,
        "a".repeat(64),
        vec![node],
        vec![],
        provenance,
    )
    .unwrap()
}

fn setup_error<T>(result: Result<T, StateError>, expected: Refusal) {
    assert!(matches!(result, Err(StateError::SetupRefused { reason }) if reason == expected));
}

fn recovery_error<T>(result: Result<T, StateError>, expected: RecoveryRefusalV1) {
    assert!(
        matches!(result, Err(StateError::RecoveryRefused { reason, .. }) if reason == expected)
    );
}

struct Fixture {
    store: TrustedCoreStore,
    dir: Dir,
    request: GoalDispatchV1,
    lease: DispatchLeaseV1,
}

impl Fixture {
    fn new(reread: bool) -> Self {
        let dir = Dir::new("leased-dispatch");
        let mut store = TrustedCoreStore::open_exclusive(dir.db()).unwrap();
        let graph = graph_fixture();
        store
            .create_initial_graph_v1(
                graph_grant(&store, Op::GraphGenesis, &graph),
                &trusted_clock_at(T_BOUND),
                graph,
            )
            .unwrap();
        store
            .append_context_epoch(
                grant(&store, Op::ContextEpoch),
                ContextEpoch {
                    project_id: PROJECT.into(),
                    epoch: state_epoch(0),
                    advanced_at: T_BOUND.into(),
                    trigger: ContextEpochTrigger::A1Init,
                },
            )
            .unwrap();
        store
            .create_goal_v1(
                grant(&store, Op::Goal),
                &GoalDefinitionV1 {
                    project_id: PROJECT.into(),
                    goal_id: "goal".into(),
                    graph_id: GRAPH.into(),
                    spec_ref: "spec".into(),
                    spec_sha256: "a".repeat(64),
                    dispatch_limit: "2".into(),
                },
                "0",
            )
            .unwrap();
        store
            .create_logical_role(
                grant(&store, Op::LogicalRole),
                LogicalRole {
                    role_id: "role-1".into(),
                    project_id: PROJECT.into(),
                    role_type: LogicalRoleType::RuntimeA2,
                    status: LogicalRoleStatus::Active,
                    current_context_epoch: state_epoch(0),
                    name: None,
                    workstream_id: None,
                    ownership_paths: vec![],
                    integration_branch: None,
                    context_manifest_id: Some(MANIFEST.into()),
                    active_binding_id: None,
                    created_at: None,
                },
            )
            .unwrap();
        store
            .create_context_manifest(
                grant(&store, Op::ContextManifest),
                manifest(
                    MANIFEST,
                    "role-1",
                    0,
                    &digest_of("artifact-arch", ARTIFACT_BYTES),
                ),
            )
            .unwrap();
        let lease = DispatchLeaseV1 {
            manager_role_id: "role-1".into(),
            expected_binding_id: "b1".into(),
            expected_lease_expires_at: T_DEADLINE.into(),
        };
        store
            .rebind_role(
                grant(&store, Op::ExecutorBinding),
                &trusted_clock_at(T_BOUND),
                &RoleRebindRequestV1 {
                    role_id: lease.manager_role_id.clone(),
                    expected_binding_id: None,
                    release_current: None,
                    binding: binding("b1", "role-1", T_DEADLINE),
                    authority: authority(),
                    reason: None,
                },
            )
            .unwrap();
        let mut f = Self {
            store,
            dir,
            lease,
            request: GoalDispatchV1 {
                project_id: PROJECT.into(),
                goal_id: "goal".into(),
                dispatch_id: "dispatch".into(),
                expected_revision: "0".into(),
                context_epoch: "0".into(),
                graph_version: "1".into(),
            },
        };
        if reread {
            assert_eq!(
                f.reread("good", ARTIFACT_BYTES),
                ContextRehydrationStatus::Succeeded
            );
        }
        f
    }

    fn reread(&mut self, id: &'static str, bytes: &[u8]) -> ContextRehydrationStatus {
        let event = match id {
            "good" => "01ARZ3NDEKTSV4RRFFQ69G5FAX",
            "failed" => "01ARZ3NDEKTSV4RRFFQ69G5FAY",
            "changed" => "01ARZ3NDEKTSV4RRFFQ69G5FAZ",
            _ => "01ARZ3NDEKTSV4RRFFQ69G5FB0",
        };
        let admission = grant(&self.store, Op::ContextRehydration);
        let request = rehydration_request(id, MANIFEST, 0, "b1");
        let mut supplier = Supplier(event);
        let result = if id == "failed" {
            self.store.rehydrate_context(
                admission,
                request,
                &mut NoRepository,
                &mut crate::continuation_order_tests::Unreadable,
                &mut supplier,
            )
        } else {
            self.store.rehydrate_context(
                admission,
                request,
                &mut NoRepository,
                &mut Artifacts(bytes.to_vec()),
                &mut supplier,
            )
        };
        result.unwrap().attempt.status
    }

    fn start(id: &str, project: &str, graph: &str, workspace: &str) -> AttemptStart {
        AttemptStart::new(
            AttemptId::parse(id).unwrap(),
            project,
            graph,
            "n2",
            "1",
            AttemptRole::RuntimeA3,
            "child-runtime",
            workspace,
            &"a".repeat(40),
            T_BOUND,
        )
        .unwrap()
    }

    fn attempt() -> AttemptStart {
        Self::start(ATTEMPT, PROJECT, GRAPH, "work")
    }

    fn reserve(&mut self, clock: &dyn TrustedClockV1) -> Result<Outcome, StateError> {
        self.store.reserve_leased_goal_dispatch_v1(
            grant(&self.store, Op::GoalDispatch),
            clock,
            &self.request,
            &Self::attempt(),
            &self.lease,
        )
    }

    fn reader(&self) -> StateReader {
        StateReader::open_existing(self.dir.db()).unwrap()
    }

    fn check(&self, at: &str) -> Result<ContinuationClearanceV1, StateError> {
        self.reader().check_reserved_goal_dispatch_lease_v1(
            &trusted_clock_at(at),
            PROJECT,
            "dispatch",
        )
    }

    fn renew(&mut self, deadline: &str) {
        self.store
            .renew_executor_binding_lease(
                grant(&self.store, Op::ExecutorBinding),
                &trusted_clock_at(T_BEFORE),
                "b1",
                deadline,
            )
            .unwrap();
    }

    fn rebind(&mut self) {
        let mut successor = binding("b2", "role-1", T_LEASE2);
        successor.bound_at = T_AFTER.into();
        self.store
            .rebind_role(
                grant(&self.store, Op::ExecutorBinding),
                &trusted_clock_at(T_AFTER),
                &RoleRebindRequestV1 {
                    role_id: "role-1".into(),
                    expected_binding_id: Some("b1".into()),
                    release_current: Some(ReleaseReason::SessionExhausted),
                    binding: successor,
                    authority: authority(),
                    reason: None,
                },
            )
            .unwrap();
    }
}

#[test]
fn exact_deadline_refuses_and_one_nanosecond_before_commits() {
    let mut f = Fixture::new(true);
    let before = fingerprint(&f.store);
    for at in [T_DEADLINE, AFTER_NS] {
        recovery_error(
            f.reserve(&trusted_clock_at(at)),
            RecoveryRefusalV1::LeaseExpired,
        );
        assert_eq!(fingerprint(&f.store), before);
    }
    assert_eq!(
        f.reserve(&trusted_clock_at(BEFORE_NS)).unwrap(),
        Outcome::Applied
    );
    let reader = f.reader();
    let found = reader
        .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
        .unwrap()
        .unwrap();
    assert_eq!(found.dispatch.attempt_id.as_str(), ATTEMPT);
    assert!(found.dispatch.request == f.request);
    assert_eq!(found.manager, f.lease);
    assert_eq!(found.reserved_at, BEFORE_NS);
    assert_eq!(found.clock_source_id, "test-clock");
    assert_eq!(found.clock_contract_version, "v1");
    assert_eq!(found.clearance.context_manifest_id, MANIFEST);
    assert_eq!(found.clearance.rehydration_attempt_id, "good");
    assert_eq!(
        found.request_sha256,
        "f7d702a254d87463177e955b067009a25ced9d6f55032e6d576bcc97f900f801"
    );
    let attempt = f
        .store
        .reader()
        .find_attempt(&found.dispatch.attempt_id)
        .unwrap()
        .unwrap();
    assert_eq!(attempt.runtime_ref(), "child-runtime");
    assert_eq!(
        f.store
            .reader()
            .find_executor_binding("b1")
            .unwrap()
            .unwrap()
            .runtime_id,
        "runtime-r"
    );
    assert_eq!(
        f.store
            .reader()
            .find_goal_v1(PROJECT, "goal")
            .unwrap()
            .unwrap()
            .dispatches_used,
        "1"
    );
    assert_eq!(f.check(BEFORE_NS).unwrap(), found.clearance);
    recovery_error(f.check(T_DEADLINE), RecoveryRefusalV1::LeaseExpired);
}

struct ClockMustNotSample;
impl TrustedClockV1 for ClockMustNotSample {
    fn sample(&self) -> Result<TrustedTimeSampleV1, StateError> {
        panic!("a replay must not sample the clock");
    }
}

#[test]
fn lost_ack_reopen_and_rebind_replay_keep_the_original_attribution() {
    let mut f = Fixture::new(true);
    assert_eq!(
        f.reserve(&trusted_clock_at(T_BEFORE)).unwrap(),
        Outcome::Applied
    );
    let before = f
        .reader()
        .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
        .unwrap()
        .unwrap();
    let Fixture {
        store,
        dir,
        request,
        lease,
    } = f;
    drop(store);
    let store = TrustedCoreStore::open_exclusive(dir.db()).unwrap();
    let mut f = Fixture {
        store,
        dir,
        request,
        lease,
    };
    recovery_error(f.check(T_AFTER), RecoveryRefusalV1::LeaseExpired);
    f.rebind();
    let image = fingerprint(&f.store);
    assert_eq!(f.reserve(&ClockMustNotSample).unwrap(), Outcome::Replayed);
    assert!(
        f.reader()
            .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
            .unwrap()
            .unwrap()
            == before
    );
    setup_error(f.check(T_AFTER), Refusal::StaleLease);
    for start in [
        Fixture::start(OTHER, PROJECT, GRAPH, "work"),
        Fixture::start(ATTEMPT, PROJECT, GRAPH, "foreign-workspace"),
    ] {
        setup_error(
            f.store.reserve_leased_goal_dispatch_v1(
                grant(&f.store, Op::GoalDispatch),
                &ClockMustNotSample,
                &f.request,
                &start,
                &f.lease,
            ),
            Refusal::ConflictingReplay,
        );
    }
    f.lease.expected_binding_id = "b2".into();
    setup_error(f.reserve(&ClockMustNotSample), Refusal::ConflictingReplay);
    assert_eq!(image, fingerprint(&f.store));
    assert_eq!(
        f.store
            .reader()
            .list_unfinished_attempts(PROJECT)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn lease_deadline_cas_and_read_only_renewal_survive_without_rewriting_authority() {
    let mut f = Fixture::new(true);
    f.renew(T_LEASE2);
    let before = fingerprint(&f.store);
    setup_error(f.reserve(&trusted_clock_at(T_BEFORE)), Refusal::StaleLease);
    assert_eq!(fingerprint(&f.store), before);
    f.lease.expected_lease_expires_at = T_LEASE2.into();
    f.reserve(&trusted_clock_at(T_BEFORE)).unwrap();
    f.renew("2026-11-08T13:00:00.000000000Z");
    let image = fingerprint(&f.store);
    assert!(f.check("2026-11-08T12:30:00.000000000Z").is_ok());
    let found = f
        .reader()
        .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
        .unwrap()
        .unwrap();
    assert_eq!(found.manager.expected_lease_expires_at, T_LEASE2);
    assert_eq!(fingerprint(&f.store), image);
    f.store
        .reader()
        .connection()
        .execute(
            "UPDATE executor_binding SET lease_expires_at=?1 WHERE binding_id='b1'",
            [T_DEADLINE],
        )
        .unwrap();
    setup_error(f.check(T_BEFORE), Refusal::StaleLease);
}

#[test]
fn rehydration_absence_failure_and_change_refuse_before_commit() {
    let mut f = Fixture::new(false);
    for replay in [false, true] {
        if replay {
            f.reread("good", ARTIFACT_BYTES);
            f.reread("failed", b""); // Retains a failed source observation.
        }
        let image = fingerprint(&f.store);
        recovery_error(
            f.reserve(&trusted_clock_at(T_BEFORE)),
            RecoveryRefusalV1::RehydrationRequired,
        );
        assert_eq!(fingerprint(&f.store), image);
    }
    f.reread("fresh", ARTIFACT_BYTES);
    assert_eq!(
        f.reserve(&trusted_clock_at(T_BEFORE)).unwrap(),
        Outcome::Applied
    );

    let mut changed = Fixture::new(true);
    changed.reread("changed", b"changed mandatory artifact");
    let image = fingerprint(&changed.store);
    recovery_error(
        changed.reserve(&trusted_clock_at(T_BEFORE)),
        RecoveryRefusalV1::ChangedSourcesPending,
    );
    assert_eq!(fingerprint(&changed.store), image);
}

#[test]
fn forged_flags_scope_graph_and_stale_epoch_do_not_grant_reservation() {
    let mut f = Fixture::new(false);
    f.store
        .reader()
        .connection()
        .execute(
            "UPDATE executor_binding SET rehydration_completed=1 WHERE binding_id='b1'",
            [],
        )
        .unwrap();
    recovery_error(
        f.reserve(&trusted_clock_at(T_BEFORE)),
        RecoveryRefusalV1::RehydrationRequired,
    );
    f.reread("good", ARTIFACT_BYTES);
    let image = fingerprint(&f.store);
    let clock = trusted_clock_at(T_BEFORE);
    for start in [
        Fixture::start(ATTEMPT, "foreign", GRAPH, "work"),
        Fixture::start(ATTEMPT, PROJECT, "foreign-graph", "work"),
    ] {
        assert!(
            f.store
                .reserve_leased_goal_dispatch_v1(
                    grant(&f.store, Op::GoalDispatch),
                    &clock,
                    &f.request,
                    &start,
                    &f.lease,
                )
                .is_err()
        );
    }
    f.request.graph_version = "2".into();
    setup_error(f.reserve(&clock), Refusal::ForeignEvidence);
    f.request.graph_version = "1".into();
    assert_eq!(image, fingerprint(&f.store));
    f.store
        .advance_context_epoch(
            grant(&f.store, Op::ContextEpoch),
            PROJECT,
            T_BEFORE,
            ContextEpochTrigger::ArchitectureChange,
            &["role-1".into()],
        )
        .unwrap();
    let image = fingerprint(&f.store);
    setup_error(f.reserve(&clock), Refusal::StaleEpoch);
    assert_eq!(image, fingerprint(&f.store));
}

#[test]
fn roles_bindings_and_clock_refuse_without_writing() {
    for sql in [
        "UPDATE executor_binding SET bound_at='bad' WHERE binding_id='b1'",
        "UPDATE executor_binding SET bound_at='2026-11-08T09:31:00.000000000Z' WHERE binding_id='b1'",
        "UPDATE executor_binding SET lease_expires_at='bad' WHERE binding_id='b1'",
        "UPDATE executor_binding SET released_at='2026-11-08T09:00:00.000000000Z' WHERE binding_id='b1'",
    ] {
        let mut f = Fixture::new(true);
        f.store.reader().connection().execute_batch(sql).unwrap();
        let image = fingerprint(&f.store);
        assert!(f.reserve(&trusted_clock_at(T_BEFORE)).is_err(), "{sql}");
        assert_eq!(image, fingerprint(&f.store));
    }
    let mut f = Fixture::new(true);
    f.lease.manager_role_id = "missing".into();
    setup_error(
        f.reserve(&trusted_clock_at(T_BEFORE)),
        Refusal::MissingEvidence,
    );
    let foreign = f.store.admit(StateWriteSubjectV1 {
        operation: Op::LogicalRole,
        project_id: "other".into(),
        graph_id: None,
        source_ref: None,
        compiler_id: None,
        policy_id: None,
    });
    let mut other_role = f
        .store
        .reader()
        .find_logical_role("role-1")
        .unwrap()
        .unwrap();
    other_role.role_id = "foreign-role".into();
    other_role.project_id = "other".into();
    other_role.active_binding_id = None;
    other_role.context_manifest_id = None;
    f.store.create_logical_role(foreign, other_role).unwrap();
    let image = fingerprint(&f.store);
    f.lease.manager_role_id = "foreign-role".into();
    setup_error(
        f.reserve(&trusted_clock_at(T_BEFORE)),
        Refusal::ForeignEvidence,
    );
    f.lease.manager_role_id = "role-1".into();
    for (source, contract, at) in [
        ("foreign-clock", "v1", T_BEFORE),
        ("test-clock", "v2", T_BEFORE),
        ("test-clock", "v1", "2026-11-08T08:59:59.999999999Z"),
    ] {
        let mut clock = trusted_clock_at(at);
        clock.0.clock_source_id = source.into();
        clock.0.clock_contract_version = contract.into();
        assert!(matches!(
            f.reserve(&clock),
            Err(StateError::TrustedClockContinuityUnbound { .. }
                | StateError::TrustedClockRegression { .. })
        ));
    }
    assert_eq!(image, fingerprint(&f.store));

    let evidence = RoleChangeEvidenceV1 {
        changed_at: CanonicalTimestampV1::parse(T_BEFORE).unwrap(),
        reason: None,
    };
    f.store
        .transition_logical_role_status(
            grant(&f.store, Op::LogicalRole),
            "role-1",
            LogicalRoleStatus::Active,
            LogicalRoleStatus::Suspended,
            &evidence,
        )
        .unwrap();
    recovery_error(
        f.reserve(&trusted_clock_at(T_BEFORE)),
        RecoveryRefusalV1::RoleNotActive,
    );
    f.store
        .release_executor_binding(
            grant(&f.store, Op::ExecutorBinding),
            "b1",
            T_BEFORE,
            ReleaseReason::SessionExhausted,
        )
        .unwrap();
    f.store
        .set_logical_role_active_binding(
            grant(&f.store, Op::LogicalRole),
            "role-1",
            Some("b1"),
            None,
            &evidence,
        )
        .unwrap();
    f.store
        .transition_logical_role_status(
            grant(&f.store, Op::LogicalRole),
            "role-1",
            LogicalRoleStatus::Suspended,
            LogicalRoleStatus::Retired,
            &evidence,
        )
        .unwrap();
    let image = fingerprint(&f.store);
    assert!(f.reserve(&trusted_clock_at(T_BEFORE)).is_err());
    assert_eq!(image, fingerprint(&f.store));
}

#[test]
fn every_write_boundary_rolls_back_time_attribution_attempt_and_budget() {
    let mut clean = Fixture::new(true);
    let (result, boundaries) = with_fault(None, || clean.reserve(&trusted_clock_at(T_BEFORE)));
    assert_eq!(result.unwrap(), Outcome::Applied);
    assert_eq!(boundaries, 5);
    for boundary in 1..=boundaries {
        let mut f = Fixture::new(true);
        let image = fingerprint(&f.store);
        let (result, seen) = with_fault(Some(boundary), || f.reserve(&trusted_clock_at(T_BEFORE)));
        assert!(matches!(
            result,
            Err(StateError::InternalQueryFailed { .. })
        ));
        assert_eq!(seen, boundary);
        assert_eq!(image, fingerprint(&f.store));
        assert!(
            f.reader()
                .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.reserve(&trusted_clock_at(T_BEFORE)).unwrap(),
            Outcome::Applied
        );
    }
}

#[test]
fn synthetic_consumer_only_hands_off_fresh_applied_after_live_check() {
    let f = Arc::new(Mutex::new(Fixture::new(true)));
    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let fixture = Arc::clone(&f);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let mut f = fixture.lock().unwrap();
                let applied = f.reserve(&trusted_clock_at(T_BEFORE)).unwrap() == Outcome::Applied;
                applied && f.check(T_BEFORE).is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|launched| *launched)
            .count(),
        1
    );
    let mut f = f.lock().unwrap();
    assert_eq!(
        f.reserve(&trusted_clock_at(T_AFTER)).unwrap(),
        Outcome::Replayed
    );
    assert!(f.check(T_AFTER).is_err());
    let image = fingerprint(&f.store);
    let settlement = grant(&f.store, Op::GoalDispatch);
    f.store
        .resolve_goal_dispatch_v1(
            settlement,
            PROJECT,
            "dispatch",
            LaunchResolutionV1::NotLaunched,
            "fixture:result",
        )
        .unwrap();
    setup_error(f.check(T_BEFORE), Refusal::SettledDispatch);
    assert_eq!(
        f.store
            .reader()
            .list_unfinished_attempts(PROJECT)
            .unwrap()
            .len(),
        1
    );
    assert_ne!(image, fingerprint(&f.store));
}

#[test]
fn legacy_tuple_cannot_gain_attribution_and_tagged_corruption_refuses() {
    let mut f = Fixture::new(true);
    f.store
        .reserve_goal_dispatch_v1(
            grant(&f.store, Op::GoalDispatch),
            &f.request,
            &Fixture::attempt(),
        )
        .unwrap();
    assert!(
        f.reader()
            .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
            .unwrap()
            .is_none()
    );
    setup_error(f.check(T_BEFORE), Refusal::MissingDispatchAuthority);
    setup_error(f.reserve(&ClockMustNotSample), Refusal::ConflictingReplay);
    assert_eq!(
        f.store
            .reserve_goal_dispatch_v1(
                grant(&f.store, Op::GoalDispatch),
                &f.request,
                &Fixture::attempt()
            )
            .unwrap(),
        Outcome::Replayed
    );

    for mutation in [
        "json_remove(request_json,'$.body.manager')",
        "json_set(request_json,'$.body.manager.expected_binding_id','bad')",
        "json_set(request_json,'$.format','unknown-version')",
    ] {
        let mut f = Fixture::new(true);
        f.reserve(&trusted_clock_at(T_BEFORE)).unwrap();
        let conn = f.store.reader().connection();
        let definition: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name='goal_dispatch_no_update'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute_batch(&format!("DROP TRIGGER goal_dispatch_no_update; UPDATE goal_dispatch SET request_json={mutation}; {definition};")).unwrap();
        assert!(
            f.reader()
                .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
                .is_err()
        );
        assert!(f.reserve(&ClockMustNotSample).is_err());
    }
    let mut f = Fixture::new(true);
    f.reserve(&trusted_clock_at(T_BEFORE)).unwrap();
    let conn = f.store.reader().connection();
    let definition: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name='attempt_started_no_update'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute_batch(&format!(
        "DROP TRIGGER attempt_started_no_update; UPDATE attempt_started SET runtime_ref='changed'; {definition};"
    )).unwrap();
    assert!(
        f.reader()
            .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
            .is_err()
    );
    assert!(f.reserve(&ClockMustNotSample).is_err());
}

#[test]
fn final_check_revalidates_the_original_reread_graph_and_epoch() {
    for change in [
        "failed", "fresh", "released", "graph", "epoch", "manifest", "changed",
    ] {
        let mut f = Fixture::new(true);
        f.reserve(&trusted_clock_at(T_BEFORE)).unwrap();
        match change {
            "failed" | "fresh" => {
                f.reread(
                    change,
                    if change == "failed" {
                        b""
                    } else {
                        ARTIFACT_BYTES
                    },
                );
            }
            "released" => {
                f.store
                    .release_executor_binding(
                        grant(&f.store, Op::ExecutorBinding),
                        "b1",
                        T_BEFORE,
                        ReleaseReason::SessionExhausted,
                    )
                    .unwrap();
            }
            "manifest" => {
                f.store
                    .supersede_context_manifest(
                        grant(&f.store, Op::LogicalRole),
                        "role-1",
                        &state_epoch(0),
                        MANIFEST,
                        manifest(
                            "new-manifest",
                            "role-1",
                            0,
                            &digest_of("artifact-arch", ARTIFACT_BYTES),
                        ),
                        &RoleChangeEvidenceV1 {
                            changed_at: CanonicalTimestampV1::parse(T_BEFORE).unwrap(),
                            reason: None,
                        },
                    )
                    .unwrap();
            }
            "changed" => {
                f.reread("changed", b"changed");
            }
            "graph" => {
                let graph = graph_fixture();
                let mutation = StateGraphMutationV1::parse_json(r#"{"mutation_id":"change","graph_id":"graph","parent_version":1,"resulting_version":2,"actor":{"role":"USER"},"reason":"fixture","created_at":"2026-11-08T09:30:00Z","operations":[{"op":"SET_NODE_STATE","node_id":"n2"}]}"#).unwrap();
                f.store
                    .append_graph_mutation_v1(
                        graph_grant(&f.store, Op::GraphMutation, &graph),
                        &trusted_clock_at(T_BEFORE),
                        mutation,
                        StateGraphSnapshotV1::new("2".into(), "1".into(), graph).unwrap(),
                    )
                    .unwrap();
            }
            "epoch" => {
                f.store
                    .advance_context_epoch(
                        grant(&f.store, Op::ContextEpoch),
                        PROJECT,
                        T_BEFORE,
                        ContextEpochTrigger::ArchitectureChange,
                        &["role-1".into()],
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let image = fingerprint(&f.store);
        assert!(f.check(T_BEFORE).is_err(), "{change}");
        assert!(
            f.reader()
                .find_goal_dispatch_authority_v1(PROJECT, "dispatch")
                .unwrap()
                .is_some()
        );
        assert_eq!(image, fingerprint(&f.store));
    }
}

#[test]
fn head_29_barrier_rolls_back_and_preserves_v28_ledger_objects_and_identity() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("goal-dispatch-v28");
    let p = dir.db();
    let old =
        SqliteStateRepository::open_with_migrations(&p, &crate::migrations::registered()[..28])
            .unwrap();
    let identity = old.store_identity().unwrap();
    assert_eq!(old.schema_version().unwrap(), 28);
    let conn = old.connection();
    let schema = |conn: &rusqlite::Connection| {
        let mut stmt = conn
            .prepare("SELECT type,name,sql FROM sqlite_master ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    };
    let before = schema(conn);
    conn.execute_batch("CREATE TRIGGER fail29 BEFORE INSERT ON state_schema_version WHEN NEW.version=29 BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    drop(old);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(TrustedCoreStore::open_exclusive(&p).is_err());
    assert!(StateReader::open_existing(&p).is_err());
    assert!(TrustedCoreStore::migrate_exclusive(&p).is_err());
    let conn = rusqlite::Connection::open(&p).unwrap();
    crate::graph_repository::verify_v28(&conn, GraphPhase::Read).unwrap();
    conn.execute_batch("DROP TRIGGER fail29;").unwrap();
    assert_eq!(schema(&conn), before);
    drop(conn);
    let (store, head) = TrustedCoreStore::migrate_exclusive(&p).unwrap();
    assert_eq!(head, 29);
    assert_eq!(store.store_id(), identity);
    assert_eq!(schema(store.reader().connection()), before);
    drop(store);
    assert_eq!(
        TrustedCoreStore::open_exclusive(&p).unwrap().store_id(),
        identity
    );
}

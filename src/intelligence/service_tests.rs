//! Controlled producers and review-feedback fixtures. No provider account,
//! network client, runtime launch, or inferred native capability.
use std::{collections::BTreeMap, sync::LazyLock};

use receipts_runtime_adapters::RuntimeAuthStatus;
use receipts_state::{DecisionRecordKind, EventType};

use super::refresh::*;
use super::service::*;
use crate::cost_estimator::CostPlan;
use crate::intelligence::{
    LifecycleEvidence, LifecycleState, LifecycleTransition, VerificationPath,
};
use crate::persistence::{RoutingStatePort, sha256_hex};
use crate::policy_eligibility::{
    ModelRoutingDateTimeV1, PolicyEvidenceLabel, PolicyStatus, ProviderPolicyEligibility,
    TechnicalStatus,
};
use crate::registry::persistence_tests::persist_registry_ops;
use crate::registry::{
    CapabilityId, CapabilitySubject, PersistentRegistry, ProviderId, ProviderModelList,
};
use crate::router::managed::*;
use crate::test_state::*;
use crate::wire::encode_routing_request;
use crate::*;

fn request(
    class: RoutingTaskClass,
    constraints: Option<RoutingRequestConstraints>,
) -> RoutingRequest {
    RoutingRequest::new(
        RoutingRequestNonTemporalCore::try_new(
            "fixture-request".into(),
            Some("fixture-task".into()),
            RoutingRequestRole::Implementer,
            class,
            RoutingQualityFloor::Economy,
            vec!["coding".into()],
            None,
            None,
            None,
            constraints,
            None,
        )
        .unwrap(),
        None,
    )
}

fn request_digest(request: &RoutingRequest) -> String {
    sha256_hex(encode_routing_request(request).as_bytes())
}

fn persist_ops(core: &mut CoreHarness, specs: &[Spec]) -> PersistentRegistry {
    // Keep legacy dated fixtures intact while establishing current managed pair capabilities.
    persist_registry_ops(
        core,
        registry_ops(specs).into_iter().map(|mut op| {
            if let RegistryOp::Evidence(e) = &mut op
                && matches!(e.subject, CapabilitySubject::ModelRuntimePair { .. })
            {
                e.observation.observed_at = ts(NOW);
            }
            op
        }),
    )
}

fn context<'a>(
    now: &'a ModelRoutingDateTimeV1,
    inputs: &'a BTreeMap<RegistryCandidateIdentity, LiveCandidateEvidence>,
    preferences: &'a Preferences,
) -> LiveRouteContext<'a> {
    static CAPABILITY_CUTOFF: LazyLock<ModelRoutingDateTimeV1> = LazyLock::new(|| ts(NOW));
    LiveRouteContext {
        project_id: PROJECT,
        inputs,
        execution_context: CONTEXT,
        now,
        freshness_cutoff: &CAPABILITY_CUTOFF,
        mode: RoutingDecisionMode::AutoCurrent,
        wait_budget_seconds: 100,
        budget: Budget::Uncapped,
        safety: SafetyStatus::Permitted,
        ranking: RankingPolicy::default(),
        preferences,
        difficulty: DifficultyHint::High,
        user_choice: None,
        audited_trial: None,
        previous_provider: None,
    }
}

fn observed_policy(
    provider: &str,
    runtime: &str,
    credential_mode: &str,
    context: &str,
    status: PolicyStatus,
    verified: &str,
    deadline: Option<&str>,
) -> ProviderPolicyEligibility {
    ProviderPolicyEligibility::try_new(
        provider.into(),
        runtime.into(),
        credential_mode.into(),
        TechnicalStatus::Connected,
        status,
        Some(vec![context.into()]),
        ts(verified),
        Some("fixture-policy-primary-source".into()),
        PolicyEvidenceLabel::VerifiedCurrentSelfFetched,
        Some(Some("fixture-terms".into())),
        None,
        deadline.map(|d| Some(ts(d))),
        Some(Some("fixture-policy-claim".into())),
    )
    .unwrap()
}

fn observed_candidate(
    id: &RegistryCandidateIdentity,
    request: &RoutingRequest,
    status: PolicyStatus,
    price: Option<f64>,
) -> LiveCandidateEvidence {
    let p = id.provider_id().as_str();
    let r = id.runtime_id().as_str();
    LiveCandidateEvidence {
        connection_id: "fixture-connection".into(),
        credential_mode: "USER_API".into(),
        authorized: true,
        auth: Some(AuthObservation {
            provider_id: p.into(),
            runtime_id: r.into(),
            credential_mode: "USER_API".into(),
            connection_id: "fixture-connection".into(),
            status: RuntimeAuthStatus::Connected,
            observation: obs(EvidenceConfidence::LocalEmpirical, NOW),
        }),
        policy: Some(observed_policy(
            p, r, "USER_API", CONTEXT, status, NOW, None,
        )),
        availability: Some(availability(
            p,
            id.model_id().as_str(),
            r,
            AvailabilityStateKind::Available,
            NOW,
        )),
        quote: Some(CostPlan {
            request_sha256: request_digest(request),
            implementation: price,
            repair: price,
            review: Some(6.0),
            escalation: Some(8.0),
            cost_class: EstimatedCostClass::Medium,
            observation: obs(EvidenceConfidence::OfficialVerified, NOW),
        }),
        prior: None,
    }
}

struct FixtureModelList {
    report: ModelListObservation,
    requested: Vec<ProviderId>,
}

impl ModelListProducer for FixtureModelList {
    fn model_list(&mut self, provider: &ProviderId) -> ModelListObservation {
        self.requested.push(provider.clone());
        self.report.clone()
    }
}

fn reported_list(provider: &ProviderId, models: &[&str], at: &str) -> ModelListObservation {
    ModelListObservation::Known {
        provider: provider.clone(),
        list: ProviderModelList {
            models: models
                .iter()
                .map(|m| registry::ModelId::try_new((*m).into()).unwrap())
                .collect(),
            observation: obs(EvidenceConfidence::OfficialVerified, at),
        },
    }
}

fn fixture_feedback(
    id: &RegistryCandidateIdentity,
    request: &RoutingRequest,
    number: u32,
    outcome: ModelObservationOutcome,
    difficulty: DifficultyHint,
    excluded: bool,
    cost: Option<f64>,
) -> ModelObservation {
    ModelObservation::try_new(
        format!("fixture-feedback-{}-{number}", id.model_id().as_str()),
        id.provider_id().as_str().into(),
        id.model_id().as_str().into(),
        id.runtime_id().as_str().into(),
        Some(format!("fixture-review-subject-{number}")),
        request.core().task_class().as_str().into(),
        outcome,
        Some(0),
        Some(cost),
        Some(Some(5)),
        Some(Some(2.0)),
        Some(cost),
        Some(difficulty),
        Some(excluded),
        ts(NOW),
    )
    .unwrap()
}

fn decisive(plan: &RoutingPlan) -> &str {
    plan.routed()
        .decision
        .selection_reason()
        .unwrap()
        .decisive_factor()
        .unwrap()
}

#[test]
fn controlled_c_d_e_policy_fixtures_bind_context_and_return_distinct_reasons() {
    let scenarios = [
        (
            include_str!(
                "../../build-control/orchestrator-architecture/fixtures/admission/C_anthropic_subscription_worker_denied.json"
            ),
            PolicyStatus::VerifiedDisallowed,
            "FREE_PRO_MAX_SUBSCRIPTION",
            "anthropic",
            "fixture-cli",
        ),
        (
            include_str!(
                "../../build-control/orchestrator-architecture/fixtures/admission/D_openai_subscription_worker_unresolved.json"
            ),
            PolicyStatus::NeedsReview,
            "CHATGPT_CONSUMER_SUBSCRIPTION",
            "openai",
            "fixture-cli",
        ),
        (
            include_str!(
                "../../build-control/orchestrator-architecture/fixtures/admission/E_openai_user_api_allowed.json"
            ),
            PolicyStatus::VerifiedAllowed,
            "USER_API",
            "openai",
            "codex-cli",
        ),
    ];
    for (json, status, credential, provider, runtime) in scenarios {
        let control: serde_json::Value = serde_json::from_str(json).unwrap();
        let axes = &control["axis_results"];
        assert_eq!(axes["provider_auth"]["provider_id"], provider);
        assert_eq!(axes["provider_auth"]["technical_status"], "CONNECTED");
        assert_eq!(axes["provider_policy"]["policy_status"], status.as_str());
        let execution_context = axes["provider_policy"]["execution_context"]
            .as_str()
            .unwrap();
        assert_eq!(
            control["selected_runtime"]
                .as_str()
                .unwrap_or("fixture-cli"),
            runtime
        );
        let spec = Spec::frontier(provider, "fixture-model", runtime);
        let mut store = CoreHarness::new("cde-fixture");
        let mut service =
            RoutingIntelligence::new(persist_ops(&mut store, &[spec]), FreshnessPolicy::default());
        let id = enumerate_registry_candidates(service.registry())
            .pop()
            .unwrap();
        let request = request(RoutingTaskClass::FrontierImplementation, None);
        let mut producer_input = observed_candidate(&id, &request, status, None);
        producer_input.credential_mode = credential.into();
        producer_input.auth.as_mut().unwrap().credential_mode = credential.into();
        producer_input.policy = Some(observed_policy(
            provider,
            runtime,
            credential,
            execution_context,
            status,
            NOW,
            None,
        ));
        let inputs = BTreeMap::from([(id, producer_input)]);
        let (now, preferences) = (ts(NOW), Preferences::default());
        let mut context = context(&now, &inputs, &preferences);
        context.execution_context = execution_context;
        let plan = service
            .plan(&store, &request, &context, "decision".into(), None)
            .unwrap();
        let decision = &plan.routed().decision;
        let selected = control["outcome"] == "ALLOW";
        assert_eq!(decision.selected_provider(), selected.then_some(provider));
        assert_eq!(decision.selected_runtime(), selected.then_some(runtime));
        if !selected {
            assert_eq!(decisive(&plan), control["denial_reason"].as_str().unwrap());
        }
        store.admit_request(PROJECT, &request);
        service
            .publish(&mut store, &CoreHarness::scope(), &plan)
            .unwrap();
        assert_eq!(
            store.events(&[EventType::ExecutorSelected]),
            usize::from(selected)
        );
    }
}

#[test]
fn auth_deadline_availability_and_safety_fail_on_their_own_axes() {
    let mut store = CoreHarness::new("fresh-gates");
    let specs = [
        Spec::frontier("p1", "m1", "r"),
        Spec::frontier("p2", "m2", "r"),
    ];
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
    let ids = enumerate_registry_candidates(service.registry());
    let req = request(RoutingTaskClass::FrontierImplementation, None);
    let mut one = observed_candidate(&ids[0], &req, PolicyStatus::VerifiedAllowed, Some(2.0));
    one.auth.as_mut().unwrap().observation.observed_at = ts("2026-11-08T09:58:00Z");
    one.policy = Some(observed_policy(
        "p1",
        "r",
        "USER_API",
        CONTEXT,
        PolicyStatus::VerifiedAllowed,
        NOW,
        Some(NOW),
    ));
    one.availability = Some(availability(
        "p1",
        "m1",
        "r",
        AvailabilityStateKind::RateLimited,
        NOW,
    ));
    let two = observed_candidate(&ids[1], &req, PolicyStatus::VerifiedAllowed, Some(2.0));
    let mut inputs = BTreeMap::from([(ids[0].clone(), one), (ids[1].clone(), two)]);
    let (now, preferences) = (ts(NOW), Preferences::default());
    let q = service
        .list_candidates(&store, &req, &context(&now, &inputs, &preferences))
        .unwrap();
    let row = &q.candidates[1];
    assert_eq!(row.auth, RuntimeAuthStatus::Unknown);
    assert_eq!(row.policy, PolicyStatus::Unknown);
    assert_eq!(row.availability, AvailabilityStateKind::RateLimited);
    for reason in [
        "AUTH:UNKNOWN",
        "PROVIDER_POLICY:REVERIFICATION_DEADLINE_PASSED",
        "AVAILABILITY:RATE_LIMITED",
    ] {
        assert!(row.reasons.iter().any(|r| r == reason));
    }
    let one = inputs.get_mut(&ids[0]).unwrap();
    one.availability = Some(availability(
        "p1",
        "m1",
        "r",
        AvailabilityStateKind::Available,
        FRESH,
    ));
    let q = service
        .list_candidates(&store, &req, &context(&now, &inputs, &preferences))
        .unwrap();
    assert_eq!(q.candidates[1].availability, AvailabilityStateKind::Unknown);

    inputs.get_mut(&ids[0]).unwrap().availability = Some(availability(
        "p1",
        "m1",
        "r",
        AvailabilityStateKind::PolicyBlocked,
        FRESH,
    ));
    let plan = service
        .plan(
            &store,
            &req,
            &context(&now, &inputs, &preferences),
            "blocked".into(),
            None,
        )
        .unwrap();
    assert_eq!(
        plan.routed().decision.outcome(),
        RoutingDecisionOutcome::Blocked
    );
    assert_eq!(decisive(&plan), "SAFETY:POLICY_BLOCKED");
    store.admit_request(PROJECT, &req);
    service
        .publish(&mut store, &CoreHarness::scope(), &plan)
        .unwrap();
    inputs.get_mut(&ids[0]).unwrap().availability = Some(availability(
        "p1",
        "m1",
        "r",
        AvailabilityStateKind::Available,
        NOW,
    ));
    let ctx = context(&now, &inputs, &preferences);
    assert!(matches!(
        service.plan(&store, &req, &ctx, "bypass".into(), Some("blocked".into())),
        Err(IntelligenceError::InvalidFallback)
    ));
}

#[test]
fn one_eligible_provider_reports_no_second_instead_of_falling_back() {
    let mut store = CoreHarness::new("provider-diversity");
    let specs = [
        Spec::frontier("p1", "m1", "r"),
        Spec::frontier("p2", "m2", "r"),
    ];
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
    let ids = enumerate_registry_candidates(service.registry());
    let req = request(
        RoutingTaskClass::FrontierReview,
        Some(
            RoutingRequestConstraints::try_new(Some("p1".into()), None, None, None, None).unwrap(),
        ),
    );
    let inputs = BTreeMap::from([
        (
            ids[0].clone(),
            observed_candidate(&ids[0], &req, PolicyStatus::VerifiedAllowed, None),
        ),
        (
            ids[1].clone(),
            observed_candidate(&ids[1], &req, PolicyStatus::NeedsReview, None),
        ),
    ]);
    let (now, preferences) = (ts(NOW), Preferences::default());
    let ctx = context(&now, &inputs, &preferences);
    let q = service.list_candidates(&store, &req, &ctx).unwrap();
    assert_eq!(
        q.cross_provider,
        CrossProviderStatus::UnavailableNoSecondEligibleRuntime
    );
    assert!(q.candidates.iter().all(|r| !r.eligible()));
    let plan = service
        .plan(&store, &req, &ctx, "one-provider".into(), None)
        .unwrap();
    assert_eq!(decisive(&plan), "UNAVAILABLE_NO_SECOND_ELIGIBLE_RUNTIME");
}

#[test]
fn scoped_refresh_keeps_history_detects_new_models_and_ages_safely() {
    let mut store = CoreHarness::new("scoped-refresh");
    let scope = CoreHarness::scope();
    let mut service = RoutingIntelligence::new(
        persist_ops(
            &mut store,
            &[Spec::frontier("p1", "established", "runtime")],
        ),
        FreshnessPolicy::default(),
    );
    let (p, new, r) = ids("p1", "new-frontier", "runtime");
    let (other, _, _) = ids("p2", "ignored", "runtime");
    let now = ts(NOW);
    let mut fixture = FixtureModelList {
        report: reported_list(&p, &["new-frontier", "established"], NOW),
        requested: vec![],
    };
    store.arm(Fault::AckLost);
    assert!(
        service
            .refresh_models(
                &mut store,
                &scope,
                &p,
                &now,
                RefreshTrigger::Ttl,
                &mut fixture
            )
            .is_err()
    );
    assert!(service.registry().model(p.as_str(), new.as_str()).is_none());
    assert_eq!(
        service
            .refresh_models(
                &mut store,
                &scope,
                &p,
                &now,
                RefreshTrigger::Ttl,
                &mut fixture
            )
            .unwrap(),
        RefreshResult::Updated
    );
    assert_eq!(
        service
            .refresh_models(
                &mut store,
                &scope,
                &p,
                &now,
                RefreshTrigger::Ttl,
                &mut fixture
            )
            .unwrap(),
        RefreshResult::Cached
    );
    assert_eq!(fixture.requested, [p.clone(), p.clone()]);
    assert!(service.registry().provider(other.as_str()).is_none());
    assert_eq!(store.events(&[EventType::ModelDiscovered]), 2);
    let mut reopened = PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap();
    assert_eq!(reopened.registry(), service.registry());
    assert_eq!(
        reopened
            .registry()
            .model("p1", "new-frontier")
            .unwrap()
            .lifecycle_state(),
        LifecycleState::Unassessed
    );
    reopened
        .associate_runtime(
            &mut store,
            &scope,
            p.clone(),
            new,
            r,
            obs(EvidenceConfidence::Unverified, NOW),
        )
        .unwrap();

    let mut service = RoutingIntelligence::new(reopened, FreshnessPolicy::default());
    let req = request(RoutingTaskClass::SecurityCriticalCode, None);
    let inputs: BTreeMap<_, _> = enumerate_registry_candidates(service.registry())
        .into_iter()
        .map(|id| {
            (
                id.clone(),
                observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, Some(2.0)),
            )
        })
        .collect();
    fixture.report = ModelListObservation::Failed;
    for _ in 0..2 {
        assert_eq!(
            service
                .refresh_models(
                    &mut store,
                    &scope,
                    &p,
                    &now,
                    RefreshTrigger::CriticalDispatch,
                    &mut fixture
                )
                .unwrap(),
            RefreshResult::Failed
        );
    }
    let (at, preferences) = (ts(NOW), Preferences::default());
    let mut ctx = context(&at, &inputs, &preferences);
    ctx.mode = RoutingDecisionMode::AskOnUncertainty;
    let q = service.list_candidates(&store, &req, &ctx).unwrap();
    assert_eq!(q.candidates[0].identity.model_id().as_str(), "established");
    assert_eq!(
        q.candidates[0].availability,
        AvailabilityStateKind::Degraded
    );
    assert!(
        q.candidates[1]
            .reasons
            .contains(&"LIFECYCLE:UNASSESSED".into())
    );
    let plan = service
        .plan(&store, &req, &ctx, "ask-stale".into(), None)
        .unwrap();
    assert_eq!(
        plan.routed().decision.outcome(),
        RoutingDecisionOutcome::UserInputRequired
    );
    assert!(plan.routed().decision.registry_freshness().stale());

    fixture.report = ModelListObservation::Unknown;
    let tomorrow = ts("2026-11-09T10:00:00Z");
    assert_eq!(
        service
            .refresh_models(
                &mut store,
                &scope,
                &p,
                &tomorrow,
                RefreshTrigger::Ttl,
                &mut fixture
            )
            .unwrap(),
        RefreshResult::Unknown
    );
    assert_eq!(
        service
            .registry()
            .model_list("p1")
            .unwrap()
            .observation
            .observed_at,
        now
    );
    assert_eq!(store.events(&[EventType::ModelDiscovered]), 2);
}

#[test]
fn durable_calibration_replays_preserves_exclusions_and_ranks_total_cost() {
    use ModelObservationOutcome::*;
    let mut store = CoreHarness::new("calibration");
    let scope = CoreHarness::scope();
    let specs = [
        Spec::frontier("a", "cheap", "r").tier(RoutingQualityFloor::Economy),
        Spec::frontier("b", "frontier", "r"),
    ];
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
    let ids = enumerate_registry_candidates(service.registry());
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let now = ts(NOW);
    let first = fixture_feedback(
        &ids[0],
        &req,
        0,
        Rejected,
        DifficultyHint::High,
        false,
        Some(1.0),
    );
    store.arm(Fault::Rollback);
    assert!(
        service
            .record_feedback(&mut store, &scope, &first, &now)
            .is_err()
    );
    assert_eq!(store.records(DecisionRecordKind::ModelObservation), 0);
    store.arm(Fault::AckLost);
    assert!(
        service
            .record_feedback(&mut store, &scope, &first, &now)
            .is_err()
    );
    store.reopen();
    assert!(
        service
            .record_feedback(&mut store, &scope, &first, &now)
            .unwrap()
            .replayed
    );
    let conflict = fixture_feedback(
        &ids[0],
        &req,
        0,
        AcceptedFirstPass,
        DifficultyHint::High,
        false,
        None,
    );
    assert!(
        service
            .record_feedback(&mut store, &scope, &conflict, &now)
            .is_err()
    );
    let bad = fixture_feedback(
        &ids[0],
        &req,
        88,
        RuntimeFailure,
        DifficultyHint::High,
        false,
        Some(-1.0),
    );
    assert!(
        service
            .record_feedback(&mut store, &scope, &bad, &now)
            .is_err()
    );

    for (i, outcome, difficulty, excluded) in [
        (1, Rejected, DifficultyHint::High, false),
        (2, Rejected, DifficultyHint::High, false),
        (3, Rejected, DifficultyHint::High, false),
        (4, AcceptedFirstPass, DifficultyHint::High, false),
        (5, Rejected, DifficultyHint::High, true),
        (6, RuntimeFailure, DifficultyHint::High, true),
        (7, Timeout, DifficultyHint::High, false),
        (8, Rejected, DifficultyHint::Low, false),
    ] {
        service
            .record_feedback(
                &mut store,
                &scope,
                &fixture_feedback(&ids[0], &req, i, outcome, difficulty, excluded, None),
                &now,
            )
            .unwrap();
    }
    for i in 0..5 {
        service
            .record_feedback(
                &mut store,
                &scope,
                &fixture_feedback(
                    &ids[1],
                    &req,
                    i,
                    AcceptedFirstPass,
                    DifficultyHint::High,
                    false,
                    Some(14.0),
                ),
                &now,
            )
            .unwrap();
    }
    assert_eq!(store.records(DecisionRecordKind::ModelObservation), 14);
    store.reopen();
    service = RoutingIntelligence::new(
        PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap(),
        FreshnessPolicy::default(),
    );
    let cal = service
        .calibration(
            &store,
            &ids[0],
            RoutingTaskClass::EconomyDocs,
            DifficultyHint::High,
            &now,
        )
        .unwrap();
    assert_eq!(cal.quality_samples(), 5);
    assert_eq!(cal.rejection_rate(), Some(0.8));
    let (lo, hi) = cal.rejection_interval().unwrap();
    assert!(lo < 0.8 && hi > 0.8 && hi - lo > 0.4);
    assert_eq!(
        (cal.excluded, cal.runtime_failures, cal.timeouts),
        (2, 1, 1)
    );
    assert_eq!(cal.mean_cost.mean, Some(1.0));

    let inputs = BTreeMap::from([
        (
            ids[0].clone(),
            observed_candidate(&ids[0], &req, PolicyStatus::VerifiedAllowed, Some(1.0)),
        ),
        (
            ids[1].clone(),
            observed_candidate(&ids[1], &req, PolicyStatus::VerifiedAllowed, Some(8.0)),
        ),
    ]);
    let prefs = Preferences::default();
    let mut ctx = context(&now, &inputs, &prefs);
    let small = service.list_candidates(&store, &req, &ctx).unwrap();
    assert_eq!(small.candidates[0].rejection_probability, None);
    ctx.ranking.minimum_quality_samples = 5;
    let ranked = service.list_candidates(&store, &req, &ctx).unwrap();
    // 1 + 6 + 7*(.8 + .64 + .512) + 8*.4096 = 23.9408.
    assert!((ranked.candidates[1].cost.expected.unwrap() - 23.9408).abs() < 1e-10);
    assert_eq!(ranked.candidates[0].cost.expected, Some(14.0));
    let plan = service
        .plan(&store, &req, &ctx, "cost-ranking".into(), None)
        .unwrap();
    assert_eq!(plan.routed().decision.selected_model(), Some("frontier"));
    assert_eq!(decisive(&plan), "EXPECTED_COST_TO_ACCEPTED_RESULT");
    assert_eq!(
        plan.routed()
            .decision
            .registry_freshness()
            .calibration_sample_size(),
        Some(Some(5))
    );
}

#[test]
fn pins_preferences_and_unknown_quotes_cannot_bypass_budget_or_floor() {
    let mut store = CoreHarness::new("protected-filters");
    let specs = [
        Spec::frontier("a", "economy", "r").tier(RoutingQualityFloor::Economy),
        Spec::frontier("b", "frontier", "r"),
    ];
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
    let ids = enumerate_registry_candidates(service.registry());
    let pinned = request(
        RoutingTaskClass::FrontierImplementation,
        Some(
            RoutingRequestConstraints::try_new(None, None, Some("economy".into()), None, None)
                .unwrap(),
        ),
    );
    let inputs: BTreeMap<_, _> = ids
        .iter()
        .map(|id| {
            (
                id.clone(),
                observed_candidate(id, &pinned, PolicyStatus::VerifiedAllowed, Some(2.0)),
            )
        })
        .collect();
    let now = ts(NOW);
    let prefs = Preferences {
        prefer_provider: Some("a".into()),
        ..Preferences::default()
    };
    let plan = service
        .plan(
            &store,
            &pinned,
            &context(&now, &inputs, &prefs),
            "floor".into(),
            None,
        )
        .unwrap();
    assert_eq!(decisive(&plan), "ASK_PIN_INELIGIBLE");
    assert!(
        plan.routed().decision.alternative_candidates().unwrap()[0]
            .rejection_reason()
            .contains("QUALITY_FLOOR_UNMET")
    );

    let docs = request(RoutingTaskClass::EconomyDocs, None);
    let mut inputs = BTreeMap::from([
        (
            ids[0].clone(),
            observed_candidate(&ids[0], &docs, PolicyStatus::VerifiedAllowed, Some(1.0)),
        ),
        (
            ids[1].clone(),
            observed_candidate(&ids[1], &docs, PolicyStatus::VerifiedAllowed, Some(2.0)),
        ),
    ]);
    for input in inputs.values_mut() {
        input.prior = Some(RejectionPrior {
            task_class: RoutingTaskClass::EconomyDocs,
            difficulty: DifficultyHint::High,
            probability: 0.1,
            observation: obs(EvidenceConfidence::IndependentVerified, NOW),
        });
    }
    let no_pref = Preferences::default();
    let docs_pin = request(
        RoutingTaskClass::EconomyDocs,
        Some(
            RoutingRequestConstraints::try_new(
                None,
                None,
                Some("economy".into()),
                None,
                Some(Some(35.0)),
            )
            .unwrap(),
        ),
    );
    let mut pinned_inputs = inputs.clone();
    for input in pinned_inputs.values_mut() {
        input.quote.as_mut().unwrap().request_sha256 = request_digest(&docs_pin);
    }
    let choice = service
        .plan(
            &store,
            &docs_pin,
            &context(&now, &pinned_inputs, &no_pref),
            "expensive-pin".into(),
            None,
        )
        .unwrap();
    assert_eq!(
        choice.routed().decision.outcome(),
        RoutingDecisionOutcome::Blocked
    );
    assert_eq!(decisive(&choice), "BUDGET:PLAN_EXCEEDS_LIMIT");

    pinned_inputs.get_mut(&ids[0]).unwrap().availability = Some(availability(
        "a",
        "economy",
        "r",
        AvailabilityStateKind::ProviderDown,
        NOW,
    ));
    let choice = service
        .plan(
            &store,
            &docs_pin,
            &context(&now, &pinned_inputs, &no_pref),
            "unavailable-pin".into(),
            None,
        )
        .unwrap();
    assert_eq!(decisive(&choice), "ASK_PIN_INELIGIBLE");
    assert!(
        choice.routed().decision.alternative_candidates().unwrap()[0]
            .rejection_reason()
            .contains("AVAILABILITY:PROVIDER_DOWN")
    );

    let plan = service
        .plan(
            &store,
            &docs,
            &context(&now, &inputs, &no_pref),
            "docs".into(),
            None,
        )
        .unwrap();
    assert_eq!(plan.routed().decision.selected_model(), Some("economy"));
    inputs
        .get_mut(&ids[0])
        .unwrap()
        .quote
        .as_mut()
        .unwrap()
        .implementation = Some(-1.0);
    let mut ctx = context(&now, &inputs, &no_pref);
    let query = service.list_candidates(&store, &docs, &ctx).unwrap();
    assert_eq!(query.candidates[1].cost.expected, None);
    assert_eq!(query.candidates[1].cost_class, EstimatedCostClass::Unknown);
    assert_eq!(
        service
            .plan(&store, &docs, &ctx, "unknown".into(), None)
            .unwrap()
            .routed()
            .decision
            .selected_model(),
        Some("frontier")
    );
    ctx.budget = Budget::Remaining(39.0);
    ctx.preferences = &prefs;
    let plan = service
        .plan(&store, &docs, &ctx, "budget".into(), None)
        .unwrap();
    assert_eq!(
        plan.routed().decision.outcome(),
        RoutingDecisionOutcome::Blocked
    );
    let reasons: Vec<_> = plan
        .routed()
        .decision
        .alternative_candidates()
        .unwrap()
        .iter()
        .map(|a| a.rejection_reason())
        .collect();
    assert_eq!(
        reasons,
        ["BUDGET:PLAN_COST_UNKNOWN", "BUDGET:PLAN_EXCEEDS_LIMIT"]
    );
    ctx.budget = Budget::Remaining(40.0);
    assert_eq!(
        service
            .plan(&store, &docs, &ctx, "budget-allows".into(), None)
            .unwrap()
            .routed()
            .decision
            .selected_model(),
        Some("frontier")
    );
    ctx.budget = Budget::Remaining(0.0);
    assert_eq!(
        decisive(
            &service
                .plan(&store, &docs, &ctx, "exhausted".into(), None)
                .unwrap()
        ),
        "BUDGET:EXHAUSTED"
    );
}

#[test]
fn explicit_choice_is_current_request_bound_and_publication_is_replay_safe() {
    let mut store = CoreHarness::new("user-controlled");
    let scope = CoreHarness::scope();
    let mut service = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("p", "model", "runtime")]),
        FreshnessPolicy::default(),
    );
    let id = enumerate_registry_candidates(service.registry())
        .pop()
        .unwrap();
    let req = request(RoutingTaskClass::FrontierImplementation, None);
    let (now, prefs) = (ts(NOW), Preferences::default());
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, Some(1.0)),
    )]);
    let mut ctx = context(&now, &inputs, &prefs);
    ctx.mode = RoutingDecisionMode::UserControlled;
    let ask = service
        .plan(&store, &req, &ctx, "ask".into(), None)
        .unwrap();
    assert_eq!(decisive(&ask), "ASK_USER_CONTROLLED");
    let bad_choice = UserChoice {
        project_id: PROJECT.into(),
        execution_context: CONTEXT.into(),
        connection_id: "fixture-connection".into(),
        request_sha256: "wrong".into(),
        candidate: id,
        source: source(),
    };
    ctx.user_choice = Some(&bad_choice);
    assert!(matches!(
        service.plan(&store, &req, &ctx, "bad".into(), None),
        Err(IntelligenceError::Routing(
            ManagedRouteError::InvalidUserChoice
        ))
    ));
    let choice = UserChoice {
        request_sha256: request_digest(&req),
        project_id: bad_choice.project_id.clone(),
        execution_context: bad_choice.execution_context.clone(),
        connection_id: bad_choice.connection_id.clone(),
        candidate: bad_choice.candidate.clone(),
        source: bad_choice.source.clone(),
    };
    ctx.user_choice = Some(&choice);
    let selected = service
        .plan(&store, &req, &ctx, "confirmed".into(), None)
        .unwrap();
    assert_eq!(selected.routed().decision.selected_model(), Some("model"));
    store.admit_request(PROJECT, &req);
    let first = service.publish(&mut store, &scope, &selected).unwrap();
    let replay = service.publish(&mut store, &scope, &selected).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.events, first.events);
    assert_eq!(store.events(&[EventType::UserRoutingInput]), 1);
    ctx.safety = SafetyStatus::Pending;
    assert_eq!(
        service
            .plan(&store, &req, &ctx, "unsafe".into(), None)
            .unwrap()
            .routed()
            .decision
            .outcome(),
        RoutingDecisionOutcome::Blocked
    );
}

#[test]
fn assessed_calibration_trial_is_bounded_and_requires_feedback_to_promote() {
    let mut store = CoreHarness::new("trial");
    let scope = CoreHarness::scope();
    let mut spec = Spec::frontier("p", "model", "r").tier(RoutingQualityFloor::Economy);
    spec.routable = false;
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &[spec]), FreshnessPolicy::default());
    let id = enumerate_registry_candidates(service.registry())
        .pop()
        .unwrap();
    let now = ts(NOW);
    for (target, evidence) in [
        (
            LifecycleState::Unassessed,
            LifecycleEvidence::ReadyForAssessment,
        ),
        (
            LifecycleState::CapabilityVerified,
            LifecycleEvidence::CapabilityVerification(VerificationPath {
                runtime_id: id.runtime_id().clone(),
                required_capabilities: vec![CapabilityId::try_new("coding".into()).unwrap()],
            }),
        ),
        (
            LifecycleState::Calibrating,
            LifecycleEvidence::BoundedCalibrationAdmission { authorized: true },
        ),
    ] {
        service
            .registry_owner()
            .try_transition(
                &mut store,
                &scope,
                id.provider_id(),
                id.model_id(),
                LifecycleTransition {
                    target,
                    evidence,
                    observation: obs(EvidenceConfidence::OfficialVerified, NOW),
                },
            )
            .unwrap();
    }
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, Some(1.0)),
    )]);
    let prefs = Preferences::default();
    let mut ctx = context(&now, &inputs, &prefs);
    assert!(
        service
            .list_candidates(&store, &req, &ctx)
            .unwrap()
            .candidates
            .iter()
            .all(|c| !c.eligible())
    );
    ctx.audited_trial = Some(&id);
    assert!(
        service
            .list_candidates(&store, &req, &ctx)
            .unwrap()
            .candidates
            .iter()
            .all(|c| !c.eligible())
    );
    ctx.budget = Budget::Remaining(37.0);
    assert!(
        service
            .list_candidates(&store, &req, &ctx)
            .unwrap()
            .candidates[0]
            .eligible()
    );
    let policy = CalibrationPromotion {
        task_class: RoutingTaskClass::EconomyDocs,
        difficulty: DifficultyHint::High,
        minimum_samples: 4,
        minimum_first_pass_rate: 0.75,
    };
    let evidence = obs(EvidenceConfidence::LocalEmpirical, NOW);
    assert!(matches!(
        service.promote_calibrated(&mut store, &scope, &id, policy, evidence.clone(), &now),
        Err(IntelligenceError::InsufficientCalibration)
    ));
    for i in 0..4 {
        service
            .record_feedback(
                &mut store,
                &scope,
                &fixture_feedback(
                    &id,
                    &req,
                    i,
                    ModelObservationOutcome::AcceptedFirstPass,
                    DifficultyHint::High,
                    false,
                    None,
                ),
                &now,
            )
            .unwrap();
    }
    service
        .promote_calibrated(&mut store, &scope, &id, policy, evidence, &now)
        .unwrap();
    assert_eq!(
        service
            .registry()
            .model("p", "model")
            .unwrap()
            .lifecycle_state(),
        LifecycleState::Routable
    );
}

#[test]
fn routing_metrics_have_numeric_aggregates_only() {
    use super::metrics::SpendTotals;
    let mut store = CoreHarness::new("metrics");
    let mut spec = Spec::frontier("p-opaque-fixture-secret", "m", "r");
    spec.tiers.push((
        RoutingQualityFloor::Economy,
        Some(registry::CapabilityValue::Unknown),
        EvidenceConfidence::Unverified,
        NOW,
    ));
    let mut service = RoutingIntelligence::new(
        persist_ops(&mut store, &[spec]),
        FreshnessPolicy {
            capability_seconds: 8 * 86_400,
            ..FreshnessPolicy::default()
        },
    );
    let id = enumerate_registry_candidates(service.registry())
        .pop()
        .unwrap();
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let (now, cutoff, prefs) = (ts(NOW), ts(CUTOFF), Preferences::default());
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, None),
    )]);
    let ctx = context(&now, &inputs, &prefs);
    let plan = service
        .plan(&store, &req, &ctx, "metrics".into(), None)
        .unwrap();
    store.admit_request(PROJECT, &req);
    for _ in 0..2 {
        service
            .publish(&mut store, &CoreHarness::scope(), &plan)
            .unwrap();
    }
    let metrics = service
        .metrics(
            Some(SpendTotals {
                routing: 2.0,
                total: 8.0,
            }),
            &now,
            &cutoff,
        )
        .unwrap();
    assert_eq!(metrics.routing_overhead_fraction, Some(0.25));
    assert_eq!(
        (metrics.registry_slots, metrics.unknown_registry_slots),
        (4, 1)
    );
    assert_eq!(metrics.registry_unknown_ratio, Some(0.25));
    assert_eq!(
        (
            metrics.decisions,
            metrics.economy_selections,
            metrics.economy_escalations
        ),
        (1, 1, 1)
    );
    assert_eq!(metrics.economy_escalation_rate, Some(1.0));
    assert!(!format!("{metrics:?}").contains("fixture"));
    assert_eq!(
        service
            .metrics(None, &now, &cutoff)
            .unwrap()
            .routing_overhead_fraction,
        None
    );
}

#[test]
fn capability_refresh_is_scoped_and_native_unknown_stays_unknown() {
    use crate::registry::{CapabilityEvidence, CapabilitySubject, CapabilityValue};
    use receipts_runtime_adapters::{
        InstallState, Provider, RuntimeCapabilities, RuntimeObservation,
    };
    let mut store = CoreHarness::new("fixture-capability");
    let scope = CoreHarness::scope();
    let mut service = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("p", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let (p, m, r) = ids("p", "m", "r");
    let now = ts(NOW);
    let subject = CapabilitySubject::Model {
        provider_id: p.clone(),
        model_id: m,
    };
    let cap = CapabilityId::try_new("long_context".into()).unwrap();
    let refresh = |trigger| CapabilityRefresh {
        subject: &subject,
        capability: &cap,
        trigger,
        independent_benchmark: false,
    };
    let evidence = CapabilityEvidence {
        subject: subject.clone(),
        capability: cap.clone(),
        value: Some(CapabilityValue::Boolean(true)),
        observation: obs(EvidenceConfidence::OfficialVerified, NOW),
        sample_size: None,
    };
    assert_eq!(
        service
            .refresh_capability(
                &mut store,
                &scope,
                refresh(RefreshTrigger::MissingCapability),
                &now,
                || Ok(Some(evidence.clone()))
            )
            .unwrap(),
        RefreshResult::Updated
    );
    assert_eq!(
        service
            .refresh_capability(
                &mut store,
                &scope,
                refresh(RefreshTrigger::Ttl),
                &now,
                || panic!("fresh capability should be cached")
            )
            .unwrap(),
        RefreshResult::Cached
    );
    assert_eq!(
        service
            .refresh_capability(
                &mut store,
                &scope,
                refresh(RefreshTrigger::Requested),
                &now,
                || Err(())
            )
            .unwrap(),
        RefreshResult::Failed
    );
    let old = service
        .registry()
        .capability_evidence(&subject, cap.as_str())
        .unwrap();
    assert_eq!(old, &[evidence]);

    let mut native = Provider {
        provider_id: "p",
        display_name: "Fixture native CLI",
        auth_state: RuntimeAuthStatus::Unknown,
        health: RuntimeObservation::Unknown,
        models: RuntimeObservation::Unknown,
        usage: RuntimeObservation::Unknown,
        quota: RuntimeObservation::Unknown,
        install_state: InstallState::Installed,
        last_refreshed_at: None,
        capabilities: RuntimeCapabilities::Unknown,
    };
    assert_eq!(
        service
            .refresh_models(
                &mut store,
                &scope,
                &p,
                &now,
                RefreshTrigger::Requested,
                &mut native
            )
            .unwrap(),
        RefreshResult::Unknown
    );
    assert!(service.registry().model_list("p").is_none());
    let evidence = obs(EvidenceConfidence::LocalEmpirical, NOW);
    assert!(
        service
            .refresh_runtime(
                &mut store,
                &scope,
                (&p, &r),
                &native.capabilities,
                evidence,
                &now
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn security_critical_defaults_favor_quality_over_the_cheaper_plan() {
    let mut store = CoreHarness::new("quality-priority");
    let specs = [
        Spec::frontier("a", "cheaper", "r"),
        Spec::frontier("b", "stronger", "r"),
    ];
    let mut service =
        RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
    let ids = enumerate_registry_candidates(service.registry());
    let req = request(RoutingTaskClass::SecurityCriticalCode, None);
    let inputs = ids
        .into_iter()
        .zip([(1.0, 0.25), (8.0, 0.10)])
        .map(|(id, (price, p))| {
            let mut input =
                observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, Some(price));
            input.prior = Some(RejectionPrior {
                task_class: RoutingTaskClass::SecurityCriticalCode,
                difficulty: DifficultyHint::High,
                probability: p,
                observation: obs(EvidenceConfidence::IndependentVerified, NOW),
            });
            (id, input)
        })
        .collect();
    let (now, prefs) = (ts(NOW), Preferences::default());
    let ctx = context(&now, &inputs, &prefs);
    let query = service.list_candidates(&store, &req, &ctx).unwrap();
    assert!(
        query.candidates[0].cost.expected.unwrap() > query.candidates[1].cost.expected.unwrap()
    );
    let plan = service
        .plan(&store, &req, &ctx, "security-quality".into(), None)
        .unwrap();
    assert_eq!(plan.routed().decision.selected_model(), Some("stronger"));
    assert_eq!(decisive(&plan), "QUALITY_PRIORITY");
}

mod repair;

mod refresh_repair;

use super::*;
use crate::registry::{
    CapabilityEvidence, CapabilityOutcome, CapabilitySubject, CapabilityValue, Compatibility,
};

#[test]
fn safety_lineage_refuses_stale_publication_and_replanning_after_reopen() {
    for safety in [SafetyStatus::Pending, SafetyStatus::PolicyBlocked] {
        let mut store = CoreHarness::new("hold-reopen");
        let specs = [
            Spec::frontier("a", "first", "r"),
            Spec::frontier("b", "second", "r"),
        ];
        let mut routing =
            RoutingIntelligence::new(persist_ops(&mut store, &specs), FreshnessPolicy::default());
        let ids = enumerate_registry_candidates(routing.registry());
        let request = request(RoutingTaskClass::FrontierImplementation, None);
        let now = ts(NOW);
        let prefs = Preferences::default();
        let mut inputs = BTreeMap::from([
            (
                ids[0].clone(),
                observed_candidate(&ids[0], &request, PolicyStatus::VerifiedAllowed, None),
            ),
            (
                ids[1].clone(),
                observed_candidate(&ids[1], &request, PolicyStatus::VerifiedAllowed, None),
            ),
        ]);
        let scope = CoreHarness::scope();
        store.admit_request(PROJECT, &request);
        let selected = routing
            .plan(
                &store,
                &request,
                &context(&now, &inputs, &prefs),
                "selected".into(),
                None,
            )
            .unwrap();
        let original = routing.publish(&mut store, &scope, &selected).unwrap();
        let stale = routing
            .plan(
                &store,
                &request,
                &context(&now, &inputs, &prefs),
                "stale".into(),
                None,
            )
            .unwrap();
        let mut ctx = context(&now, &inputs, &prefs);
        ctx.safety = safety;
        let hold = routing
            .plan(&store, &request, &ctx, "hold".into(), None)
            .unwrap();
        let extended_hold = crate::wire::decode_routing_decision(
            &crate::wire::encode_routing_decision(&hold.routed().decision)
                .replace(decisive(&hold), "SAFETY:REVIEW_PENDING"),
        )
        .unwrap();
        assert_eq!(
            crate::persistence::safety_hold_reason(&extended_hold),
            Some("SAFETY:SAFETY_CHECK_PENDING")
        );
        store.arm(Fault::AckLost);
        assert!(
            crate::persistence::persist_managed_decision(
                &mut store,
                &scope,
                &hold.routed().decision
            )
            .is_err()
        );
        assert_eq!(store.events(&[EventType::ExecutorSelected]), 1);
        store.reopen();
        let mut routing = RoutingIntelligence::new(
            PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap(),
            FreshnessPolicy::default(),
        );
        let replay = routing.publish(&mut store, &scope, &selected).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.events, original.events);
        assert!(routing.publish(&mut store, &scope, &hold).unwrap().replayed);
        inputs.get_mut(&ids[0]).unwrap().authorized = false;
        let later = ts("2026-11-08T10:00:01Z");
        let mut ctx = context(&later, &inputs, &prefs);
        ctx.previous_provider = Some("a");
        for predecessor in [None, Some("selected")] {
            let replan = routing
                .plan(
                    &store,
                    &request,
                    &ctx,
                    "replan".into(),
                    predecessor.map(str::to_owned),
                )
                .unwrap();
            assert_eq!(
                replan.routed().decision.outcome(),
                RoutingDecisionOutcome::Blocked
            );
            assert_eq!(decisive(&replan), decisive(&hold));
        }
        assert!(
            routing
                .list_candidates(&store, &request, &ctx)
                .unwrap()
                .candidates
                .iter()
                .all(|c| !c.eligible())
        );
        assert!(matches!(
            routing.publish(&mut store, &scope, &stale),
            Err(IntelligenceError::DurableSafetyHold)
        ));
        assert_eq!(store.events(&[EventType::ExecutorSelected]), 1);
        assert_eq!(
            crate::persistence::durable_safety_hold::<()>(
                store.reader(),
                "unrelated-project",
                request.core().request_id()
            )
            .unwrap(),
            None
        );
        let other_request = crate::wire::decode_routing_request(
            &encode_routing_request(&request).replace("fixture-request", "unrelated-request"),
        )
        .unwrap();
        assert_eq!(
            routing
                .plan(&store, &other_request, &ctx, "unrelated".into(), None)
                .unwrap()
                .routed()
                .decision
                .selected_provider(),
            Some("b")
        );
    }
}

#[test]
fn managed_uses_latest_capability_without_rewriting_legacy_history() {
    let mut store = CoreHarness::new("correction-reopen");
    let scope = CoreHarness::scope();
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let (provider_id, model_id, runtime_id) = ids("a", "m", "r");
    let subject = CapabilitySubject::ModelRuntimePair {
        provider_id: provider_id.clone(),
        model_id: model_id.clone(),
        runtime_id: runtime_id.clone(),
    };
    let cap = CapabilityId::try_new("coding".into()).unwrap();
    let corrected = ts("2026-11-08T10:00:00.2Z");
    for name in ["coding", "preferred-skill"] {
        for (at, value) in [
            (NOW, false),
            (corrected.as_str(), true),
            ("2026-11-08T10:00:00.3Z", false),
        ] {
            routing
                .registry_owner()
                .record_capability(
                    &mut store,
                    &scope,
                    CapabilityEvidence {
                        subject: subject.clone(),
                        capability: CapabilityId::try_new(name.into()).unwrap(),
                        value: Some(CapabilityValue::Boolean(value)),
                        observation: obs(EvidenceConfidence::OfficialVerified, at),
                        sample_size: None,
                    },
                )
                .unwrap();
        }
    }
    store.reopen();
    let mut routing = RoutingIntelligence::new(
        PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap(),
        FreshnessPolicy::default(),
    );
    assert_eq!(
        routing
            .registry()
            .compatibility(&provider_id, &model_id, &runtime_id, &cap),
        Compatibility::Unsupported
    );
    let request = request(RoutingTaskClass::FrontierImplementation, None);
    let mut wire: serde_json::Value =
        serde_json::from_str(&encode_routing_request(&request)).unwrap();
    wire["preferred_capabilities"] = serde_json::json!(["preferred-skill"]);
    let request = crate::wire::decode_routing_request(&wire.to_string()).unwrap();
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &request, PolicyStatus::VerifiedAllowed, None),
    )]);
    let prefs = Preferences::default();
    let ctx = context(&corrected, &inputs, &prefs);
    let decision = routing
        .plan(&store, &request, &ctx, "corrected".into(), None)
        .unwrap();
    assert_eq!(decision.routed().decision.selected_provider(), Some("a"));
    let evidence = decision.routed().decision.capability_evidence().unwrap();
    for name in ["coding", "preferred-skill"] {
        let dates: Vec<_> = evidence
            .iter()
            .filter(|e| e.capability() == name)
            .map(|e| e.observed_at())
            .collect();
        assert_eq!(dates, [&corrected]);
    }
    let stale_time = ts("2026-11-15T10:00:01Z");
    let refresh = CapabilityRefresh {
        subject: &subject,
        capability: &cap,
        trigger: RefreshTrigger::Ttl,
        independent_benchmark: false,
    };
    assert_eq!(
        routing
            .refresh_capability(&mut store, &scope, refresh, &stale_time, || Ok(None))
            .unwrap(),
        RefreshResult::Unknown
    );
}

#[test]
fn latest_unknown_or_conflict_does_not_cache_after_reopen() {
    let mut store = CoreHarness::new("cache-reopen");
    let scope = CoreHarness::scope();
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let (provider_id, model_id, _) = ids("a", "m", "r");
    let subject = CapabilitySubject::Model {
        provider_id,
        model_id,
    };
    let at = ts("2026-11-08T10:00:00.1Z");
    for (name, values) in [
        (
            "unknown-slot",
            vec![
                (NOW, CapabilityValue::Boolean(true)),
                (at.as_str(), CapabilityValue::Unknown),
            ],
        ),
        (
            "conflicting-slot",
            vec![
                (at.as_str(), CapabilityValue::Boolean(true)),
                (at.as_str(), CapabilityValue::Boolean(false)),
            ],
        ),
    ] {
        let cap = CapabilityId::try_new(name.into()).unwrap();
        for (date, value) in values {
            routing
                .registry_owner()
                .record_capability(
                    &mut store,
                    &scope,
                    CapabilityEvidence {
                        subject: subject.clone(),
                        capability: cap.clone(),
                        value: Some(value),
                        observation: obs(EvidenceConfidence::OfficialVerified, date),
                        sample_size: None,
                    },
                )
                .unwrap();
        }
        store.reopen();
        routing = RoutingIntelligence::new(
            PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap(),
            FreshnessPolicy::default(),
        );
        assert!(!matches!(
            routing
                .registry()
                .resolve_capability(&subject, &cap, &at, &at)
                .unwrap()
                .outcome,
            CapabilityOutcome::Established { .. }
        ));
        let result = routing
            .refresh_capability(
                &mut store,
                &scope,
                CapabilityRefresh {
                    subject: &subject,
                    capability: &cap,
                    trigger: RefreshTrigger::Ttl,
                    independent_benchmark: false,
                },
                &at,
                || Ok(None),
            )
            .unwrap();
        assert_eq!(result, RefreshResult::Unknown);
    }
}

#[test]
fn live_auth_allows_only_final_sole_obstacle_wait() {
    let mut store = CoreHarness::new("managed-wait");
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let request = request(RoutingTaskClass::FrontierImplementation, None);
    let mut input = observed_candidate(&id, &request, PolicyStatus::VerifiedAllowed, None);
    input.policy = Some(
        ProviderPolicyEligibility::try_new(
            "a".into(),
            "r".into(),
            "USER_API".into(),
            TechnicalStatus::Unknown,
            PolicyStatus::VerifiedAllowed,
            Some(vec![CONTEXT.into()]),
            ts(NOW),
            Some("fixture-policy-source".into()),
            PolicyEvidenceLabel::VerifiedCurrentSelfFetched,
            None,
            None,
            None,
            None,
        )
        .unwrap(),
    );
    input.availability = Some(AvailabilityState::new(
        AvailabilityStateNonTemporalCore::try_new(
            "a".into(),
            Some("m".into()),
            Some("r".into()),
            AvailabilityStateKind::RateLimited,
            Some(Some(10)),
            Some(AvailabilitySignalSource::Probe),
            None,
        )
        .unwrap(),
        ts(NOW),
    ));
    let mut inputs = BTreeMap::from([(id.clone(), input)]);
    let prefs = Preferences::default();
    for (date, expected) in [
        ("2026-11-08T10:00:02.1Z", Some(8)),
        ("2026-11-08T10:00:09.999Z", Some(1)),
        ("2026-11-08T10:00:10Z", None),
    ] {
        let now = ts(date);
        let ctx = context(&now, &inputs, &prefs);
        assert_eq!(
            routing
                .list_candidates(&store, &request, &ctx)
                .unwrap()
                .candidates[0]
                .reasons,
            ["AVAILABILITY:RATE_LIMITED"]
        );
        assert_eq!(
            routing
                .plan(&store, &request, &ctx, "wait".into(), None)
                .unwrap()
                .routed()
                .wait_after_seconds,
            expected
        );
    }
    let now = ts("2026-11-08T10:00:02.1Z");
    let mut ctx = context(&now, &inputs, &prefs);
    ctx.wait_budget_seconds = 7;
    let ask = routing
        .plan(&store, &request, &ctx, "wait-budget".into(), None)
        .unwrap();
    assert_eq!(decisive(&ask), "ASK_WAIT_EXCEEDS_BUDGET");
    assert_eq!(ask.routed().wait_after_seconds, None);
    ctx.wait_budget_seconds = 8;
    ctx.safety = SafetyStatus::Pending;
    assert_eq!(
        routing
            .plan(&store, &request, &ctx, "hold".into(), None)
            .unwrap()
            .routed()
            .wait_after_seconds,
        None
    );
    ctx.safety = SafetyStatus::Permitted;
    ctx.budget = Budget::Remaining(100.0);
    assert_eq!(
        routing
            .plan(&store, &request, &ctx, "price-refusal".into(), None)
            .unwrap()
            .routed()
            .wait_after_seconds,
        None
    );
    inputs.get_mut(&id).unwrap().authorized = false;
    assert_eq!(
        routing
            .plan(
                &store,
                &request,
                &context(&now, &inputs, &prefs),
                "auth-refusal".into(),
                None
            )
            .unwrap()
            .routed()
            .wait_after_seconds,
        None
    );
}

#[test]
fn finite_budget_refuses_a_total_between_representable_amounts() {
    let mut store = CoreHarness::new("budget-rounding");
    let routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let request = request(RoutingTaskClass::EconomyDocs, None);
    let cap = (1_u64 << 53) as f64;
    let mut input = observed_candidate(&id, &request, PolicyStatus::VerifiedAllowed, Some(cap));
    let quote = input.quote.as_mut().unwrap();
    quote.review = Some(1.0);
    quote.escalation = Some(0.0);
    let inputs = BTreeMap::from([(id, input)]);
    let prefs = Preferences::default();
    let now = ts(NOW);
    let mut ctx = context(&now, &inputs, &prefs);
    ctx.ranking.max_repairs = 0;
    ctx.budget = Budget::Remaining(cap);
    let row = routing
        .list_candidates(&store, &request, &ctx)
        .unwrap()
        .candidates
        .remove(0);
    assert_eq!(row.reasons, ["BUDGET:PLAN_EXCEEDS_LIMIT"]);
    assert_eq!(row.cost.ceiling, Some(cap.next_up()));
    ctx.budget = Budget::Remaining(cap.next_up());
    assert!(
        routing
            .list_candidates(&store, &request, &ctx)
            .unwrap()
            .candidates[0]
            .eligible()
    );
}

#[test]
fn required_capability_expiry_refuses_selection_and_wait_at_exact_ttl() {
    let mut store = CoreHarness::new("required-expiry");
    let mut spec = Spec::frontier("a", "m", "r");
    spec.tiers[0].3 = NOW;
    let mut routing = RoutingIntelligence::new(
        crate::registry::persistence_tests::persist_ops(&mut store, &[spec]),
        FreshnessPolicy {
            capability_seconds: 2,
            ..FreshnessPolicy::default()
        },
    );
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let request = request(RoutingTaskClass::EconomyDocs, None);
    let mut wire: serde_json::Value =
        serde_json::from_str(&encode_routing_request(&request)).unwrap();
    wire["preferred_capabilities"] = serde_json::json!(["optional-skill"]);
    let request = crate::wire::decode_routing_request(&wire.to_string()).unwrap();
    let mut inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &request, PolicyStatus::VerifiedAllowed, None),
    )]);
    let scope = CoreHarness::scope();
    let (provider_id, model_id, runtime_id) = ids("a", "m", "r");
    let pair = CapabilitySubject::ModelRuntimePair {
        provider_id: provider_id.clone(),
        model_id: model_id.clone(),
        runtime_id,
    };
    let evidence =
        |subject: &CapabilitySubject, capability: CapabilityId, at: &str| CapabilityEvidence {
            subject: subject.clone(),
            capability,
            value: Some(CapabilityValue::Boolean(true)),
            observation: obs(EvidenceConfidence::OfficialVerified, at),
            sample_size: None,
        };
    let coding = CapabilityId::try_new("coding".into()).unwrap();
    let optional = CapabilityId::try_new("optional-skill".into()).unwrap();
    for cap in [coding.clone(), optional] {
        routing
            .registry_owner()
            .record_capability(&mut store, &scope, evidence(&pair, cap, NOW))
            .unwrap();
    }
    let before_ttl = ts("2026-11-08T10:00:01.999Z");
    let floor = crate::router::quality_tier_capability(RoutingQualityFloor::Frontier);
    routing
        .registry_owner()
        .record_capability(
            &mut store,
            &scope,
            evidence(
                &CapabilitySubject::Model {
                    provider_id,
                    model_id,
                },
                floor,
                before_ttl.as_str(),
            ),
        )
        .unwrap();

    let prefs = Preferences::default();
    let start = ts(NOW);
    let mut ctx = context(&before_ttl, &inputs, &prefs);
    ctx.freshness_cutoff = &start;
    let before = routing
        .plan(&store, &request, &ctx, "before-ttl".into(), None)
        .unwrap();
    assert_eq!(
        before.routed().decision.outcome(),
        RoutingDecisionOutcome::Selected
    );
    assert!(
        before
            .routed()
            .decision
            .capability_evidence()
            .unwrap()
            .iter()
            .any(|e| e.capability() == "optional-skill")
    );

    ctx.freshness_cutoff = &before_ttl;
    let cutoff = routing
        .list_candidates(&store, &request, &ctx)
        .unwrap()
        .candidates
        .remove(0);
    let expiry = ts("2026-11-08T10:00:02Z");
    let mut ctx = context(&expiry, &inputs, &prefs);
    ctx.freshness_cutoff = &start;
    let expired = routing
        .list_candidates(&store, &request, &ctx)
        .unwrap()
        .candidates
        .remove(0);
    let plan = routing
        .plan(&store, &request, &ctx, "at-ttl".into(), None)
        .unwrap();

    inputs.get_mut(&id).unwrap().availability = Some(AvailabilityState::new(
        AvailabilityStateNonTemporalCore::try_new(
            "a".into(),
            Some("m".into()),
            Some("r".into()),
            AvailabilityStateKind::RateLimited,
            Some(Some(10)),
            Some(AvailabilitySignalSource::Probe),
            None,
        )
        .unwrap(),
        start.clone(),
    ));
    let now = ts("2026-11-08T10:00:02.1Z");
    let mut ctx = context(&now, &inputs, &prefs);
    ctx.freshness_cutoff = &start;
    let expired_wait = routing
        .plan(&store, &request, &ctx, "expired-wait".into(), None)
        .unwrap();
    let refresh = CapabilityRefresh {
        subject: &pair,
        capability: &coding,
        trigger: RefreshTrigger::Requested,
        independent_benchmark: false,
    };
    assert_eq!(
        routing
            .refresh_capability(&mut store, &scope, refresh, &now, || {
                Ok(Some(evidence(&pair, coding.clone(), now.as_str())))
            })
            .unwrap(),
        RefreshResult::Updated
    );
    let current = routing
        .plan(&store, &request, &ctx, "refreshed-wait".into(), None)
        .unwrap();
    assert_eq!(current.routed().wait_after_seconds, Some(8));

    inputs.get_mut(&id).unwrap().availability = Some(availability(
        "a",
        "m",
        "r",
        AvailabilityStateKind::Available,
        NOW,
    ));
    let mut ctx = context(&now, &inputs, &prefs);
    ctx.freshness_cutoff = &start;
    let optional_only = routing
        .plan(&store, &request, &ctx, "optional-stale".into(), None)
        .unwrap();
    assert_eq!(
        optional_only.routed().decision.outcome(),
        RoutingDecisionOutcome::Selected
    );
    let provenance = optional_only
        .routed()
        .decision
        .capability_evidence()
        .unwrap();
    assert!(
        !provenance
            .iter()
            .any(|e| e.capability() == "optional-skill")
    );
    assert_eq!(
        provenance
            .iter()
            .find(|e| e.capability() == "coding")
            .unwrap()
            .observed_at(),
        &now
    );

    assert_eq!(
        (
            cutoff.eligible(),
            expired.eligible(),
            plan.routed().decision.outcome(),
            expired_wait.routed().wait_after_seconds
        ),
        (
            false,
            false,
            RoutingDecisionOutcome::NoEligibleCandidate,
            None
        ),
    );
    assert_eq!(cutoff.reasons, ["REQUIRED_CAPABILITY_STALE:coding"]);
    assert_eq!(expired.reasons, ["REQUIRED_CAPABILITY_STALE:coding"]);
    assert!(
        plan.routed().decision.alternative_candidates().unwrap()[0]
            .rejection_reason()
            .contains("REQUIRED_CAPABILITY_STALE:coding")
    );

    // A producer failure invalidates the current required observation before its TTL.
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                CapabilityRefresh {
                    subject: &pair,
                    capability: &coding,
                    trigger: RefreshTrigger::Requested,
                    independent_benchmark: false,
                },
                &now,
                || Err(())
            )
            .unwrap(),
        RefreshResult::Failed
    );
    let failed_refresh = routing
        .list_candidates(&store, &request, &ctx)
        .unwrap()
        .candidates
        .remove(0);
    assert_eq!(failed_refresh.reasons, ["REQUIRED_CAPABILITY_STALE:coding"]);
}

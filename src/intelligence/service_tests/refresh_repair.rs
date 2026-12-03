use super::*;
use crate::registry::{CapabilityEvidence, CapabilityValue};

fn pair(provider: &str) -> CapabilitySubject {
    let (provider_id, model_id, runtime_id) = ids(provider, "m", "r");
    CapabilitySubject::ModelRuntimePair {
        provider_id,
        model_id,
        runtime_id,
    }
}

fn fact(pair: &CapabilitySubject, name: &str, at: &str) -> CapabilityEvidence {
    CapabilityEvidence {
        subject: pair.clone(),
        capability: CapabilityId::try_new(name.into()).unwrap(),
        value: Some(CapabilityValue::Boolean(true)),
        observation: obs(EvidenceConfidence::OfficialVerified, at),
        sample_size: None,
    }
}

fn refresh(evidence: &CapabilityEvidence, trigger: RefreshTrigger) -> CapabilityRefresh<'_> {
    CapabilityRefresh {
        subject: &evidence.subject,
        capability: &evidence.capability,
        trigger,
        independent_benchmark: false,
    }
}

fn recorded_state(store: &CoreHarness) -> (usize, usize) {
    (
        store.records(DecisionRecordKind::RegistryCapability),
        store.events(&[]),
    )
}

#[test]
fn rejected_refresh_refuses_selection_and_wait_for_only_the_requested_slot() {
    let mut store = CoreHarness::new("rejected-refresh");
    let scope = CoreHarness::scope();
    let mut routing = RoutingIntelligence::new(
        persist_ops(
            &mut store,
            &[Spec::frontier("a", "m", "r"), Spec::frontier("b", "m", "r")],
        ),
        FreshnessPolicy::default(),
    );
    let ids = enumerate_registry_candidates(routing.registry());
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let mut inputs: BTreeMap<_, _> = ids
        .iter()
        .map(|id| {
            (
                id.clone(),
                observed_candidate(id, &req, PolicyStatus::VerifiedAllowed, None),
            )
        })
        .collect();
    let prefs = Preferences {
        prefer_model: Some(("a".into(), "m".into())),
        prefer_provider: Some("a".into()),
        ..Preferences::default()
    };
    let now = ts(NOW);
    let a = pair("a");
    let current = fact(&a, "coding", NOW);
    let future = fact(&a, "coding", "2026-11-08T10:00:01Z");
    let before = recorded_state(&store);
    let history = routing
        .registry()
        .capability_evidence(&a, "coding")
        .unwrap()
        .to_vec();
    let ctx = context(&now, &inputs, &prefs);
    assert_eq!(
        routing
            .plan(&store, &req, &ctx, "before".into(), None)
            .unwrap()
            .routed()
            .decision
            .selected_provider(),
        Some("a")
    );

    assert!(matches!(
        routing.refresh_capability(
            &mut store,
            &scope,
            refresh(&current, RefreshTrigger::Requested),
            &now,
            || Ok(Some(future))
        ),
        Err(IntelligenceError::InvalidEvidence)
    ));
    let query = routing.list_candidates(&store, &req, &ctx).unwrap();
    let a_row = query
        .candidates
        .iter()
        .find(|row| row.identity == ids[0])
        .unwrap();
    let b_row = query
        .candidates
        .iter()
        .find(|row| row.identity == ids[1])
        .unwrap();
    assert_eq!(a_row.reasons, ["REQUIRED_CAPABILITY_STALE:coding"]);
    assert!(b_row.eligible());
    assert_eq!(
        routing
            .plan(&store, &req, &ctx, "unrelated".into(), None)
            .unwrap()
            .routed()
            .decision
            .selected_provider(),
        Some("b")
    );

    let pinned = request(
        RoutingTaskClass::EconomyDocs,
        Some(
            RoutingRequestConstraints::try_new(
                None,
                None,
                Some("m".into()),
                Some("a".into()),
                None,
            )
            .unwrap(),
        ),
    );
    inputs = BTreeMap::from([(
        ids[0].clone(),
        observed_candidate(&ids[0], &pinned, PolicyStatus::VerifiedAllowed, None),
    )]);
    let choice = UserChoice {
        project_id: PROJECT.into(),
        execution_context: CONTEXT.into(),
        connection_id: "fixture-connection".into(),
        request_sha256: request_digest(&pinned),
        candidate: ids[0].clone(),
        source: source(),
    };
    for availability in [
        availability("a", "m", "r", AvailabilityStateKind::Available, NOW),
        AvailabilityState::new(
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
            now.clone(),
        ),
    ] {
        inputs.get_mut(&ids[0]).unwrap().availability = Some(availability);
        for mode in RoutingDecisionMode::ALL {
            let mut ctx = context(&now, &inputs, &prefs);
            ctx.mode = mode;
            ctx.user_choice = (mode == RoutingDecisionMode::UserControlled).then_some(&choice);
            let plan = routing
                .plan(&store, &pinned, &ctx, "pinned-refused".into(), None)
                .unwrap();
            assert_eq!(
                plan.routed().decision.outcome(),
                RoutingDecisionOutcome::UserInputRequired
            );
            assert_eq!(plan.routed().wait_after_seconds, None);
        }
    }
    assert_eq!(recorded_state(&store), before);
    let reloaded = PersistentRegistry::reload::<()>(store.reader(), PROJECT).unwrap();
    assert_eq!(
        reloaded
            .registry()
            .capability_evidence(&a, "coding")
            .unwrap(),
        history
    );

    let later = ts("2026-11-08T10:00:02Z");
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Ttl),
                &later,
                || Ok(Some(current.clone()))
            )
            .unwrap(),
        RefreshResult::Unknown
    );
    let ctx = context(&later, &inputs, &prefs);
    assert_eq!(
        routing
            .plan(&store, &pinned, &ctx, "cached".into(), None)
            .unwrap()
            .routed()
            .wait_after_seconds,
        None
    );
    assert_eq!(recorded_state(&store), before);
    // A distinct encoding of the already observed instant is still old.
    let equivalent = fact(&a, "coding", "2026-11-08T10:00:00.000Z");
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &later,
                || Ok(Some(equivalent)),
            )
            .unwrap(),
        RefreshResult::Unknown
    );
    assert_eq!(
        routing
            .plan(&store, &pinned, &ctx, "equivalent".into(), None)
            .unwrap()
            .routed()
            .wait_after_seconds,
        None
    );
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &later,
                || Ok(Some(fact(&a, "coding", later.as_str())))
            )
            .unwrap(),
        RefreshResult::Updated
    );
    assert_eq!(
        routing
            .plan(&store, &pinned, &ctx, "recovered-wait".into(), None)
            .unwrap()
            .routed()
            .wait_after_seconds,
        Some(8)
    );
    inputs.get_mut(&ids[0]).unwrap().availability = Some(availability(
        "a",
        "m",
        "r",
        AvailabilityStateKind::Available,
        NOW,
    ));
    let plan = routing
        .plan(
            &store,
            &pinned,
            &context(&later, &inputs, &prefs),
            "recovered".into(),
            None,
        )
        .unwrap();
    assert_eq!(plan.routed().decision.selected_provider(), Some("a"));
}

#[test]
fn stale_slot_metrics_apply_cutoff_ttl_and_scoped_failures_without_writes() {
    let mut store = CoreHarness::new("freshness-metrics");
    let scope = CoreHarness::scope();
    let mut spec = Spec::frontier("a", "m", "r");
    spec.tiers[0].3 = NOW;
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[spec]),
        FreshnessPolicy {
            capability_seconds: 2,
            runtime_seconds: 1,
            ..FreshnessPolicy::default()
        },
    );
    let cutoff = ts(NOW);
    let check = |routing: &RoutingIntelligence,
                 date: &str,
                 cutoff: &ModelRoutingDateTimeV1,
                 stale,
                 slots| {
        let metrics = routing.metrics(None, &ts(date), cutoff).unwrap();
        assert_eq!(
            (metrics.unknown_registry_slots, metrics.registry_slots),
            (stale, slots),
            "{date}"
        );
        assert_eq!(
            metrics.registry_unknown_ratio,
            Some(stale as f64 / slots as f64)
        );
    };
    let initial = recorded_state(&store);
    let before = "2026-11-08T10:00:01.999Z";
    let expiry = "2026-11-08T10:00:02Z";
    // Model-level coding is older than the cutoff. Pair coding and the
    // model-tier slot expire together, regardless of the number of observations.
    check(&routing, before, &cutoff, 1, 3);
    check(&routing, expiry, &cutoff, 3, 3);
    check(&routing, "2026-11-08T10:00:02.001Z", &cutoff, 3, 3);
    check(&routing, before, &ts("2026-11-08T10:00:01Z"), 3, 3);
    assert_eq!(recorded_state(&store), initial);

    let a = pair("a");
    let current = fact(&a, "coding", NOW);
    for (name, value) in [
        ("known-false", CapabilityValue::Boolean(false)),
        ("unknown", CapabilityValue::Unknown),
        ("conflict", CapabilityValue::Boolean(true)),
        ("conflict", CapabilityValue::Boolean(false)),
    ] {
        let mut evidence = fact(&a, name, NOW);
        evidence.value = Some(value);
        routing
            .registry_owner()
            .record_capability(&mut store, &scope, evidence)
            .unwrap();
    }
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, None),
    )]);
    let prefs = Preferences::default();
    let now = ts(before);
    let ctx = context(&now, &inputs, &prefs);
    let eligible = |routing: &RoutingIntelligence, store: &CoreHarness| {
        routing
            .list_candidates(store, &req, &ctx)
            .unwrap()
            .candidates[0]
            .eligible()
    };
    let snapshot = recorded_state(&store);
    let publishes = store.publishes;
    check(&routing, before, &cutoff, 3, 6);
    assert!(eligible(&routing, &store));
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &now,
                || Ok(None)
            )
            .unwrap(),
        RefreshResult::Unknown
    );
    check(&routing, before, &cutoff, 4, 6);
    check(&routing, expiry, &cutoff, 6, 6);
    assert!(!eligible(&routing, &store));
    assert_eq!(recorded_state(&store), snapshot);
    assert_eq!(store.publishes, publishes);
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &now,
                || Ok(Some(fact(&a, "coding", before)))
            )
            .unwrap(),
        RefreshResult::Updated
    );
    check(&routing, before, &cutoff, 3, 6);
    check(&routing, expiry, &cutoff, 5, 6);
    assert!(eligible(&routing, &store));

    use receipts_runtime_adapters::{
        CapabilityStatus, ExtensionCapabilityReport, RuntimeCapabilities,
    };
    let (provider, _, runtime) = ids("a", "m", "r");
    let probe = RuntimeCapabilities::Extension(
        ExtensionCapabilityReport::new(
            "r",
            [
                ("supported", CapabilityStatus::Supported),
                ("unsupported", CapabilityStatus::Unsupported),
            ],
        )
        .unwrap(),
    );
    routing
        .refresh_runtime(
            &mut store,
            &scope,
            (&provider, &runtime),
            &probe,
            obs(EvidenceConfidence::LocalEmpirical, NOW),
            &cutoff,
        )
        .unwrap();
    let after_probe = recorded_state(&store);
    check(&routing, "2026-11-08T10:00:00.999Z", &cutoff, 3, 8);
    check(&routing, "2026-11-08T10:00:01Z", &cutoff, 5, 8);
    assert_eq!(recorded_state(&store), after_probe);

    let empty =
        RoutingIntelligence::new(PersistentRegistry::new(PROJECT), FreshnessPolicy::default());
    let metrics = empty.metrics(None, &now, &cutoff).unwrap();
    assert_eq!(
        (
            metrics.unknown_registry_slots,
            metrics.registry_slots,
            metrics.registry_unknown_ratio
        ),
        (0, 0, None)
    );
}

#[test]
fn rejected_optional_refresh_exits_keep_scope_history_and_selection() {
    let mut store = CoreHarness::new("optional-refresh-errors");
    let scope = CoreHarness::scope();
    let a = pair("a");
    let mut current = fact(&a, "optional-skill", NOW);
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    routing
        .registry_owner()
        .record_capability(&mut store, &scope, current.clone())
        .unwrap();
    let req = request(RoutingTaskClass::EconomyDocs, None);
    let mut wire: serde_json::Value = serde_json::from_str(&encode_routing_request(&req)).unwrap();
    wire["preferred_capabilities"] = serde_json::json!(["optional-skill"]);
    let req = crate::wire::decode_routing_request(&wire.to_string()).unwrap();
    let id = enumerate_registry_candidates(routing.registry()).remove(0);
    let inputs = BTreeMap::from([(
        id.clone(),
        observed_candidate(&id, &req, PolicyStatus::VerifiedAllowed, None),
    )]);
    let prefs = Preferences::default();
    let confirmed =
        |routing: &mut RoutingIntelligence, store: &CoreHarness, now: &ModelRoutingDateTimeV1| {
            let plan = routing
                .plan(
                    store,
                    &req,
                    &context(now, &inputs, &prefs),
                    "optional".into(),
                    None,
                )
                .unwrap();
            assert_eq!(
                plan.routed().decision.outcome(),
                RoutingDecisionOutcome::Selected
            );
            plan.routed()
                .decision
                .capability_evidence()
                .unwrap()
                .iter()
                .any(|e| e.capability() == "optional-skill")
        };

    let foreign = crate::persistence::EventScope {
        project_id: "another-project".into(),
        ..CoreHarness::scope()
    };
    assert!(matches!(
        routing.refresh_capability(
            &mut store,
            &foreign,
            refresh(&current, RefreshTrigger::Requested),
            &ts(NOW),
            || panic!("foreign producer must not run")
        ),
        Err(IntelligenceError::ScopeMismatch)
    ));
    assert!(confirmed(&mut routing, &store, &ts(NOW)));

    let mut unsourced = current.clone();
    unsourced.observation.source_ref = None;
    for (second, evidence) in [
        fact(&pair("foreign-provider"), "optional-skill", NOW),
        fact(&a, "different-skill", NOW),
        unsourced,
        fact(&a, "optional-skill", FRESH),
        fact(&a, "optional-skill", "2026-11-08T09:59:60Z"),
    ]
    .into_iter()
    .enumerate()
    {
        let now = ts(&format!("2026-11-08T10:00:0{}Z", second + 1));
        let before = recorded_state(&store);
        assert!(confirmed(&mut routing, &store, &now));
        assert!(matches!(
            routing.refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &now,
                || Ok(Some(evidence))
            ),
            Err(IntelligenceError::InvalidEvidence)
        ));
        assert!(!confirmed(&mut routing, &store, &now));
        assert_eq!(recorded_state(&store), before);
        let next = fact(&a, "optional-skill", now.as_str());
        assert_eq!(
            routing
                .refresh_capability(
                    &mut store,
                    &scope,
                    refresh(&current, RefreshTrigger::Ttl),
                    &now,
                    || Ok(Some(next.clone()))
                )
                .unwrap(),
            RefreshResult::Updated
        );
        current = next;
    }

    let now = ts("2026-11-08T10:00:06Z");
    let next = fact(&a, "optional-skill", now.as_str());
    let before = recorded_state(&store);
    for (fault, expected) in [
        (Fault::Rollback, before),
        (Fault::AckLost, (before.0 + 1, before.1 + 1)),
    ] {
        store.arm(fault);
        let result = routing.refresh_capability(
            &mut store,
            &scope,
            refresh(&current, RefreshTrigger::Requested),
            &now,
            || Ok(Some(next.clone())),
        );
        assert!(
            matches!(result, Err(IntelligenceError::Registry(_))),
            "{result:?}"
        );
        assert!(!confirmed(&mut routing, &store, &now));
        assert_eq!(recorded_state(&store), expected);
        assert!(
            !routing
                .registry()
                .capability_evidence(&a, "optional-skill")
                .unwrap()
                .contains(&next)
        );
    }
    assert_eq!(
        routing
            .refresh_capability(
                &mut store,
                &scope,
                refresh(&current, RefreshTrigger::Requested),
                &now,
                || Ok(Some(next))
            )
            .unwrap(),
        RefreshResult::Updated
    );
    assert!(confirmed(&mut routing, &store, &now));
    assert_eq!(recorded_state(&store), (before.0 + 1, before.1 + 1));
}

#[test]
fn refresh_resolution_error_publishes_nothing_and_marks_the_attempt_failed() {
    let mut store = CoreHarness::new("refresh-resolution-error");
    let scope = CoreHarness::scope();
    let mut routing = RoutingIntelligence::new(
        persist_ops(&mut store, &[Spec::frontier("a", "m", "r")]),
        FreshnessPolicy::default(),
    );
    let a = pair("a");
    let current = fact(&a, "coding", NOW);
    let incomparable = fact(&a, "coding", "2026-11-08T09:59:60Z");
    routing
        .registry_owner()
        .record_capability(&mut store, &scope, incomparable.clone())
        .unwrap();
    let before = recorded_state(&store);
    let now = ts("2026-11-08T10:00:01Z");
    let ttl = || refresh(&current, RefreshTrigger::Ttl);
    let resolve_error = |result| {
        matches!(
            result,
            Err(IntelligenceError::Routing(ManagedRouteError::Route(
                RouteError::Resolve(_)
            )))
        )
    };
    assert!(resolve_error(routing.refresh_capability(
        &mut store,
        &scope,
        ttl(),
        &now,
        || panic!("failed cache evaluation precedes the attempt")
    )));
    assert!(resolve_error(routing.refresh_capability(
        &mut store,
        &scope,
        refresh(&current, RefreshTrigger::Requested),
        &now,
        || Ok(Some(fact(&a, "coding", now.as_str())))
    )));
    assert_eq!(recorded_state(&store), before);
    assert_eq!(
        routing
            .refresh_capability(&mut store, &scope, ttl(), &now, || Err(()))
            .unwrap(),
        RefreshResult::Failed
    );
    assert!(
        routing
            .registry()
            .capability_evidence(&a, "coding")
            .unwrap()
            .contains(&incomparable)
    );
}

#[test]
fn runtime_probe_recovery_clears_only_newly_published_canonical_flags() {
    use receipts_runtime_adapters::{
        CapabilityStatus::{Supported, Unknown, Unsupported},
        ExtensionCapabilityReport, RuntimeCapabilities,
    };

    let mut store = CoreHarness::new("runtime-probe-metric-recovery");
    let scope = CoreHarness::scope();
    let mut spec = Spec::frontier("a", "m", "r");
    spec.tiers[0].3 = NOW;
    let mut routing =
        RoutingIntelligence::new(persist_ops(&mut store, &[spec]), FreshnessPolicy::default());
    let (provider_id, _, runtime_id) = ids("a", "m", "r");
    let subject = CapabilitySubject::Runtime {
        provider_id: provider_id.clone(),
        runtime_id: runtime_id.clone(),
    };
    let flag = fact(&subject, "runtime_probe.coding", NOW);
    let cutoff = ts(NOW);
    let now = ts("2026-11-08T10:00:10Z");
    let record = |routing: &mut RoutingIntelligence, store: &mut CoreHarness, name, status, at| {
        let report = RuntimeCapabilities::Extension(
            ExtensionCapabilityReport::new("r", [(name, status)]).unwrap(),
        );
        routing.refresh_runtime(
            store,
            &scope,
            (&provider_id, &runtime_id),
            &report,
            obs(EvidenceConfidence::LocalEmpirical, at),
            &now,
        )
    };
    let fail = |routing: &mut RoutingIntelligence, store: &mut CoreHarness| {
        assert_eq!(
            routing
                .refresh_capability(
                    store,
                    &scope,
                    refresh(&flag, RefreshTrigger::Requested),
                    &now,
                    || Err(())
                )
                .unwrap(),
            RefreshResult::Failed
        );
    };
    let counts = |routing: &RoutingIntelligence| {
        let metrics = routing.metrics(None, &now, &cutoff).unwrap();
        (metrics.unknown_registry_slots, metrics.registry_slots)
    };
    let current = |routing: &RoutingIntelligence| match routing
        .registry()
        .resolve_capability(&subject, &flag.capability, &now, &cutoff)
        .unwrap()
        .outcome
    {
        crate::registry::CapabilityOutcome::Established { value, .. } => Some(value),
        _ => None,
    };

    record(&mut routing, &mut store, "coding", Supported, NOW).unwrap();
    assert_eq!(counts(&routing), (1, 4));
    fail(&mut routing, &mut store);
    assert_eq!(counts(&routing), (2, 4));

    assert!(record(&mut routing, &mut store, "coding", Supported, NOW).is_err());
    for old in ["2026-11-08T05:00:00.000-05:00", "2026-11-08T09:59:59Z"] {
        record(&mut routing, &mut store, "coding", Supported, old).unwrap();
        assert_eq!(counts(&routing), (2, 4), "{old}");
    }

    let first_new = "2026-11-08T10:00:01Z";
    let before = recorded_state(&store);
    store.arm(Fault::Rollback);
    assert!(record(&mut routing, &mut store, "coding", Supported, first_new).is_err());
    assert_eq!(recorded_state(&store), before);
    assert_eq!(counts(&routing), (2, 4));

    record(&mut routing, &mut store, "coding", Supported, first_new).unwrap();
    assert_eq!(current(&routing), Some(true));
    assert_eq!(
        counts(&routing),
        (1, 4),
        "new canonical report must recover the metric"
    );

    fail(&mut routing, &mut store);
    let other = "2026-11-08T10:00:02Z";
    record(&mut routing, &mut store, "other", Supported, other).unwrap();
    assert_eq!(
        counts(&routing),
        (2, 5),
        "a report omitting coding cannot recover it"
    );

    let ambiguous = "2026-11-08T10:00:03Z";
    for status in [Unknown, Unsupported] {
        record(&mut routing, &mut store, "coding", status, ambiguous).unwrap();
        assert_eq!(current(&routing), None);
        assert_eq!(counts(&routing), (2, 5));
    }
    // Advance the canonical value without calling the refresh API to expose the marker.
    routing
        .registry_owner()
        .record_capability(
            &mut store,
            &scope,
            fact(&subject, "runtime_probe.coding", "2026-11-08T10:00:04Z"),
        )
        .unwrap();
    assert_eq!(current(&routing), Some(true));
    assert_eq!(
        counts(&routing),
        (2, 5),
        "Unknown and conflict cannot recover the marker"
    );

    let unacknowledged = "2026-11-08T10:00:05Z";
    let before = recorded_state(&store);
    store.arm(Fault::AckLost);
    assert!(
        record(
            &mut routing,
            &mut store,
            "coding",
            Unsupported,
            unacknowledged
        )
        .is_err()
    );
    let committed = recorded_state(&store);
    assert_eq!(committed, (before.0 + 1, before.1 + 1));
    assert_eq!(counts(&routing), (2, 5));
    record(
        &mut routing,
        &mut store,
        "coding",
        Unsupported,
        unacknowledged,
    )
    .unwrap();
    assert_eq!(recorded_state(&store), committed);
    assert_eq!(current(&routing), Some(false));
    assert_eq!(
        counts(&routing),
        (2, 5),
        "a State replay cannot recover the marker"
    );

    record(
        &mut routing,
        &mut store,
        "coding",
        Unsupported,
        "2026-11-08T10:00:06Z",
    )
    .unwrap();
    assert_eq!(current(&routing), Some(false));
    assert_eq!(
        counts(&routing),
        (1, 5),
        "a newly published known false recovers the marker"
    );
}

#[test]
fn first_known_runtime_probe_recovers_an_unrecorded_failed_flag() {
    use receipts_runtime_adapters::{
        CapabilityStatus, ExtensionCapabilityReport, RuntimeCapabilities,
    };

    for status in [CapabilityStatus::Supported, CapabilityStatus::Unsupported] {
        let mut store = CoreHarness::new("first-runtime-probe-recovery");
        let scope = CoreHarness::scope();
        let mut spec = Spec::frontier("a", "m", "r");
        spec.tiers[0].3 = NOW;
        let mut routing =
            RoutingIntelligence::new(persist_ops(&mut store, &[spec]), FreshnessPolicy::default());
        let (provider_id, _, runtime_id) = ids("a", "m", "r");
        let subject = CapabilitySubject::Runtime {
            provider_id: provider_id.clone(),
            runtime_id: runtime_id.clone(),
        };
        let flag = fact(&subject, "runtime_probe.coding", NOW);
        let now = ts(NOW);
        let counts = |routing: &RoutingIntelligence| {
            let metrics = routing.metrics(None, &now, &now).unwrap();
            (metrics.unknown_registry_slots, metrics.registry_slots)
        };

        assert!(
            routing
                .registry()
                .capability_evidence(&subject, flag.capability.as_str())
                .is_none()
        );
        assert_eq!(counts(&routing), (1, 3));
        assert_eq!(
            routing
                .refresh_capability(
                    &mut store,
                    &scope,
                    refresh(&flag, RefreshTrigger::Requested),
                    &now,
                    || Err(()),
                )
                .unwrap(),
            RefreshResult::Failed
        );
        assert_eq!(counts(&routing), (1, 3));

        let report = RuntimeCapabilities::Extension(
            ExtensionCapabilityReport::new("r", [("coding", status)]).unwrap(),
        );
        routing
            .refresh_runtime(
                &mut store,
                &scope,
                (&provider_id, &runtime_id),
                &report,
                obs(EvidenceConfidence::LocalEmpirical, NOW),
                &now,
            )
            .unwrap();
        assert_eq!(counts(&routing), (1, 4), "first known report: {status:?}");
    }
}

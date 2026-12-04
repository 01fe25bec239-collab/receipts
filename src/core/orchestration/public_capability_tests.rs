use super::public_capability::*;
use crate::{CapabilityName, GraphVersionV1};
use receipts_state::{StateEpochValueV1, canonical_timestamp::CanonicalTimestampV1};

use CapabilityOperationV1::*;
use PublicCapabilityDenialV1::*;
use PublicCapabilityOutcomeV1::{Allow, Deny};
use PublicCapabilityRefusalV1::*;

fn time(value: &str) -> CanonicalTimestampV1 {
    CanonicalTimestampV1::parse(value).unwrap()
}

fn inputs() -> (
    PublicCapabilityRequestV1,
    CapabilityDefinitionV1,
    CapabilityConfigV1,
    CapabilityAuthorizationV1,
) {
    let id = CapabilityName::new("review.independent_a4").unwrap();
    let subject = OperationSubjectV1 {
        project_id: "project-a".into(),
        goal_id: "goal-a".into(),
        graph_id: "graph-a".into(),
        graph_version: Some(GraphVersionV1::try_new("3").unwrap()),
        context_epoch: StateEpochValueV1::try_from("2").unwrap(),
        node_id: Some("review-a".into()),
        workstream_id: Some("stream-a".into()),
        operation: RequestIndependentReview,
    };
    let request = PublicCapabilityRequestV1 {
        decision_id: "decision-a".into(),
        subject: subject.clone(),
        capability_id: id.clone(),
    };
    let definition = CapabilityDefinitionV1 {
        id: id.clone(),
        name: "Independent review".into(),
        description: "Review exact integrated evidence".into(),
        operations: [RequestIndependentReview].into(),
        build_supported: true,
    };
    let config = CapabilityConfigV1 {
        project_id: subject.project_id.clone(),
        revision: "config-a".into(),
        status: [(id.clone(), ConfigurationStatusV1::Enabled)].into(),
    };
    let grant = CapabilityAuthorizationV1 {
        authority_ref: "user-grant-a".into(),
        subject,
        capability_id: id,
        catalog_revision: "compiled-a".into(),
        configuration_revision: "config-a".into(),
        grant: UserCapabilityGrantV1::Authorized,
        valid_from: time("2026-12-03T00:00:00.000000001Z"),
        expires_at: time("2026-12-03T00:00:00.000000003Z"),
    };
    (request, definition, config, grant)
}

#[test]
fn public_capability_allows_and_rederives_all_eight_denials() {
    let (request, definition, config, grant) = inputs();
    let eval = |definitions, config, grant: Option<&CapabilityAuthorizationV1>| {
        let catalog = PublicCapabilityCatalogV1::new("compiled-a", definitions).unwrap();
        admit_public_capability_v1(
            &request,
            &catalog,
            config,
            grant,
            &time("2026-12-03T00:00:00.000000002Z"),
        )
        .unwrap()
    };
    let definitions = || vec![definition.clone()];
    let decision = eval(definitions(), &config, Some(&grant));
    assert_eq!(decision.outcome(), Allow);
    assert_eq!(decision, eval(definitions(), &config, Some(&grant)));
    assert_eq!(decision.decision_id(), request.decision_id);
    assert_eq!(decision.capability_id(), &request.capability_id);
    assert_eq!(decision.subject(), &request.subject);
    assert_eq!(decision.catalog_revision(), "compiled-a");
    assert_eq!(decision.configuration_revision(), "config-a");
    assert_eq!(decision.authority_ref(), Some("user-grant-a"));
    assert_eq!(
        decision.decided_at().as_str(),
        "2026-12-03T00:00:00.000000002Z"
    );

    let mut unsupported = definition.clone();
    unsupported.build_supported = false;
    unsupported.operations.clear();
    let mut other_op = definition.clone();
    other_op.operations = [StartGoal].into();
    let mut unknown = config.clone();
    unknown.status.clear();
    let mut disabled = config.clone();
    disabled.status.insert(
        request.capability_id.clone(),
        ConfigurationStatusV1::Disabled,
    );
    let mut denied = grant.clone();
    denied.grant = UserCapabilityGrantV1::Denied;
    let mut stale = denied.clone();
    stale.configuration_revision = "config-before".into();

    for (found, expected) in [
        (eval(vec![], &config, Some(&grant)), UnknownCapability),
        (eval(vec![unsupported], &disabled, None), UnsupportedBuild),
        (eval(vec![other_op], &unknown, None), OperationUnsupported),
        (
            eval(definitions(), &unknown, Some(&denied)),
            ConfigurationUnknown,
        ),
        (eval(definitions(), &disabled, None), ConfigurationDisabled),
        (eval(definitions(), &config, None), AuthorizationMissing),
        (
            eval(definitions(), &config, Some(&denied)),
            AuthorizationDenied,
        ),
        (
            eval(definitions(), &disabled, Some(&stale)),
            AuthorizationStale,
        ),
    ] {
        assert_eq!(found.outcome(), Deny(expected));
    }
    assert_eq!(eval(definitions(), &config, None).authority_ref(), None);
    assert_eq!(
        eval(definitions(), &config, Some(&denied)).authority_ref(),
        Some("user-grant-a")
    );
}

#[test]
fn public_capability_refuses_every_foreign_subject_and_capability() {
    let (request, definition, mut config, grant) = inputs();
    let catalog = PublicCapabilityCatalogV1::new("compiled-a", vec![definition]).unwrap();
    let mutations: [fn(&mut OperationSubjectV1); 8] = [
        |s| s.project_id.push('x'),
        |s| s.goal_id.push('x'),
        |s| s.graph_id.push('x'),
        |s| s.graph_version = Some(GraphVersionV1::try_new("4").unwrap()),
        |s| s.context_epoch = StateEpochValueV1::try_from("3").unwrap(),
        |s| s.node_id = Some("review-b".into()),
        |s| s.workstream_id = None,
        |s| s.operation = ExpandRepair,
    ];
    let now = &grant.valid_from;
    for mutate in mutations {
        let mut foreign = grant.clone();
        mutate(&mut foreign.subject);
        foreign.catalog_revision = "old".into();
        assert_eq!(
            admit_public_capability_v1(&request, &catalog, &config, Some(&foreign), now),
            Err(ForeignEvidence)
        );
    }
    let mut foreign = grant.clone();
    foreign.capability_id = CapabilityName::new("review.cross_provider").unwrap();
    assert_eq!(
        admit_public_capability_v1(&request, &catalog, &config, Some(&foreign), now),
        Err(ForeignEvidence)
    );
    config.project_id = "project-b".into();
    assert_eq!(
        admit_public_capability_v1(&request, &catalog, &config, None, now),
        Err(ForeignEvidence)
    );
}

#[test]
fn public_capability_uses_exact_nanosecond_bounds_and_both_revisions() {
    let (request, definition, config, mut grant) = inputs();
    let catalog = PublicCapabilityCatalogV1::new("compiled-a", vec![definition.clone()]).unwrap();
    for (instant, expected) in [
        ("2026-12-03T00:00:00.000000000Z", Deny(AuthorizationStale)),
        ("2026-12-03T00:00:00.000000001Z", Allow),
        ("2026-12-03T00:00:00.000000002Z", Allow),
        ("2026-12-03T00:00:00.000000003Z", Deny(AuthorizationStale)),
        ("2026-12-03T00:00:00.000000004Z", Deny(AuthorizationStale)),
    ] {
        let now = time(instant);
        assert_eq!(
            admit_public_capability_v1(&request, &catalog, &config, Some(&grant), &now)
                .unwrap()
                .outcome(),
            expected
        );
    }
    let now = grant.valid_from.clone();
    let newer = PublicCapabilityCatalogV1::new("compiled-b", vec![definition]).unwrap();
    assert_eq!(
        admit_public_capability_v1(&request, &newer, &config, Some(&grant), &now)
            .unwrap()
            .outcome(),
        Deny(AuthorizationStale)
    );
    let mut config = config;
    config.revision = "config-b".into();
    assert_eq!(
        admit_public_capability_v1(&request, &catalog, &config, Some(&grant), &now)
            .unwrap()
            .outcome(),
        Deny(AuthorizationStale)
    );
    for end in [
        "2026-12-03T00:00:00.000000001Z",
        "2026-12-02T23:59:59.999999999Z",
    ] {
        grant.expires_at = time(end);
        assert_eq!(
            admit_public_capability_v1(&request, &catalog, &config, Some(&grant), &now),
            Err(InvalidInterval)
        );
    }
}

#[test]
fn public_capability_checks_identity_and_operation_scope_before_denials() {
    let (request, _, config, grant) = inputs();
    let empty = PublicCapabilityCatalogV1::new("compiled-a", vec![]).unwrap();
    let now = &grant.valid_from;
    let request_mutations: [fn(&mut PublicCapabilityRequestV1); 7] = [
        |r| r.decision_id.clear(),
        |r| r.subject.project_id.clear(),
        |r| r.subject.goal_id.clear(),
        |r| r.subject.graph_id = "界".repeat(201),
        |r| r.subject.workstream_id = Some(String::new()),
        |r| r.subject.node_id = Some(String::new()),
        |r| r.subject.graph_version = None,
    ];
    for mutate in request_mutations {
        let mut malformed = request.clone();
        mutate(&mut malformed);
        assert_eq!(
            admit_public_capability_v1(&malformed, &empty, &config, None, now),
            Err(InvalidIdentity)
        );
    }
    let grant_mutations: [fn(&mut CapabilityAuthorizationV1); 4] = [
        |g| g.authority_ref.clear(),
        |g| g.catalog_revision.clear(),
        |g| g.configuration_revision = "界".repeat(201),
        |g| g.subject.node_id = None,
    ];
    for mutate in grant_mutations {
        let mut malformed = grant.clone();
        mutate(&mut malformed);
        assert_eq!(
            admit_public_capability_v1(&request, &empty, &config, Some(&malformed), now),
            Err(InvalidIdentity)
        );
    }

    let mut request = request;
    request.decision_id = "界".repeat(200);
    request.subject.node_id = None;
    for operation in [DispatchWorker, ExpandRepair, RequestIndependentReview] {
        request.subject.operation = operation;
        assert_eq!(
            admit_public_capability_v1(&request, &empty, &config, None, now),
            Err(InvalidIdentity)
        );
    }
    request.subject.operation = StartGoal;
    request.subject.graph_version = None;
    assert_eq!(
        admit_public_capability_v1(&request, &empty, &config, None, now)
            .unwrap()
            .outcome(),
        Deny(UnknownCapability)
    );
}

#[test]
fn public_capability_catalog_validates_definitions_and_keeps_build_separate() {
    let (_, definition, mut config, _) = inputs();
    assert_eq!(
        PublicCapabilityCatalogV1::new("", vec![]),
        Err(InvalidIdentity)
    );
    assert_eq!(
        PublicCapabilityCatalogV1::new("r", vec![definition.clone(), definition.clone()]),
        Err(InvalidIdentity)
    );
    let mutations: [fn(&mut CapabilityDefinitionV1); 3] = [
        |d| d.name.clear(),
        |d| d.description.clear(),
        |d| d.operations.clear(),
    ];
    for mutate in mutations {
        let mut invalid = definition.clone();
        mutate(&mut invalid);
        assert_eq!(
            PublicCapabilityCatalogV1::new("r", vec![invalid]),
            Err(InvalidIdentity)
        );
    }

    let mut entries = known_public_capability_definitions_v1();
    entries.reverse();
    let catalog = PublicCapabilityCatalogV1::new("inventory", entries).unwrap();
    let matrix = include_str!(
        "../../../build-control/orchestrator-architecture/FEATURE_CAPABILITY_MATRIX.md"
    );
    let mut expected: Vec<_> = matrix
        .lines()
        .filter_map(|line| {
            let (id, remaining) = line.strip_prefix("| `")?.split_once("` | ")?;
            Some((id, remaining.split_once(" |")?.0))
        })
        .collect();
    expected.push(("goal.semantic_evaluation", "Semantic goal evaluation"));
    expected.sort_unstable();
    assert_eq!(expected.len(), 24);
    for entry in catalog.definitions() {
        config
            .status
            .insert(entry.id.clone(), ConfigurationStatusV1::Enabled);
    }
    let projected = public_capability_catalog_v1(&catalog, &config).unwrap();
    assert_eq!(
        projected
            .iter()
            .map(|e| (e.capability_id.as_str(), e.name.as_str()))
            .collect::<Vec<_>>(),
        expected
    );
    assert!(projected.iter().all(|e| !e.build_supported
        && e.operations.is_empty()
        && e.configuration == ConfigurationStatusV1::Enabled
        && e.status == PublicCapabilityStatusV1::UnsupportedBuild));
    assert_eq!(
        projected,
        public_capability_catalog_v1(&catalog, &config).unwrap()
    );
    config.revision.clear();
    assert_eq!(
        public_capability_catalog_v1(&catalog, &config),
        Err(InvalidIdentity)
    );
}

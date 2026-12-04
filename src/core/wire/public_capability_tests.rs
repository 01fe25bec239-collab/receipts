use serde_json::{Value, json};

use super::*;
use crate::orchestration::{
    PublicCapabilityDenialV1, PublicCapabilityOutcomeV1, PublicCapabilityRequestV1,
    admit_public_capability_v1,
};

const ALLOW: &str = include_str!("../../../fixtures/public_capability/decision-allow.json");
const DENY: &str = include_str!("../../../fixtures/public_capability/decision-deny.json");
const CATALOG: &str = include_str!("../../../fixtures/public_capability/catalog.json");
const DECISION_SCHEMA: &str = include_str!("../../../schemas/PublicCapabilityDecision.schema.json");
const CATALOG_SCHEMA: &str = include_str!("../../../schemas/PublicCapabilityCatalog.schema.json");

fn json_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn differential(
    schema: &str,
    decode: impl Fn(&str) -> bool,
    samples: impl IntoIterator<Item = (Value, bool)>,
) {
    let validator = jsonschema::validator_for(&json_value(schema)).unwrap();
    for (sample, expected) in samples {
        assert_eq!(validator.is_valid(&sample), expected, "schema: {sample}");
        assert_eq!(decode(&sample.to_string()), expected, "codec: {sample}");
    }
}

fn edit(base: &Value, change: impl FnOnce(&mut Value)) -> Value {
    let mut value = base.clone();
    change(&mut value);
    value
}

fn remove(value: &mut Value, key: &str) {
    assert!(value.as_object_mut().unwrap().remove(key).is_some());
}

#[test]
fn public_capability_decision_schema_and_codec_agree() {
    let allow = json_value(ALLOW);
    let deny = json_value(DENY);
    let mut samples = vec![
        (allow.clone(), true),
        (deny.clone(), true),
        (
            edit(&deny, |v| v["authority_ref"] = json!("revoked-grant")),
            true,
        ),
        (
            edit(&deny, |v| v["decided_at"] = json!("string annotation")),
            true,
        ),
        (
            edit(&deny, |v| v["subject"]["operation"] = json!("ADVANCE_GOAL")),
            true,
        ),
        (
            edit(&deny, |v| v["subject"]["graph_version"] = json!(1.0)),
            true,
        ),
    ];
    for reason in [
        "UNKNOWN_CAPABILITY",
        "UNSUPPORTED_BUILD",
        "OPERATION_UNSUPPORTED",
        "CONFIGURATION_UNKNOWN",
        "CONFIGURATION_DISABLED",
        "AUTHORIZATION_MISSING",
        "AUTHORIZATION_DENIED",
        "AUTHORIZATION_STALE",
    ] {
        samples.push((edit(&deny, |v| v["denial_reason"] = json!(reason)), true));
    }
    for operation in [
        "START_GOAL",
        "ADVANCE_GOAL",
        "DISPATCH_WORKER",
        "BIND_MANAGER",
        "DISPOSE_SUBTASK",
        "REQUEST_INDEPENDENT_REVIEW",
        "EXPAND_REPAIR",
        "EVALUATE_SEMANTIC",
    ] {
        samples.push((
            edit(&allow, |v| v["subject"]["operation"] = json!(operation)),
            true,
        ));
    }
    for key in [
        "decision_id",
        "capability_id",
        "subject",
        "catalog_revision",
        "configuration_revision",
        "authority_ref",
        "decided_at",
        "outcome",
    ] {
        samples.push((edit(&allow, |v| remove(v, key)), false));
        samples.push((edit(&allow, |v| v[key] = Value::Null), false));
    }
    for key in [
        "project_id",
        "goal_id",
        "graph_id",
        "context_epoch",
        "operation",
    ] {
        samples.push((edit(&deny, |v| remove(&mut v["subject"], key)), false));
    }
    for key in ["graph_version", "node_id", "workstream_id"] {
        samples.push((edit(&deny, |v| v["subject"][key] = Value::Null), false));
    }
    for key in [
        "provider_auth",
        "provider_policy",
        "availability",
        "safety",
        "quality_floor",
        "entitlement_state",
        "credential",
        "dispatch_permitted",
    ] {
        samples.push((edit(&deny, |v| v[key] = json!("injected")), false));
        samples.push((
            edit(&deny, |v| v["subject"][key] = json!("injected")),
            false,
        ));
    }
    samples.extend([
        (
            edit(&allow, |v| {
                v["denial_reason"] = json!("AUTHORIZATION_DENIED")
            }),
            false,
        ),
        (edit(&deny, |v| remove(v, "denial_reason")), false),
        (edit(&deny, |v| v["denial_reason"] = Value::Null), false),
        (
            edit(&deny, |v| v["denial_reason"] = json!("PROVIDER_DOWN")),
            false,
        ),
        (
            edit(&deny, |v| v["outcome"] = json!("LOCKED_REQUIRES_PRO")),
            false,
        ),
        (
            edit(&deny, |v| v["subject"]["operation"] = json!("LAUNCH")),
            false,
        ),
        (
            edit(&deny, |v| v["subject"]["graph_version"] = json!(0)),
            false,
        ),
        (
            edit(&deny, |v| v["subject"]["context_epoch"] = json!(-1)),
            false,
        ),
        (
            edit(&deny, |v| v["subject"]["context_epoch"] = json!(1.5)),
            false,
        ),
        (
            edit(&deny, |v| v["decision_id"] = json!("界".repeat(200))),
            true,
        ),
        (
            edit(&deny, |v| v["decision_id"] = json!("界".repeat(201))),
            false,
        ),
        (
            edit(&deny, |v| v["capability_id"] = json!("graph.core\n")),
            false,
        ),
    ]);
    differential(
        DECISION_SCHEMA,
        |v| PublicCapabilityDecisionWireV1::from_json(v).is_ok(),
        samples,
    );
}

#[test]
fn public_capability_decision_preserves_tokens_and_requires_exact_operational_values() {
    for input in [ALLOW, DENY] {
        let wire = PublicCapabilityDecisionWireV1::from_json(input).unwrap();
        assert_eq!(
            PublicCapabilityDecisionWireV1::from_value(V::Object(wire.as_object().clone()))
                .unwrap(),
            wire
        );
        let decision = wire.to_decision().unwrap();
        assert_eq!(
            PublicCapabilityDecisionWireV1::from_decision(&decision),
            wire
        );
    }
    let allowed = PublicCapabilityDecisionWireV1::from_json(ALLOW)
        .unwrap()
        .to_decision()
        .unwrap();
    assert_eq!(
        allowed.subject().context_epoch.as_str(),
        "184467440737095516169"
    );
    assert_eq!(
        allowed.subject().graph_version.as_ref().unwrap().as_str(),
        "184467440737095516170"
    );
    let denied = PublicCapabilityDecisionWireV1::from_json(DENY)
        .unwrap()
        .to_decision()
        .unwrap();
    assert_eq!(denied.authority_ref(), None);
    assert_eq!(denied.subject().graph_version, None);
    assert_eq!(
        denied.outcome(),
        PublicCapabilityOutcomeV1::Deny(PublicCapabilityDenialV1::AuthorizationMissing)
    );

    for replacement in [
        "1.0",
        "1e0",
        "10E-1",
        "-0",
        "1e99999999999999999999999999999999999",
    ] {
        let input = DENY.replace(
            "\"context_epoch\": 0",
            &format!("\"context_epoch\": {replacement}"),
        );
        let wire = PublicCapabilityDecisionWireV1::from_json(&input).unwrap();
        assert!(
            wire.to_json()
                .contains(&format!("\"context_epoch\":{replacement}"))
        );
        assert_eq!(
            wire.to_decision(),
            Err(GraphWireError::Unsupported("context_epoch"))
        );
    }
    for (input, field) in [
        (
            ALLOW.replace("184467440737095516170", "2.0"),
            "graph_version",
        ),
        (
            DENY.replace("2026-12-03T00:00:00.000000002Z", "2026-12-03T00:00:00Z"),
            "decided_at",
        ),
        (
            DENY.replace(
                "2026-12-03T00:00:00.000000002Z",
                "2026-02-29T00:00:00.000000002Z",
            ),
            "decided_at",
        ),
        (DENY.replace("START_GOAL", "ADVANCE_GOAL"), "subject"),
        (ALLOW.replace("\"node_id\": \"review-a\",", ""), "subject"),
    ] {
        assert_eq!(
            PublicCapabilityDecisionWireV1::from_json(&input)
                .unwrap()
                .to_decision(),
            Err(GraphWireError::Unsupported(field))
        );
    }
    for input in [
        DENY.replace("{\n", "{\n\"outcome\":\"ALLOW\","),
        DENY.replace("\"graph_id\":", "\"graph_id\":\"second\",\"graph_id\":"),
        format!("{DENY} {{}}"),
    ] {
        assert_eq!(
            PublicCapabilityDecisionWireV1::from_json(&input),
            Err(GraphWireError::Json)
        );
    }
}

#[test]
fn public_capability_catalog_schema_and_codec_agree() {
    let catalog = json_value(CATALOG);
    let mut samples = vec![(catalog.clone(), true)];
    for key in [
        "catalog_revision",
        "project_id",
        "configuration_revision",
        "entries",
    ] {
        samples.push((edit(&catalog, |v| remove(v, key)), false));
        samples.push((edit(&catalog, |v| v[key] = Value::Null), false));
    }
    for key in [
        "capability_id",
        "name",
        "description",
        "operations",
        "build_supported",
        "configuration",
        "status",
    ] {
        samples.push((edit(&catalog, |v| remove(&mut v["entries"][0], key)), false));
        samples.push((
            edit(&catalog, |v| v["entries"][0][key] = Value::Null),
            false,
        ));
    }
    samples.extend([
        (edit(&catalog, |v| v["tier"] = json!("free")), false),
        (
            edit(&catalog, |v| {
                v["entries"][0]["tier_required"] = json!("pro")
            }),
            false,
        ),
        (
            edit(&catalog, |v| v["entries"][0]["provider"] = json!("mock")),
            false,
        ),
        (
            edit(&catalog, |v| {
                v["entries"][0]["status"] = json!("AVAILABLE_ENTITLED")
            }),
            false,
        ),
        (
            edit(&catalog, |v| {
                v["entries"][0]["configuration"] = json!("CONFIGURED")
            }),
            false,
        ),
        (
            edit(&catalog, |v| {
                v["entries"][0]["operations"] = json!(["START_GOAL", "START_GOAL"])
            }),
            false,
        ),
        (
            edit(&catalog, |v| {
                v["entries"][0]["operations"] = json!(["START_GOAL", "RUN_ADAPTER"])
            }),
            false,
        ),
        (
            edit(&catalog, |v| {
                v["entries"][0]["capability_id"] = json!("future.cap_9")
            }),
            true,
        ),
        (
            edit(&catalog, |v| v["entries"][0]["name"] = json!("")),
            false,
        ),
    ]);
    differential(
        CATALOG_SCHEMA,
        |v| PublicCapabilityCatalogWireV1::from_json(v).is_ok(),
        samples,
    );
}

#[test]
fn public_capability_catalog_conversion_validates_and_reencodes_in_order() {
    let canonical = PublicCapabilityCatalogWireV1::from_json(CATALOG).unwrap();
    let (catalog, config) = canonical.to_catalog().unwrap();
    assert_eq!(
        PublicCapabilityCatalogWireV1::from_catalog(&catalog, &config).unwrap(),
        canonical
    );

    let mut raw = json_value(CATALOG);
    raw["entries"][1]["operations"]
        .as_array_mut()
        .unwrap()
        .reverse();
    raw["entries"].as_array_mut().unwrap().reverse();
    let wire = PublicCapabilityCatalogWireV1::from_value(V::parse_json(&raw.to_string()).unwrap())
        .unwrap();
    assert_ne!(wire, canonical);
    assert_eq!(json_value(&wire.to_json()), raw);
    let (reordered, reordered_config) = wire.to_catalog().unwrap();
    assert_eq!((reordered, reordered_config), (catalog, config));

    let base = json_value(CATALOG);
    for (sample, error) in [
        (
            edit(&base, |v| {
                v["entries"][1]["capability_id"] = v["entries"][0]["capability_id"].clone()
            }),
            "entries",
        ),
        (
            edit(&base, |v| v["entries"][1]["operations"] = json!([])),
            "entries",
        ),
        (
            edit(&base, |v| v["entries"][0]["status"] = json!("CONFIGURED")),
            "status",
        ),
    ] {
        assert_eq!(
            PublicCapabilityCatalogWireV1::from_json(&sample.to_string())
                .unwrap()
                .to_catalog(),
            Err(GraphWireError::Unsupported(error))
        );
    }
    let duplicate = CATALOG.replace(
        "\"build_supported\":",
        "\"build_supported\":true,\"build_supported\":",
    );
    assert_eq!(
        PublicCapabilityCatalogWireV1::from_json(&duplicate),
        Err(GraphWireError::Json)
    );
    assert_eq!(
        PublicCapabilityCatalogWireV1::from_json(&format!("{CATALOG} false")),
        Err(GraphWireError::Json)
    );
}

#[test]
fn public_capability_decoded_allow_cannot_replace_user_authorization() {
    let decoded = PublicCapabilityDecisionWireV1::from_json(ALLOW)
        .unwrap()
        .to_decision()
        .unwrap();
    assert_eq!(decoded.outcome(), PublicCapabilityOutcomeV1::Allow);
    let request = PublicCapabilityRequestV1 {
        decision_id: decoded.decision_id().to_owned(),
        capability_id: decoded.capability_id().clone(),
        subject: decoded.subject().clone(),
    };
    let mut raw = json_value(CATALOG);
    raw["entries"][3]["configuration"] = json!("ENABLED");
    raw["entries"][3]["status"] = json!("CONFIGURED");
    let (catalog, config) = PublicCapabilityCatalogWireV1::from_json(&raw.to_string())
        .unwrap()
        .to_catalog()
        .unwrap();
    let decision =
        admit_public_capability_v1(&request, &catalog, &config, None, decoded.decided_at())
            .unwrap();
    assert_eq!(
        decision.outcome(),
        PublicCapabilityOutcomeV1::Deny(PublicCapabilityDenialV1::AuthorizationMissing)
    );
}

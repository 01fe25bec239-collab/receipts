//! Strict wire records for the product capability axis and catalog projection.

use receipts_state::{StateEpochValueV1, canonical_timestamp::CanonicalTimestampV1};

use super::*;
use crate::orchestration::{
    CapabilityConfigV1, CapabilityDefinitionV1, CapabilityOperationV1, ConfigurationStatusV1,
    OperationSubjectV1, PublicCapabilityCatalogEntryV1, PublicCapabilityCatalogV1,
    PublicCapabilityDecisionV1, PublicCapabilityDenialV1, PublicCapabilityOutcomeV1,
    PublicCapabilityRefusalV1, PublicCapabilityRequestV1, PublicCapabilityStatusV1,
    public_capability_catalog_v1,
};

wire_type!(
    /// Schema-shaped public capability decision. A decoded ALLOW is passive data.
    PublicCapabilityDecisionWireV1,
    validate_decision
);
wire_type!(
    /// Schema-shaped public capability catalog projection.
    PublicCapabilityCatalogWireV1,
    validate_catalog
);

fn validate_decision(map: &Map) -> WireResult<()> {
    const REQUIRED: &[&str] = &[
        "decision_id",
        "capability_id",
        "subject",
        "catalog_revision",
        "configuration_revision",
        "decided_at",
        "outcome",
    ];
    const FIELDS: &[&str] = &[
        "decision_id",
        "capability_id",
        "subject",
        "catalog_revision",
        "configuration_revision",
        "decided_at",
        "outcome",
        "authority_ref",
        "denial_reason",
    ];
    keys(map, FIELDS, REQUIRED, "PublicCapabilityDecision")?;
    for field in [
        "decision_id",
        "catalog_revision",
        "configuration_revision",
        "authority_ref",
    ] {
        identifier(map, field)?;
    }
    capability_id(map)?;
    string(map, "decided_at")?;
    let reason = string(map, "denial_reason")?;
    match string(map, "outcome")? {
        Some("ALLOW") if reason.is_none() && map.contains_key("authority_ref") => {}
        Some("DENY") if reason.and_then(PublicCapabilityDenialV1::parse).is_some() => {}
        _ => return Err(GraphWireError::Shape("outcome")),
    }

    let subject = object(&map["subject"], "subject")?;
    keys(
        subject,
        &[
            "project_id",
            "goal_id",
            "graph_id",
            "graph_version",
            "context_epoch",
            "node_id",
            "workstream_id",
            "operation",
        ],
        &[
            "project_id",
            "goal_id",
            "graph_id",
            "context_epoch",
            "operation",
        ],
        "subject",
    )?;
    for field in [
        "project_id",
        "goal_id",
        "graph_id",
        "node_id",
        "workstream_id",
    ] {
        identifier(subject, field)?;
    }
    integer(subject, "context_epoch", 0)?;
    integer(subject, "graph_version", 1)?;
    if string(subject, "operation")?
        .and_then(CapabilityOperationV1::parse)
        .is_none()
    {
        return Err(GraphWireError::Shape("operation"));
    }
    Ok(())
}

fn capability_id(map: &Map) -> WireResult<CapabilityName> {
    string(map, "capability_id")?
        .and_then(|id| CapabilityName::new(id).ok())
        .ok_or(GraphWireError::Shape("capability_id"))
}

fn validate_catalog(map: &Map) -> WireResult<()> {
    const FIELDS: &[&str] = &[
        "catalog_revision",
        "project_id",
        "configuration_revision",
        "entries",
    ];
    const ENTRY: &[&str] = &[
        "capability_id",
        "name",
        "description",
        "operations",
        "build_supported",
        "configuration",
        "status",
    ];
    keys(map, FIELDS, FIELDS, "PublicCapabilityCatalog")?;
    for field in ["catalog_revision", "project_id", "configuration_revision"] {
        identifier(map, field)?;
    }
    for entry in array(map, "entries")?.expect("required entries") {
        let entry = object(entry, "entries")?;
        keys(entry, ENTRY, ENTRY, "entries")?;
        capability_id(entry)?;
        nonempty(entry, "name")?;
        nonempty(entry, "description")?;
        if !matches!(entry["build_supported"], V::Boolean(_)) {
            return Err(GraphWireError::Shape("build_supported"));
        }
        if string(entry, "configuration")?
            .and_then(ConfigurationStatusV1::parse)
            .is_none()
        {
            return Err(GraphWireError::Shape("configuration"));
        }
        if string(entry, "status")?
            .and_then(PublicCapabilityStatusV1::parse)
            .is_none()
        {
            return Err(GraphWireError::Shape("status"));
        }
        let mut operations = std::collections::BTreeSet::new();
        for value in strings(entry, "operations")?.expect("required operations") {
            if CapabilityOperationV1::parse(value).is_none() || !operations.insert(value) {
                return Err(GraphWireError::Shape("operations"));
            }
        }
    }
    Ok(())
}

impl PublicCapabilityDecisionWireV1 {
    pub fn to_decision(&self) -> WireResult<PublicCapabilityDecisionV1> {
        let map = self.0.as_map();
        let subject = object(&map["subject"], "subject")?;
        let subject = OperationSubjectV1 {
            project_id: text(subject, "project_id").to_owned(),
            goal_id: text(subject, "goal_id").to_owned(),
            graph_id: text(subject, "graph_id").to_owned(),
            graph_version: lexeme(subject, "graph_version")
                .map(|v| version(v, "graph_version"))
                .transpose()?,
            context_epoch: StateEpochValueV1::try_from(
                lexeme(subject, "context_epoch").expect("validated epoch"),
            )
            .map_err(|_| GraphWireError::Unsupported("context_epoch"))?,
            node_id: opt_text(subject, "node_id").map(str::to_owned),
            workstream_id: opt_text(subject, "workstream_id").map(str::to_owned),
            operation: CapabilityOperationV1::parse(text(subject, "operation"))
                .expect("validated operation"),
        };
        subject
            .validate()
            .map_err(|_| GraphWireError::Unsupported("subject"))?;
        let decided_at = CanonicalTimestampV1::parse(text(map, "decided_at"))
            .map_err(|_| GraphWireError::Unsupported("decided_at"))?;
        let outcome = opt_text(map, "denial_reason")
            .map(|value| PublicCapabilityDenialV1::parse(value).expect("validated denial reason"))
            .map_or(
                PublicCapabilityOutcomeV1::Allow,
                PublicCapabilityOutcomeV1::Deny,
            );
        Ok(PublicCapabilityDecisionV1::from_validated_parts(
            PublicCapabilityRequestV1 {
                decision_id: text(map, "decision_id").to_owned(),
                capability_id: capability_id(map)?,
                subject,
            },
            text(map, "catalog_revision").to_owned(),
            text(map, "configuration_revision").to_owned(),
            opt_text(map, "authority_ref").map(str::to_owned),
            decided_at,
            outcome,
        ))
    }

    pub fn from_decision(decision: &PublicCapabilityDecisionV1) -> Self {
        let subject = decision.subject();
        let mut subject_map = Map::from([
            ("project_id".into(), s(&subject.project_id)),
            ("goal_id".into(), s(&subject.goal_id)),
            ("graph_id".into(), s(&subject.graph_id)),
            ("context_epoch".into(), num(subject.context_epoch.as_str())),
            ("operation".into(), s(subject.operation.as_str())),
        ]);
        put(
            &mut subject_map,
            "graph_version",
            subject.graph_version.as_ref().map(|v| num(v.as_str())),
        );
        put(
            &mut subject_map,
            "node_id",
            subject.node_id.as_deref().map(s),
        );
        put(
            &mut subject_map,
            "workstream_id",
            subject.workstream_id.as_deref().map(s),
        );

        let mut map = Map::from([
            ("decision_id".into(), s(decision.decision_id())),
            ("capability_id".into(), s(decision.capability_id().as_str())),
            ("subject".into(), object_value(subject_map)),
            ("catalog_revision".into(), s(decision.catalog_revision())),
            (
                "configuration_revision".into(),
                s(decision.configuration_revision()),
            ),
            ("decided_at".into(), s(decision.decided_at().as_str())),
        ]);
        put(&mut map, "authority_ref", decision.authority_ref().map(s));
        let outcome = match decision.outcome() {
            PublicCapabilityOutcomeV1::Allow => "ALLOW",
            PublicCapabilityOutcomeV1::Deny(reason) => {
                map.insert("denial_reason".into(), s(reason.as_str()));
                "DENY"
            }
        };
        map.insert("outcome".into(), s(outcome));
        Self(OrchestrationJsonObjectV1::new(map))
    }
}

impl PublicCapabilityCatalogWireV1 {
    /// Validates decoded projection data, including unique capability IDs and
    /// consistency of each derived status. Use trusted composition for admission.
    pub fn to_catalog(&self) -> WireResult<(PublicCapabilityCatalogV1, CapabilityConfigV1)> {
        let map = self.0.as_map();
        let mut configuration = CapabilityConfigV1 {
            project_id: text(map, "project_id").to_owned(),
            revision: text(map, "configuration_revision").to_owned(),
            status: BTreeMap::new(),
        };
        let mut definitions = Vec::new();
        for entry in array(map, "entries")?.expect("validated entries") {
            let entry = object(entry, "entries")?;
            let id = capability_id(entry)?;
            let config = ConfigurationStatusV1::parse(text(entry, "configuration"))
                .expect("validated configuration");
            let build_supported = matches!(entry["build_supported"], V::Boolean(true));
            if PublicCapabilityStatusV1::derive(build_supported, config).as_str()
                != text(entry, "status")
            {
                return Err(GraphWireError::Unsupported("status"));
            }
            configuration.status.insert(id.clone(), config);
            definitions.push(CapabilityDefinitionV1 {
                id,
                name: text(entry, "name").to_owned(),
                description: text(entry, "description").to_owned(),
                operations: strings(entry, "operations")?
                    .expect("validated operations")
                    .into_iter()
                    .map(|v| CapabilityOperationV1::parse(v).expect("validated operation"))
                    .collect(),
                build_supported,
            });
        }
        let catalog = PublicCapabilityCatalogV1::new(text(map, "catalog_revision"), definitions)
            .map_err(|_| GraphWireError::Unsupported("entries"))?;
        Ok((catalog, configuration))
    }

    pub fn from_catalog(
        catalog: &PublicCapabilityCatalogV1,
        configuration: &CapabilityConfigV1,
    ) -> Result<Self, PublicCapabilityRefusalV1> {
        let entries = public_capability_catalog_v1(catalog, configuration)?;
        Ok(Self(OrchestrationJsonObjectV1::new(Map::from([
            ("catalog_revision".into(), s(catalog.revision())),
            ("project_id".into(), s(&configuration.project_id)),
            ("configuration_revision".into(), s(&configuration.revision)),
            (
                "entries".into(),
                V::Array(entries.iter().map(encode_entry).collect()),
            ),
        ]))))
    }
}

fn encode_entry(entry: &PublicCapabilityCatalogEntryV1) -> V {
    object_value(Map::from([
        ("capability_id".into(), s(entry.capability_id.as_str())),
        ("name".into(), s(&entry.name)),
        ("description".into(), s(&entry.description)),
        (
            "operations".into(),
            V::Array(entry.operations.iter().map(|op| s(op.as_str())).collect()),
        ),
        ("build_supported".into(), V::Boolean(entry.build_supported)),
        ("configuration".into(), s(entry.configuration.as_str())),
        ("status".into(), s(entry.status.as_str())),
    ]))
}

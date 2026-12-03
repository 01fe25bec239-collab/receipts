//! Pure product capability decisions over trusted composition inputs.

use std::collections::{BTreeMap, BTreeSet};

use receipts_state::{StateEpochValueV1, canonical_timestamp::CanonicalTimestampV1};

use crate::{CapabilityName, GraphVersionV1, MAX_IDENTIFIER_LENGTH};

macro_rules! vocabulary {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            pub(crate) fn parse(value: &str) -> Option<Self> {
                match value {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

vocabulary!(CapabilityOperationV1 {
    StartGoal => "START_GOAL",
    AdvanceGoal => "ADVANCE_GOAL",
    DispatchWorker => "DISPATCH_WORKER",
    BindManager => "BIND_MANAGER",
    DisposeSubtask => "DISPOSE_SUBTASK",
    RequestIndependentReview => "REQUEST_INDEPENDENT_REVIEW",
    ExpandRepair => "EXPAND_REPAIR",
    EvaluateSemantic => "EVALUATE_SEMANTIC",
});

vocabulary!(ConfigurationStatusV1 {
    Enabled => "ENABLED",
    Disabled => "DISABLED",
    Unknown => "UNKNOWN",
});

vocabulary!(PublicCapabilityStatusV1 {
    UnsupportedBuild => "UNSUPPORTED_BUILD",
    ConfigurationUnknown => "CONFIGURATION_UNKNOWN",
    ConfigurationDisabled => "CONFIGURATION_DISABLED",
    Configured => "CONFIGURED",
});

vocabulary!(PublicCapabilityDenialV1 {
    UnknownCapability => "UNKNOWN_CAPABILITY",
    UnsupportedBuild => "UNSUPPORTED_BUILD",
    OperationUnsupported => "OPERATION_UNSUPPORTED",
    ConfigurationUnknown => "CONFIGURATION_UNKNOWN",
    ConfigurationDisabled => "CONFIGURATION_DISABLED",
    AuthorizationMissing => "AUTHORIZATION_MISSING",
    AuthorizationDenied => "AUTHORIZATION_DENIED",
    AuthorizationStale => "AUTHORIZATION_STALE",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserCapabilityGrantV1 {
    Authorized,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicCapabilityRefusalV1 {
    InvalidIdentity,
    ForeignEvidence,
    InvalidInterval,
}

impl std::fmt::Display for PublicCapabilityRefusalV1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidIdentity => "invalid public capability input identity or definition",
            Self::ForeignEvidence => "public capability evidence belongs to another subject",
            Self::InvalidInterval => "public capability grant interval must be increasing",
        })
    }
}

impl std::error::Error for PublicCapabilityRefusalV1 {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationSubjectV1 {
    pub project_id: String,
    pub goal_id: String,
    pub graph_id: String,
    pub graph_version: Option<GraphVersionV1>,
    pub context_epoch: StateEpochValueV1,
    pub node_id: Option<String>,
    pub workstream_id: Option<String>,
    pub operation: CapabilityOperationV1,
}

fn valid_id(value: &str) -> bool {
    (1..=MAX_IDENTIFIER_LENGTH).contains(&value.chars().count())
}

impl OperationSubjectV1 {
    pub(crate) fn validate(&self) -> Result<(), PublicCapabilityRefusalV1> {
        use CapabilityOperationV1::*;
        if ![&self.project_id, &self.goal_id, &self.graph_id]
            .into_iter()
            .all(|value| valid_id(value))
            || !self.node_id.as_deref().is_none_or(valid_id)
            || !self.workstream_id.as_deref().is_none_or(valid_id)
            || (self.graph_version.is_none() && self.operation != StartGoal)
            || (self.node_id.is_none()
                && matches!(
                    self.operation,
                    DispatchWorker | ExpandRepair | RequestIndependentReview
                ))
        {
            return Err(PublicCapabilityRefusalV1::InvalidIdentity);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDefinitionV1 {
    pub id: CapabilityName,
    pub name: String,
    pub description: String,
    pub operations: BTreeSet<CapabilityOperationV1>,
    pub build_supported: bool,
}

/// Validated, immutable capability definitions supplied by composition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicCapabilityCatalogV1 {
    revision: String,
    definitions: Vec<CapabilityDefinitionV1>,
}

impl PublicCapabilityCatalogV1 {
    pub fn new(
        revision: &str,
        mut definitions: Vec<CapabilityDefinitionV1>,
    ) -> Result<Self, PublicCapabilityRefusalV1> {
        definitions.sort_by(|a, b| a.id.cmp(&b.id));
        if !valid_id(revision)
            || definitions.iter().any(|definition| {
                definition.name.is_empty()
                    || definition.description.is_empty()
                    || (definition.build_supported && definition.operations.is_empty())
            })
            || definitions.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(PublicCapabilityRefusalV1::InvalidIdentity);
        }
        Ok(Self {
            revision: revision.to_owned(),
            definitions,
        })
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn definitions(&self) -> &[CapabilityDefinitionV1] {
        &self.definitions
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityConfigV1 {
    pub project_id: String,
    pub revision: String,
    pub status: BTreeMap<CapabilityName, ConfigurationStatusV1>,
}

impl CapabilityConfigV1 {
    fn validate(&self) -> Result<(), PublicCapabilityRefusalV1> {
        if !valid_id(&self.project_id) || !valid_id(&self.revision) {
            return Err(PublicCapabilityRefusalV1::InvalidIdentity);
        }
        Ok(())
    }

    fn configuration(&self, id: &CapabilityName) -> ConfigurationStatusV1 {
        self.status
            .get(id)
            .copied()
            .unwrap_or(ConfigurationStatusV1::Unknown)
    }
}

/// Scoped user authorization supplied by trusted composition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityAuthorizationV1 {
    pub authority_ref: String,
    pub subject: OperationSubjectV1,
    pub capability_id: CapabilityName,
    pub catalog_revision: String,
    pub configuration_revision: String,
    pub grant: UserCapabilityGrantV1,
    pub valid_from: CanonicalTimestampV1,
    pub expires_at: CanonicalTimestampV1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicCapabilityRequestV1 {
    pub decision_id: String,
    pub subject: OperationSubjectV1,
    pub capability_id: CapabilityName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicCapabilityOutcomeV1 {
    Allow,
    Deny(PublicCapabilityDenialV1),
}

/// A passive record of the product capability axis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicCapabilityDecisionV1 {
    request: PublicCapabilityRequestV1,
    catalog_revision: String,
    configuration_revision: String,
    authority_ref: Option<String>,
    decided_at: CanonicalTimestampV1,
    outcome: PublicCapabilityOutcomeV1,
}

impl PublicCapabilityDecisionV1 {
    pub(crate) fn from_validated_parts(
        request: PublicCapabilityRequestV1,
        catalog_revision: String,
        configuration_revision: String,
        authority_ref: Option<String>,
        decided_at: CanonicalTimestampV1,
        outcome: PublicCapabilityOutcomeV1,
    ) -> Self {
        Self {
            request,
            catalog_revision,
            configuration_revision,
            authority_ref,
            decided_at,
            outcome,
        }
    }

    pub fn decision_id(&self) -> &str {
        &self.request.decision_id
    }
    pub fn capability_id(&self) -> &CapabilityName {
        &self.request.capability_id
    }
    pub fn subject(&self) -> &OperationSubjectV1 {
        &self.request.subject
    }
    pub fn catalog_revision(&self) -> &str {
        &self.catalog_revision
    }
    pub fn configuration_revision(&self) -> &str {
        &self.configuration_revision
    }
    pub fn authority_ref(&self) -> Option<&str> {
        self.authority_ref.as_deref()
    }
    pub fn decided_at(&self) -> &CanonicalTimestampV1 {
        &self.decided_at
    }
    pub fn outcome(&self) -> PublicCapabilityOutcomeV1 {
        self.outcome
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicCapabilityCatalogEntryV1 {
    pub capability_id: CapabilityName,
    pub name: String,
    pub description: String,
    pub operations: BTreeSet<CapabilityOperationV1>,
    pub build_supported: bool,
    pub configuration: ConfigurationStatusV1,
    pub status: PublicCapabilityStatusV1,
}

impl PublicCapabilityStatusV1 {
    pub(crate) fn derive(build_supported: bool, configuration: ConfigurationStatusV1) -> Self {
        match (build_supported, configuration) {
            (false, _) => Self::UnsupportedBuild,
            (true, ConfigurationStatusV1::Unknown) => Self::ConfigurationUnknown,
            (true, ConfigurationStatusV1::Disabled) => Self::ConfigurationDisabled,
            (true, ConfigurationStatusV1::Enabled) => Self::Configured,
        }
    }
}

pub fn public_capability_catalog_v1(
    catalog: &PublicCapabilityCatalogV1,
    configuration: &CapabilityConfigV1,
) -> Result<Vec<PublicCapabilityCatalogEntryV1>, PublicCapabilityRefusalV1> {
    configuration.validate()?;
    Ok(catalog
        .definitions
        .iter()
        .map(|definition| {
            let config = configuration.configuration(&definition.id);
            PublicCapabilityCatalogEntryV1 {
                capability_id: definition.id.clone(),
                name: definition.name.clone(),
                description: definition.description.clone(),
                operations: definition.operations.clone(),
                build_supported: definition.build_supported,
                configuration: config,
                status: PublicCapabilityStatusV1::derive(definition.build_supported, config),
            }
        })
        .collect())
}

/// Derives a product-axis decision against the supplied current inputs.
pub fn admit_public_capability_v1(
    request: &PublicCapabilityRequestV1,
    catalog: &PublicCapabilityCatalogV1,
    configuration: &CapabilityConfigV1,
    authorization: Option<&CapabilityAuthorizationV1>,
    now: &CanonicalTimestampV1,
) -> Result<PublicCapabilityDecisionV1, PublicCapabilityRefusalV1> {
    use PublicCapabilityRefusalV1::*;

    request.subject.validate()?;
    configuration.validate()?;
    if !valid_id(&request.decision_id) {
        return Err(InvalidIdentity);
    }
    if let Some(grant) = authorization {
        grant.subject.validate()?;
        if ![
            &grant.authority_ref,
            &grant.catalog_revision,
            &grant.configuration_revision,
        ]
        .into_iter()
        .all(|value| valid_id(value))
        {
            return Err(InvalidIdentity);
        }
        if grant.valid_from >= grant.expires_at {
            return Err(InvalidInterval);
        }
        if grant.subject != request.subject || grant.capability_id != request.capability_id {
            return Err(ForeignEvidence);
        }
    }
    if configuration.project_id != request.subject.project_id {
        return Err(ForeignEvidence);
    }

    let outcome = denial_reason(request, catalog, configuration, authorization, now).map_or(
        PublicCapabilityOutcomeV1::Allow,
        PublicCapabilityOutcomeV1::Deny,
    );
    Ok(PublicCapabilityDecisionV1::from_validated_parts(
        request.clone(),
        catalog.revision.clone(),
        configuration.revision.clone(),
        authorization.map(|grant| grant.authority_ref.clone()),
        now.clone(),
        outcome,
    ))
}

fn denial_reason(
    request: &PublicCapabilityRequestV1,
    catalog: &PublicCapabilityCatalogV1,
    configuration: &CapabilityConfigV1,
    authorization: Option<&CapabilityAuthorizationV1>,
    now: &CanonicalTimestampV1,
) -> Option<PublicCapabilityDenialV1> {
    use PublicCapabilityDenialV1::*;

    if authorization.is_some_and(|grant| {
        grant.catalog_revision != catalog.revision
            || grant.configuration_revision != configuration.revision
            || now < &grant.valid_from
            || now >= &grant.expires_at
    }) {
        return Some(AuthorizationStale);
    }
    let Ok(index) = catalog
        .definitions
        .binary_search_by(|definition| definition.id.cmp(&request.capability_id))
    else {
        return Some(UnknownCapability);
    };
    let definition = &catalog.definitions[index];
    match PublicCapabilityStatusV1::derive(
        definition.build_supported,
        configuration.configuration(&request.capability_id),
    ) {
        PublicCapabilityStatusV1::UnsupportedBuild => Some(UnsupportedBuild),
        _ if !definition.operations.contains(&request.subject.operation) => {
            Some(OperationUnsupported)
        }
        PublicCapabilityStatusV1::ConfigurationUnknown => Some(ConfigurationUnknown),
        PublicCapabilityStatusV1::ConfigurationDisabled => Some(ConfigurationDisabled),
        PublicCapabilityStatusV1::Configured => match authorization.map(|grant| grant.grant) {
            None => Some(AuthorizationMissing),
            Some(UserCapabilityGrantV1::Denied) => Some(AuthorizationDenied),
            Some(UserCapabilityGrantV1::Authorized) => None,
        },
    }
}

/// Known public definitions. Composition supplies build and operation support.
pub fn known_public_capability_definitions_v1() -> Vec<CapabilityDefinitionV1> {
    [
        (
            "assurance.standard_or_higher",
            "STANDARD and HIGH_ASSURANCE profiles",
        ),
        ("catalog.view", "See all Free and Pro capabilities"),
        ("goal.semantic_evaluation", "Semantic goal evaluation"),
        ("graph.cache", "Local result cache"),
        ("graph.checkpoint", "Crash-safe checkpointing"),
        ("graph.core", "Execution Graph compile and execute"),
        ("graph.deterministic_checks", "Local quality gates"),
        ("graph.inspect", "Graph tree, status, node detail"),
        ("graph.provenance_basic", "Node results with exact SHA"),
        ("graph.resume", "Resume an interrupted graph"),
        (
            "graph.selective_retry",
            "Retry a node without rerunning the graph",
        ),
        ("graph.single_runtime", "Execute via one eligible runtime"),
        ("graph.validate", "Cycle detection, edge validation"),
        ("graph.workspace_isolation", "Git worktree isolation"),
        (
            "orchestration.distributed_roles",
            "Durable RUNTIME-A1/A2, ephemeral A3/A4",
        ),
        (
            "orchestration.multi_runtime",
            "Dispatch across multiple eligible runtimes",
        ),
        (
            "provenance.advanced",
            "Cross-provider attribution, routing archaeology",
        ),
        ("resume.cross_host", "Full distributed resume across hosts"),
        ("review.automatic_repair", "Automatic bounded A3→A4→repair"),
        (
            "review.cross_provider",
            "Reviewer on a different eligible provider",
        ),
        ("review.independent_a4", "Fresh independent auditor"),
        (
            "routing.cost_to_accepted_result",
            "Expected-cost optimisation",
        ),
        (
            "routing.model_intelligence",
            "Current-evidence capability routing",
        ),
        (
            "routing.provider_failover",
            "Frontier failover on unavailability",
        ),
    ]
    .into_iter()
    .map(|(id, label)| CapabilityDefinitionV1 {
        id: CapabilityName::new(id).expect("known inventory uses capability IDs"),
        name: label.to_owned(),
        description: label.to_owned(),
        operations: BTreeSet::new(),
        build_supported: false,
    })
    .collect()
}

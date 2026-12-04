//! State-layer foundation for the Receipts orchestration core.
//!
//! This crate implements the first slice of `M-STATE-1`: the SQLite-backed
//! State repository boundary, mandatory SQLite configuration, versioned
//! forward-only migrations, and an atomic transaction primitive.
//!
//! Encapsulation rules honored by this crate:
//!
//! * no `rusqlite` type and no raw SQL string crosses the public API;
//! * callers cannot execute arbitrary SQL;
//! * the backing store can be replaced later without other managers ever
//!   depending on SQLite directly.
//!
//! The frozen architecture has a single authoritative State writer (the
//! orchestrator core). This foundation provides no worker-, host-, adapter-,
//! or model-facing mutation path.

pub mod attempt;
pub mod authority;
pub mod availability_facts;
pub mod canonical_timestamp;
pub mod context_epoch;
pub mod context_manifest;
pub mod context_rehydration;
pub mod decision_records;
mod decision_schema;
pub mod entitlement;
pub mod epoch_value;
pub mod error;
pub mod event;
pub mod event_proposal;
pub mod executor_binding;
pub mod executor_binding_lease_expiry;
pub mod graph_history;
pub mod graph_node_result;
#[cfg(test)]
mod graph_node_result_tests;
pub mod graph_repository;
mod json_integer;
#[cfg(test)]
mod json_integer_tests;
pub mod logical_role;
pub mod logical_role_lifecycle;
pub mod materializers;
pub mod recovery;
pub mod repository;
pub mod startup_recovery;
pub mod trusted_core;
pub mod trusted_time;
pub mod wire;

mod migrations;

#[cfg(test)]
mod attempt_tests;

#[cfg(test)]
mod authority_tests;

#[cfg(test)]
mod context_epoch_advance_tests;

#[cfg(test)]
mod canonical_timestamp_tests;

#[cfg(test)]
mod context_epoch_invalidation_tests;

#[cfg(test)]
mod context_epoch_tests;

#[cfg(test)]
mod context_manifest_tests;

#[cfg(test)]
mod context_rehydration_tests;

#[cfg(test)]
mod decision_nested_tests;

#[cfg(test)]
mod decision_records_tests;

#[cfg(test)]
mod provenance_acceptance_tests;

#[cfg(test)]
mod event_guard_tests;

#[cfg(test)]
mod event_query_tests;

#[cfg(test)]
mod event_tests;

#[cfg(test)]
mod event_time_query_tests;

#[cfg(test)]
mod graph_repository_tests;

#[cfg(test)]
mod epoch_value_tests;

#[cfg(test)]
mod executor_binding_lease_tests;

#[cfg(test)]
mod executor_binding_lease_expiry_tests;

#[cfg(test)]
mod executor_binding_lease_renewal_temporal_tests;

#[cfg(test)]
mod executor_binding_release_tests;

#[cfg(test)]
mod executor_binding_single_active_tests;

#[cfg(test)]
mod executor_binding_tests;

#[cfg(test)]
mod logical_role_lifecycle_tests;

#[cfg(test)]
mod logical_role_tests;

#[cfg(test)]
mod materializers_tests;

#[cfg(test)]
mod continuation_order_tests;

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod startup_recovery_tests;

#[cfg(test)]
mod two_writer_tests;

pub mod atomic_publication;
#[cfg(test)]
mod atomic_publication_tests;
pub mod review_claim;
#[cfg(test)]
mod review_claim_tests;
#[cfg(test)]
mod review_seal_tests;
mod write_fault;

#[cfg(test)]
mod trusted_core_tests;

#[cfg(test)]
mod trusted_time_watermark_tests;

#[cfg(test)]
mod tests;

pub use atomic_publication::{
    DecisionPublicationReceiptV1, DecisionPublicationV1, GraphMutationPublicationV1,
    GraphPublicationOutcomeV1, GraphResultAttachmentV1, PublicationEventV1,
};
pub use attempt::{AttemptFinish, AttemptId, AttemptRecord, AttemptRole, AttemptStart};
pub use authority::{
    StatePublisherV1, StateReader, authoritative_event_publisher, context_epoch_advance_publisher,
};
pub use availability_facts::{
    AvailabilityFactKindV1, AvailabilityFactReceiptV1, AvailabilityFactSourceV1,
    AvailabilityFactV1, AvailabilityLifecycleStatusV1, AvailabilityLifecycleV1,
};
pub use canonical_timestamp::CanonicalTimestampV1;
pub use context_epoch::{
    ChangedSource, ChangedSourceRefType, ChangedSources, ContextEpoch, ContextEpochTrigger,
};
pub use context_manifest::{
    ContextManifest, ContextManifestSource, ContextSourceRef, ContextSourceRefType, RequiredFor,
    SourceClass,
};
pub use context_rehydration::{
    ArtifactMaterializer, ArtifactRefV1, BoundContextSourceRefV1, ContextRehydratedEventSupplier,
    ContextRehydrationAttempt, ContextRehydrationOutcome, ContextRehydrationRequest,
    ContextRehydrationSourceEvidence, ContextRehydrationStatus, ContextSourceBindingV1,
    ContextSourceDemand, ContextSourceTouchEvidence, ExternalSourceMaterialization,
    RehydratedContextSource, RepositorySnapshotMaterializer, RepositorySnapshotRefV1,
    SourceDigestComparison, SourceDisposition, SourceMaterializationFailure, StateQueryRefV1,
    context_rehydration_event_payload, context_source_digest_v1,
};
pub use decision_records::{
    DecisionRecordKind, DecisionRecordV1, ProvenanceChainV1, ProvenanceContradictionV1,
    ProvenanceLinkKind,
};
pub use epoch_value::StateEpochValueV1;
pub use error::{
    AttemptFailureCode, AttemptField, GraphFailureCode, GraphField, GraphPhase,
    PublicationFailureCode, RecordFailureCode, StateError,
};
pub use event::{
    ActorKind, EventActor, EventEnvelope, EventPayloadReference, EventQuery, EventSubject,
    EventTimeQueryV1, EventType, SubjectKind,
};
pub use event_proposal::{EventPersistReceiptV1, EventProposalOriginV1, EventProposalV1};
pub use executor_binding::{ExecutorBinding, ReleaseReason};
pub use executor_binding_lease_expiry::{
    ExecutorLeaseExpiryOutcomeV1, ExecutorLeaseExpiryRequestV2,
    ExecutorReleasedLifecycleAuthorityV1,
};
pub use graph_repository::{
    GraphCompilerRefV1, GraphGenesisReasonV1, GraphSourceEvidenceRefV1, PersistedCurrentGraphV1,
    ReadOnlyGraphReader, StateGraphEdgeRelationV1, StateGraphEdgeV1, StateGraphGenesisProvenanceV1,
    StateGraphGenesisV1, StateGraphNodeV1,
};
pub use logical_role::{LogicalRole, LogicalRoleStatus, LogicalRoleType};
pub use logical_role_lifecycle::{
    LogicalRoleHistoryEntryV1, RoleChangeEvidenceV1, RoleChangeKind, RoleChangeRefusal,
};
pub use materializers::{
    ArtifactCatalogEntryV1, ArtifactFileMaterializerV1, ArtifactPortV1, MaterializerRegistryV1,
    RepositoryPortV1,
};
pub use recovery::{
    ChangedSourceSuccessionRequestV1, ChangedSourceSuccessionV1, ContinuationClearanceV1,
    RecoveryRefusalV1, RehydrationRequiredV1, RoleRebindRequestV1, RoleRecoveryV1,
    StartupRecoveryReportV1,
};
pub use repository::SqliteStateRepository;
pub use review_claim::{
    ReviewClaimAbandonV1, ReviewClaimOutcomeV1, ReviewClaimRecordV1, ReviewClaimRequestV1,
    ReviewClaimResolutionV1, ReviewClaimSettlementV1, ReviewClaimStateV1, ReviewClaimTicketV1,
    ReviewRecoveryDataV1, ReviewSealRecordV1, ReviewSealRequestV1,
};
pub use startup_recovery::{
    DurableBindingState, StartupDurableInconsistency, StartupReconciliationRequirement,
    StartupRecoveryClassification, StartupRecoverySnapshot, classify_startup_recovery,
};
pub use trusted_core::{
    StateWriteAdmission, StateWriteOperationV1, StateWriteRefusalV1, StateWriteSubjectV1,
    TrustedCoreStore,
};
pub use trusted_time::{TrustedClockV1, TrustedTimeSampleV1, TrustedTimeWatermarkV1};

pub use graph_history::StateGraphMutationV1;
pub use graph_node_result::{PersistedNodeResultV1, StateGraphNodeResultV1};
pub use graph_repository::StateGraphSnapshotV1;
#[cfg(test)]
mod graph_history_tests;

pub mod checkpoint_ref;
pub mod output_ref;
pub use checkpoint_ref::CheckpointRecord;
pub use output_ref::OutputRef;
#[cfg(test)]
mod checkpoint_ref_tests;
#[cfg(test)]
mod output_ref_tests;

#[cfg(test)]
mod row_identity_tests;

pub mod goal_dispatch_authority;
#[cfg(test)]
mod goal_dispatch_authority_tests;
pub use goal_dispatch_authority::{DispatchLeaseV1, GoalDispatchAuthorityV1};
/// State records for goal setup, dispatch and finalization.
///
/// ```
/// use receipts_state::GoalDispatchV1;
/// use receipts_state::wave3_setup::GoalDispatchV1 as ModuleGoalDispatch;
///
/// let _: fn(ModuleGoalDispatch) -> GoalDispatchV1 = |dispatch| dispatch;
/// ```
pub mod wave3_setup;
pub use wave3_setup::{
    FinalizationRecordV1, GoalDefinitionV1, GoalDispatchRecordV1, GoalDispatchV1, GoalProgressV1,
    GoalRecordV1, LaunchResolutionV1, SetupRefusalV1, SetupWriteOutcomeV1,
};

#[cfg(test)]
mod wave3_setup_tests;

pub mod remote_publication;
pub use remote_publication::{
    RemoteDeletionAuthorizationV1, RemotePublicationIntentV1, RemotePublicationOutcomeV1,
    RemotePublicationRecordV1, RemotePublicationResultV1, remote_endpoint_allowed,
};

pub mod workspace_recovery;
pub use workspace_recovery::*;
#[cfg(test)]
mod workspace_recovery_tests;

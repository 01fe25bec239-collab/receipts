//! Repository-owned, versioned, forward-only schema migrations.
//!
//! Migrations live under `src/state/migrations/**`, are registered in a
//! single deterministic chain, and may only move a database forward. There is
//! no downgrade mechanism. The recorded schema-version representation is a
//! repository implementation detail and is not a cross-manager contract.

mod v0001_schema_foundation;
mod v0002_logical_role;
mod v0003_executor_binding;
mod v0004_event;
mod v0005_single_active_binding;
mod v0006_context_manifest;
mod v0007_context_epoch;
mod v0008_context_epoch_invalidation;
mod v0009_context_rehydration;
mod v0010_trusted_time_watermark;
mod v0011_context_epoch_changed_sources;
pub(crate) mod v0012_context_epoch_unbounded;
pub(crate) mod v0013_graph_repository;
pub(crate) mod v0014_execution_records;
pub(crate) mod v0015_graph_history;
pub(crate) mod v0016_checkpoint_refs;
pub(crate) mod v0017_decision_records;
pub(crate) mod v0018_manifest_successors;
pub(crate) mod v0019_row_identity;
pub(crate) mod v0020_trusted_core;
pub(crate) mod v0021_publication_claims;
pub(crate) mod v0022_order_and_seal;

pub(crate) mod v0023_graph_publication_identity;

pub(crate) mod v0024_wave3_setup;
pub(crate) mod v0025_remote_publication;
// Historical entrypoint refers to its old current head; retain its source unchanged.
#[allow(dead_code)]
pub(crate) mod v0026_remote_workflow;
#[allow(dead_code)]
pub(crate) mod v0027_workspace_recovery;
pub(crate) mod v0028_workspace_recovery_progress;
pub(crate) mod v0029_goal_dispatch_authority;

use crate::error::StateError;

/// One forward-only migration.
#[derive(Clone, Copy)]
pub(crate) struct Migration {
    /// Explicit, monotonically increasing schema version produced by this
    /// migration.
    pub(crate) version: u32,
    /// Stable human-readable migration name.
    pub(crate) name: &'static str,
    /// SQL applied atomically by this migration.
    pub(crate) sql: &'static str,
}

/// The registered migration chain, in deterministic application order.
static REGISTERED: &[Migration] = &[
    v0001_schema_foundation::MIGRATION,
    v0002_logical_role::MIGRATION,
    v0003_executor_binding::MIGRATION,
    v0004_event::MIGRATION,
    v0005_single_active_binding::MIGRATION,
    v0006_context_manifest::MIGRATION,
    v0007_context_epoch::MIGRATION,
    v0008_context_epoch_invalidation::MIGRATION,
    v0009_context_rehydration::MIGRATION,
    v0010_trusted_time_watermark::MIGRATION,
    v0011_context_epoch_changed_sources::MIGRATION,
    v0012_context_epoch_unbounded::MIGRATION,
    v0013_graph_repository::MIGRATION,
    v0014_execution_records::MIGRATION,
    v0015_graph_history::MIGRATION,
    v0016_checkpoint_refs::MIGRATION,
    v0017_decision_records::MIGRATION,
    v0018_manifest_successors::MIGRATION,
    v0019_row_identity::MIGRATION,
    v0020_trusted_core::MIGRATION,
    v0021_publication_claims::MIGRATION,
    v0022_order_and_seal::MIGRATION,
    v0023_graph_publication_identity::MIGRATION,
    v0024_wave3_setup::MIGRATION,
    v0025_remote_publication::MIGRATION,
    v0026_remote_workflow::MIGRATION,
    v0027_workspace_recovery::MIGRATION,
    v0028_workspace_recovery_progress::MIGRATION,
    v0029_goal_dispatch_authority::MIGRATION,
];

/// The registered migration chain in application order.
pub(crate) fn registered() -> &'static [Migration] {
    REGISTERED
}

/// Validates that a chain is non-empty, starts at version 1, and increases
/// contiguously, so application order is fully deterministic.
pub(crate) fn validate_chain(chain: &[Migration]) -> Result<(), StateError> {
    let Some(first) = chain.first() else {
        return Err(StateError::MigrationChainInvalid {
            detail: "the migration chain is empty".to_string(),
        });
    };
    if first.version != 1 {
        return Err(StateError::MigrationChainInvalid {
            detail: format!(
                "the first migration must be version 1, found {}",
                first.version
            ),
        });
    }
    for (previous, current) in chain.iter().zip(chain.iter().skip(1)) {
        if current.version != previous.version + 1 {
            return Err(StateError::MigrationChainInvalid {
                detail: format!(
                    "migration versions must increase contiguously, but {} is followed by {}",
                    previous.version, current.version
                ),
            });
        }
    }
    for migration in chain {
        if migration.sql.trim().is_empty() {
            return Err(StateError::MigrationChainInvalid {
                detail: format!("migration {} has empty SQL", migration.version),
            });
        }
    }
    Ok(())
}

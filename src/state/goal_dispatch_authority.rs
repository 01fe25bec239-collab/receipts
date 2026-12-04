//! Immutable manager evidence for a scoped dispatch reservation.
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{
    CanonicalTimestampV1, ContinuationClearanceV1, GoalDispatchRecordV1, GoalDispatchV1,
    LogicalRoleStatus, LogicalRoleType, RecoveryRefusalV1, SetupRefusalV1, StateEpochValueV1,
    StateError, TrustedTimeSampleV1,
    context_manifest::read_context_manifest,
    context_rehydration::{read_attempt, supports_continuation},
    executor_binding::read_executor_binding,
    graph_repository as graph,
    logical_role::read_logical_role,
    recovery,
    trusted_time::{read_watermark, validate_sample},
};

/// The current manager binding and exact stored deadline expected by Core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchLeaseV1 {
    pub manager_role_id: String,
    pub expected_binding_id: String,
    pub expected_lease_expires_at: String,
}

/// Historical reservation evidence for the exact manager, attempt and reread.
#[derive(Clone, PartialEq, Eq)]
pub struct GoalDispatchAuthorityV1 {
    pub dispatch: GoalDispatchRecordV1,
    pub manager: DispatchLeaseV1,
    pub clearance: ContinuationClearanceV1,
    pub reserved_at: String,
    pub clock_source_id: String,
    pub clock_contract_version: String,
    pub request_sha256: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeadlineCheck {
    Exact,
    RenewalAllowed,
}

fn stale(reason: SetupRefusalV1) -> StateError {
    StateError::SetupRefused { reason }
}

impl DispatchLeaseV1 {
    pub(crate) fn validate(&self) -> Result<CanonicalTimestampV1, StateError> {
        if !graph::id(&self.manager_role_id) || !graph::id(&self.expected_binding_id) {
            return Err(stale(SetupRefusalV1::InvalidShape));
        }
        CanonicalTimestampV1::parse(&self.expected_lease_expires_at)
    }
}

/// Check the live lease without trusting the worker's runtime or rehydration flag.
pub(crate) fn clearance(
    conn: &Connection,
    request: &GoalDispatchV1,
    lease: &DispatchLeaseV1,
    now: &CanonicalTimestampV1,
    deadline_check: DeadlineCheck,
) -> Result<ContinuationClearanceV1, StateError> {
    let expected = lease.validate()?;
    let role = read_logical_role(conn, &lease.manager_role_id)?
        .ok_or_else(|| stale(SetupRefusalV1::MissingEvidence))?;
    if role.project_id != request.project_id {
        return Err(stale(SetupRefusalV1::ForeignEvidence));
    }
    if role.status != LogicalRoleStatus::Active {
        return Err(recovery::refused(
            &role.role_id,
            RecoveryRefusalV1::RoleNotActive,
        ));
    }
    if role.current_context_epoch.as_str() != request.context_epoch {
        return Err(stale(SetupRefusalV1::StaleEpoch));
    }
    if role.active_binding_id.as_deref() != Some(lease.expected_binding_id.as_str()) {
        return Err(stale(SetupRefusalV1::StaleLease));
    }
    let binding =
        read_executor_binding(conn, &lease.expected_binding_id)?.ok_or_else(graph::corrupt)?;
    let deadline = CanonicalTimestampV1::parse(&binding.lease_expires_at)?;
    if binding.role_id != role.role_id
        || CanonicalTimestampV1::parse(&binding.bound_at)? > *now
        || deadline < expected
        || (deadline_check == DeadlineCheck::Exact
            && binding.lease_expires_at != lease.expected_lease_expires_at)
    {
        return Err(stale(SetupRefusalV1::StaleLease));
    }
    crate::workspace_recovery::guard_role(conn, &role.role_id)?;
    crate::workspace_recovery::guard_binding(conn, &binding.binding_id)?;
    if role.role_type == LogicalRoleType::RuntimeA1
        && recovery::other_a1_bound(conn, &role.project_id, &role.role_id)?
    {
        return Err(recovery::refused(
            &role.role_id,
            RecoveryRefusalV1::OtherA1Bound,
        ));
    }
    recovery::clearance(conn, &role, now)?
        .map_err(|reason| recovery::refused(&role.role_id, reason))
}

#[derive(Serialize, Deserialize)]
enum ReservationFormat {
    #[serde(rename = "receipts.goal-dispatch.leased.v1")]
    LeasedV1,
}

/// Closed internal format. Both hashes are over domain-separated canonical JSON.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeasedReservation {
    format: ReservationFormat,
    pub(crate) body: LeasedReservationBody,
    authority_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeasedReservationBody {
    pub(crate) request: GoalDispatchV1,
    pub(crate) start: serde_json::Value,
    pub(crate) manager: DispatchLeaseV1,
    context_manifest_id: String,
    rehydration_attempt_id: String,
    reserved_at: String,
    clock_source_id: String,
    clock_contract_version: String,
    request_sha256: String,
}

fn digest(domain: &str, value: &impl Serialize) -> Result<String, StateError> {
    let bytes = serde_json_canonicalizer::to_vec(&(domain, value)).map_err(|_| graph::corrupt())?;
    Ok(crate::review_claim::sha256_hex(&bytes))
}

impl LeasedReservation {
    pub(crate) fn new(
        request: &GoalDispatchV1,
        start: serde_json::Value,
        manager: &DispatchLeaseV1,
        clearance: ContinuationClearanceV1,
        sample: TrustedTimeSampleV1,
    ) -> Result<Self, StateError> {
        let body = LeasedReservationBody {
            request_sha256: digest(
                "receipts.goal-dispatch.request.v1",
                &(request, &start, manager),
            )?,
            request: request.clone(),
            start,
            manager: manager.clone(),
            context_manifest_id: clearance.context_manifest_id,
            rehydration_attempt_id: clearance.rehydration_attempt_id,
            reserved_at: sample.canonical_utc_timestamp,
            clock_source_id: sample.clock_source_id,
            clock_contract_version: sample.clock_contract_version,
        };
        let format = ReservationFormat::LeasedV1;
        Ok(Self {
            authority_sha256: digest("receipts.goal-dispatch.authority.v1", &(&format, &body))?,
            format,
            body,
        })
    }

    pub(crate) fn verified_body(self) -> Result<LeasedReservationBody, StateError> {
        let b = &self.body;
        if self.authority_sha256
            != digest("receipts.goal-dispatch.authority.v1", &(&self.format, b))?
            || b.request_sha256
                != digest(
                    "receipts.goal-dispatch.request.v1",
                    &(&b.request, &b.start, &b.manager),
                )?
        {
            return Err(graph::corrupt());
        }
        Ok(self.body)
    }
}

impl LeasedReservationBody {
    pub(crate) fn verify_evidence(
        &self,
        conn: &Connection,
    ) -> Result<ContinuationClearanceV1, StateError> {
        let corrupt = graph::corrupt;
        let project = &self.request.project_id;
        let original_deadline = self.manager.validate().map_err(|_| corrupt())?;
        let (_, reserved) = validate_sample(TrustedTimeSampleV1 {
            canonical_utc_timestamp: self.reserved_at.clone(),
            clock_source_id: self.clock_source_id.clone(),
            clock_contract_version: self.clock_contract_version.clone(),
        })
        .map_err(|_| corrupt())?;
        let role = read_logical_role(conn, &self.manager.manager_role_id)?.ok_or_else(corrupt)?;
        let binding =
            read_executor_binding(conn, &self.manager.expected_binding_id)?.ok_or_else(corrupt)?;
        let manifest =
            read_context_manifest(conn, &self.context_manifest_id)?.ok_or_else(corrupt)?;
        let reread =
            read_attempt(conn, project, &self.rehydration_attempt_id)?.ok_or_else(corrupt)?;
        let watermark = read_watermark(conn, project)?.ok_or_else(corrupt)?;
        let epoch = StateEpochValueV1::try_from(self.request.context_epoch.as_str())
            .map_err(|_| corrupt())?;
        if role.project_id != *project
            || binding.role_id != role.role_id
            || manifest.project_id != *project
            || manifest.role_id != role.role_id
            || manifest.epoch != epoch
            || reread.executor_binding_id.as_deref() != Some(binding.binding_id.as_str())
            || !supports_continuation(&reread, &manifest)
            || CanonicalTimestampV1::parse(&binding.bound_at).map_err(|_| corrupt())? > reserved
            || reserved >= original_deadline
            || watermark.clock_source_id != self.clock_source_id
            || watermark.clock_contract_version != self.clock_contract_version
            || CanonicalTimestampV1::parse(&watermark.last_accepted_trusted_time)
                .map_err(|_| corrupt())?
                < reserved
        {
            return Err(corrupt());
        }
        Ok(ContinuationClearanceV1 {
            role_id: role.role_id,
            binding_id: binding.binding_id,
            context_manifest_id: manifest.manifest_id,
            context_epoch: epoch,
            rehydration_attempt_id: reread.rehydration_attempt_id,
        })
    }

    pub(crate) fn into_authority(
        self,
        dispatch: GoalDispatchRecordV1,
        clearance: ContinuationClearanceV1,
    ) -> GoalDispatchAuthorityV1 {
        GoalDispatchAuthorityV1 {
            dispatch,
            manager: self.manager,
            clearance,
            reserved_at: self.reserved_at,
            clock_source_id: self.clock_source_id,
            clock_contract_version: self.clock_contract_version,
            request_sha256: self.request_sha256,
        }
    }
}

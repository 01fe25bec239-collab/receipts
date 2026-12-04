//! Project-local feedback. Raw observations remain the durable history.
use std::cmp::Ordering;

use receipts_state::{DecisionRecordKind, DecisionRecordV1, SqliteStateRepository};
use sha2::{Digest, Sha256};

use crate::persistence::{
    Publication, PublicationReceipt, RoutingPersistError, RoutingStatePort, publish,
};
use crate::policy_eligibility::{ModelRoutingDateTimeV1, compare_instants};
use crate::wire::{decode_model_observation, encode_model_observation};
use crate::{
    DifficultyHint, ModelObservation, ModelObservationOutcome, RegistryCandidateIdentity,
    RoutingTaskClass,
};

#[derive(Debug)]
pub enum CalibrationError<E> {
    InvalidObservation,
    IdentityMismatch,
    Persistence(RoutingPersistError<E>),
}

fn valid(o: &ModelObservation, now: &ModelRoutingDateTimeV1) -> bool {
    [
        o.observation_id(),
        o.provider_id(),
        o.model_id(),
        o.runtime_id(),
        o.task_class(),
    ]
    .into_iter()
    .all(|id| !id.trim().is_empty())
        && o.tokens().flatten().is_none_or(|n| n >= 0)
        && [o.cost(), o.latency_seconds(), o.cost_to_accepted_result()]
            .into_iter()
            .flatten()
            .flatten()
            .all(|n| n.is_finite() && n >= 0.0)
        && matches!(
            compare_instants(o.observed_at(), now),
            Ok(Ordering::Less | Ordering::Equal)
        )
}

pub(crate) fn record_feedback<P: RoutingStatePort>(
    port: &mut P,
    project: &str,
    observation: &ModelObservation,
    now: &ModelRoutingDateTimeV1,
) -> Result<PublicationReceipt, CalibrationError<P::Error>> {
    if !valid(observation, now) {
        return Err(CalibrationError::InvalidObservation);
    }
    let record = DecisionRecordV1::parse(
        project,
        DecisionRecordKind::ModelObservation,
        observation.observation_id(),
        &encode_model_observation(observation),
    )
    .map_err(|e| CalibrationError::Persistence(RoutingPersistError::State(e)))?;
    let receipt = publish(
        port,
        &Publication {
            records: vec![record.clone()],
            ..Publication::default()
        },
    )
    .map_err(CalibrationError::Persistence)?;
    let stored = port
        .reader()
        .find_decision_record(project, record.kind(), record.record_id())
        .map_err(|e| CalibrationError::Persistence(RoutingPersistError::State(e)))?;
    if stored.as_ref() != Some(&record) {
        return Err(CalibrationError::Persistence(
            RoutingPersistError::ReceiptShape,
        ));
    }
    Ok(receipt)
}

pub(crate) fn load_feedback<E>(
    reader: &SqliteStateRepository,
    project: &str,
) -> Result<Vec<ModelObservation>, CalibrationError<E>> {
    reader
        .list_decision_records(project, DecisionRecordKind::ModelObservation, None)
        .map_err(|e| CalibrationError::Persistence(RoutingPersistError::State(e)))?
        .iter()
        .map(|record| {
            let o = decode_model_observation(record.record_json())
                .map_err(|e| CalibrationError::Persistence(RoutingPersistError::Decode(e)))?;
            if o.observation_id() != record.record_id() {
                return Err(CalibrationError::IdentityMismatch);
            }
            Ok(o)
        })
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Calibration {
    pub first_pass: u64,
    pub accepted_after_repair: u64,
    pub rejected: u64,
    pub runtime_failures: u64,
    pub timeouts: u64,
    pub cancelled: u64,
    pub user_overrides: u64,
    pub excluded: u64,
    pub invalid: u64,
    pub mean_repairs: SampleMean,
    pub mean_latency: SampleMean,
    pub mean_cost: SampleMean,
    pub mean_tokens: SampleMean,
    pub mean_cost_to_acceptance: SampleMean,
    /// SHA-256 over canonical contributing quality observations, in State
    /// identity order, each followed by a newline.
    pub quality_evidence_sha256: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SampleMean {
    pub count: u64,
    pub mean: Option<f64>,
}

impl SampleMean {
    fn add(&mut self, value: Option<f64>) {
        if let Some(value) = value {
            self.count += 1;
            let old = self.mean.unwrap_or(0.0);
            self.mean = Some(old + (value - old) / self.count as f64);
        }
    }
}

impl Calibration {
    /// First-pass acceptance and rejection are counted by feedback observation.
    /// Outages, timeouts, cancellations and overrides have their own counts.
    pub fn quality_samples(&self) -> u64 {
        self.first_pass + self.accepted_after_repair + self.rejected
    }

    pub fn rejection_rate(&self) -> Option<f64> {
        let samples = self.quality_samples();
        (samples > 0).then(|| (self.rejected + self.accepted_after_repair) as f64 / samples as f64)
    }

    /// Descriptive Wilson interval for local first-pass rejection. Feedback
    /// may be correlated, so this interval is not a significance claim.
    pub fn rejection_interval(&self) -> Option<(f64, f64)> {
        let p = self.rejection_rate()?;
        let n = self.quality_samples() as f64;
        let z = 1.96_f64;
        let divisor = 1.0 + z * z / n;
        let center = (p + z * z / (2.0 * n)) / divisor;
        let spread = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / divisor;
        Some(((center - spread).max(0.0), (center + spread).min(1.0)))
    }

    pub(crate) fn summarize(
        observations: &[ModelObservation],
        candidate: &RegistryCandidateIdentity,
        class: RoutingTaskClass,
        difficulty: DifficultyHint,
        now: &ModelRoutingDateTimeV1,
    ) -> Self {
        use ModelObservationOutcome::*;
        let mut result = Self::default();
        let mut cohort_digest = Sha256::new();
        for o in observations.iter().filter(|o| {
            o.provider_id() == candidate.provider_id().as_str()
                && o.model_id() == candidate.model_id().as_str()
                && o.runtime_id() == candidate.runtime_id().as_str()
                && o.task_class() == class.as_str()
                && o.difficulty_hint().unwrap_or(DifficultyHint::Unknown) == difficulty
        }) {
            if !valid(o, now) {
                result.invalid += 1;
                continue;
            }
            if o.excluded_from_calibration() == Some(true) {
                result.excluded += 1;
                match o.outcome() {
                    RuntimeFailure => result.runtime_failures += 1,
                    Timeout => result.timeouts += 1,
                    _ => {}
                }
                continue;
            }
            if matches!(
                o.outcome(),
                AcceptedFirstPass | AcceptedAfterRepair | Rejected
            ) {
                cohort_digest.update(encode_model_observation(o).as_bytes());
                cohort_digest.update(b"\n");
            }
            match o.outcome() {
                AcceptedFirstPass => result.first_pass += 1,
                AcceptedAfterRepair => result.accepted_after_repair += 1,
                Rejected => result.rejected += 1,
                RuntimeFailure => result.runtime_failures += 1,
                Timeout => result.timeouts += 1,
                Cancelled => result.cancelled += 1,
                UserOverride => result.user_overrides += 1,
            }
            result.mean_latency.add(o.latency_seconds().flatten());
            result.mean_cost.add(o.cost().flatten());
            result
                .mean_tokens
                .add(o.tokens().flatten().map(|n| n as f64));
            if matches!(o.outcome(), AcceptedFirstPass | AcceptedAfterRepair) {
                result.mean_repairs.add(o.repair_count().map(|n| n as f64));
                result
                    .mean_cost_to_acceptance
                    .add(o.cost_to_accepted_result().flatten());
            }
        }
        if result.quality_samples() > 0 {
            result.quality_evidence_sha256 = Some(
                cohort_digest
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            );
        }
        result
    }
}

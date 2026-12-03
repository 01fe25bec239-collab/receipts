//! Trusted owner facade for public Routing and Model Intelligence.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use receipts_runtime_adapters::RuntimeCapabilities;
use receipts_state::{DecisionRecordKind, EventPersistReceiptV1};

use super::calibration::{Calibration, CalibrationError, load_feedback, record_feedback};
use super::metrics::{MetricsReport, RoutingMetrics, SpendTotals};
use super::refresh::{
    CapabilityRefresh, FreshnessPolicy, ModelListObservation, ModelListProducer, RefreshResult,
    RefreshTrigger, fresh,
};
use super::{LifecycleEvidence, LifecycleState, LifecycleTransition, RoutablePromotionEvidence};
use crate::persistence::{
    EventScope, PublicationReceipt, RoutingPersistError, RoutingStatePort, durable_safety_hold,
    load_decision, persist_managed_decision, persist_request, safety_hold_reason,
};
use crate::policy_eligibility::{ModelRoutingDateTimeV1, compare_instants};
use crate::registry::persistence::{RUNTIME_PROBE_PREFIX, probe_entries};
use crate::registry::{
    CapabilityEvidence, CapabilityId, CapabilityOutcome, CapabilitySubject, CapabilityValue,
    Freshness, Observation, PersistentRegistry, ProviderId, Registry, RegistryPersistError,
    ResolveError, RuntimeId,
};
use crate::router::managed::{
    CandidateQuery, LiveRegistry, LiveRouteContext, ManagedRouteError, evaluate,
};
use crate::router::{confidence_rank, task_class_floor};
use crate::{
    DifficultyHint, ModelObservation, RegistryCandidateIdentity, RoutedDecision,
    RoutingDecisionOutcome, RoutingQualityFloor, RoutingRequest, RoutingTaskClass,
};

#[derive(Debug)]
pub enum IntelligenceError<E> {
    ScopeMismatch,
    InvalidEvidence,
    InvalidFallback,
    DurableSafetyHold,
    InsufficientCalibration,
    Registry(RegistryPersistError<E>),
    Calibration(CalibrationError<E>),
    Routing(ManagedRouteError),
    Persistence(RoutingPersistError<E>),
}

pub struct RoutingIntelligence {
    registry: PersistentRegistry,
    freshness: FreshnessPolicy,
    refresh_failures: BTreeMap<ProviderId, u32>,
    capability_refresh_failures: BTreeSet<(CapabilitySubject, CapabilityId)>,
    refreshed_at: BTreeMap<ProviderId, ModelRoutingDateTimeV1>,
    metrics: RoutingMetrics,
}

impl RoutingIntelligence {
    pub fn new(registry: PersistentRegistry, freshness: FreshnessPolicy) -> Self {
        Self {
            registry,
            freshness,
            refresh_failures: BTreeMap::new(),
            capability_refresh_failures: BTreeSet::new(),
            refreshed_at: BTreeMap::new(),
            metrics: RoutingMetrics::default(),
        }
    }

    pub fn registry(&self) -> &Registry {
        self.registry.registry()
    }

    fn check_scope<E>(&self, project: &str) -> Result<(), IntelligenceError<E>> {
        if self.registry.project_id() == project {
            Ok(())
        } else {
            Err(IntelligenceError::ScopeMismatch)
        }
    }

    pub fn refresh_models<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        provider: &ProviderId,
        now: &ModelRoutingDateTimeV1,
        trigger: RefreshTrigger,
        producer: &mut impl ModelListProducer,
    ) -> Result<RefreshResult, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        let started = Instant::now();
        let result = self.refresh_models_inner(port, scope, provider, now, trigger, producer);
        self.metrics.routing_seconds += started.elapsed().as_secs_f64();
        result
    }

    fn refresh_models_inner<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        provider: &ProviderId,
        now: &ModelRoutingDateTimeV1,
        trigger: RefreshTrigger,
        producer: &mut impl ModelListProducer,
    ) -> Result<RefreshResult, IntelligenceError<P::Error>> {
        if trigger == RefreshTrigger::Ttl
            && !self.refresh_failures.contains_key(provider)
            && self
                .registry()
                .model_list(provider.as_str())
                .is_some_and(|list| {
                    fresh(
                        &list.observation.observed_at,
                        now,
                        self.freshness.model_list_seconds,
                    )
                })
        {
            return Ok(RefreshResult::Cached);
        }
        let result = match producer.model_list(provider) {
            ModelListObservation::Known {
                provider: observed,
                list,
            } if &observed == provider => {
                // A producer replay of older cached evidence cannot clear stale state.
                if !fresh(
                    &list.observation.observed_at,
                    now,
                    self.freshness.model_list_seconds,
                ) {
                    return Err(IntelligenceError::InvalidEvidence);
                }
                let previous_at = self
                    .registry()
                    .model_list(provider.as_str())
                    .map(|l| l.observation.observed_at.clone());
                let observed_at = list.observation.observed_at.clone();
                self.registry
                    .record_model_list(port, scope, provider, list, now)
                    .map_err(IntelligenceError::Registry)?;
                if previous_at.as_ref().is_some_and(|at| {
                    crate::policy_eligibility::compare_instants(at, &observed_at)
                        == Ok(std::cmp::Ordering::Equal)
                }) {
                    return Ok(RefreshResult::Cached);
                }
                self.refresh_failures.remove(provider);
                self.refreshed_at.insert(provider.clone(), now.clone());
                return Ok(RefreshResult::Updated);
            }
            ModelListObservation::Known { .. } => return Err(IntelligenceError::ScopeMismatch),
            ModelListObservation::Unknown => RefreshResult::Unknown,
            ModelListObservation::Failed => RefreshResult::Failed,
        };
        let failures = self.refresh_failures.entry(provider.clone()).or_default();
        *failures = failures.saturating_add(1);
        self.refreshed_at.remove(provider);
        Ok(result)
    }

    /// Refresh one capability slot. An unsuccessful attempt keeps history
    /// and leaves the slot stale until a current, newly observed result.
    pub fn refresh_capability<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        refresh: CapabilityRefresh<'_>,
        now: &ModelRoutingDateTimeV1,
        producer: impl FnOnce() -> Result<Option<CapabilityEvidence>, ()>,
    ) -> Result<RefreshResult, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        let key = (refresh.subject.clone(), refresh.capability.clone());
        let ttl = if refresh.independent_benchmark {
            self.freshness.benchmark_seconds
        } else {
            self.freshness.capability_seconds
        };
        let confidence = if refresh.independent_benchmark {
            crate::EvidenceConfidence::IndependentVerified
        } else {
            crate::EvidenceConfidence::OfficialVerified
        };
        let current = |registry: &Registry,
                       receipt: Option<&CapabilityEvidence>|
         -> Result<bool, ResolveError> {
            let resolved =
                registry.resolve_capability(refresh.subject, refresh.capability, now, now)?;
            Ok(
                matches!(resolved.outcome, CapabilityOutcome::Established { evidence, .. }
                if (receipt.is_none_or(|receipt| evidence.contains(&receipt)))
                    && evidence.iter().any(|e| e.observation.confidence == confidence)
                    && evidence.iter().all(|e| confidence_rank(e.observation.confidence).is_some())
                    && fresh(&evidence[0].observation.observed_at, now, ttl)),
            )
        };
        let resolve_error =
            |e| IntelligenceError::Routing(ManagedRouteError::Route(crate::RouteError::Resolve(e)));
        if refresh.trigger == RefreshTrigger::Ttl
            && !self.capability_refresh_failures.contains(&key)
            && current(self.registry(), None).map_err(resolve_error)?
        {
            return Ok(RefreshResult::Cached);
        }
        let started = Instant::now();
        let produced = producer();
        self.metrics.routing_seconds += started.elapsed().as_secs_f64();
        let was_failed = !self.capability_refresh_failures.insert(key.clone());
        match produced {
            Ok(Some(evidence)) => {
                if &evidence.subject != refresh.subject
                    || &evidence.capability != refresh.capability
                    || evidence.observation.source_ref.is_none()
                    || !fresh(&evidence.observation.observed_at, now, ttl)
                {
                    return Err(IntelligenceError::InvalidEvidence);
                }
                let history = self
                    .registry()
                    .capability_evidence(refresh.subject, refresh.capability.as_str())
                    .unwrap_or_default();
                let mut repeated_instant = false;
                // Check resolver comparability before publishing to State.
                for prior in history {
                    let order = compare_instants(
                        &prior.observation.observed_at,
                        &evidence.observation.observed_at,
                    )
                    .map_err(|e| resolve_error(e.into()))?;
                    repeated_instant |=
                        order == Ordering::Equal && prior.observation.source_ref.is_some();
                }
                let duplicate = history.contains(&evidence);
                if !duplicate {
                    self.registry
                        .record_capability(port, scope, evidence.clone())
                        .map_err(IntelligenceError::Registry)?;
                }
                if evidence.observation.confidence == confidence
                    && current(self.registry(), Some(&evidence)).map_err(resolve_error)?
                    && !(was_failed && repeated_instant)
                {
                    self.capability_refresh_failures.remove(&key);
                    Ok(if duplicate {
                        RefreshResult::Cached
                    } else {
                        RefreshResult::Updated
                    })
                } else {
                    Ok(RefreshResult::Unknown)
                }
            }
            Ok(None) => Ok(RefreshResult::Unknown),
            Err(()) => Ok(RefreshResult::Failed),
        }
    }

    /// Runtime report input comes from the merged adapter contract. Probe
    /// installation/flags remain distinct from the live candidate gates.
    pub fn refresh_runtime<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        ids: (&ProviderId, &RuntimeId),
        report: &RuntimeCapabilities,
        observation: Observation,
        now: &ModelRoutingDateTimeV1,
    ) -> Result<Vec<EventPersistReceiptV1>, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        if matches!(report, RuntimeCapabilities::Unknown) {
            return Ok(Vec::new());
        }
        let source = observation
            .source_ref
            .ok_or(IntelligenceError::InvalidEvidence)?;
        if !fresh(
            &observation.observed_at,
            now,
            self.freshness.runtime_seconds,
        ) {
            return Err(IntelligenceError::InvalidEvidence);
        }
        let mut recovered = Vec::new();
        if !self.capability_refresh_failures.is_empty() {
            let subject = CapabilitySubject::Runtime {
                provider_id: ids.0.clone(),
                runtime_id: ids.1.clone(),
            };
            for (name, value) in probe_entries(report) {
                let key = (
                    subject.clone(),
                    CapabilityId::try_new(name).expect("non-empty"),
                );
                if !matches!(value, CapabilityValue::Boolean(_))
                    || !self.capability_refresh_failures.contains(&key)
                {
                    continue;
                }
                let Ok(previous) = self.registry().resolve_capability(&key.0, &key.1, now, now)
                else {
                    continue;
                };
                // The report contributes one eligible known observation per flag.
                // It becomes canonical if it is first or strictly newer.
                let becomes_canonical = match previous.outcome {
                    CapabilityOutcome::Established { evidence, .. }
                    | CapabilityOutcome::Unknown { evidence }
                    | CapabilityOutcome::Conflicted { evidence } => {
                        compare_instants(
                            &observation.observed_at,
                            &evidence[0].observation.observed_at,
                        ) == Ok(Ordering::Greater)
                    }
                    CapabilityOutcome::NoUsableEvidence => true,
                };
                if becomes_canonical {
                    recovered.push(key);
                }
            }
        }
        let receipt = self
            .registry
            .publish_runtime_probe(port, scope, ids, report, observation.observed_at, source)
            .map_err(IntelligenceError::Registry)?;
        if !receipt.replayed {
            for key in recovered {
                self.capability_refresh_failures.remove(&key);
            }
        }
        Ok(receipt.events)
    }

    pub fn record_feedback<P: RoutingStatePort>(
        &self,
        port: &mut P,
        scope: &EventScope,
        observation: &ModelObservation,
        now: &ModelRoutingDateTimeV1,
    ) -> Result<PublicationReceipt, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        if self
            .registry()
            .association(
                observation.provider_id(),
                observation.model_id(),
                observation.runtime_id(),
            )
            .is_none()
        {
            return Err(IntelligenceError::Calibration(
                CalibrationError::IdentityMismatch,
            ));
        }
        record_feedback(port, &scope.project_id, observation, now)
            .map_err(IntelligenceError::Calibration)
    }

    pub fn calibration<P: RoutingStatePort>(
        &self,
        port: &P,
        candidate: &RegistryCandidateIdentity,
        class: RoutingTaskClass,
        difficulty: DifficultyHint,
        now: &ModelRoutingDateTimeV1,
    ) -> Result<Calibration, IntelligenceError<P::Error>> {
        let observations = load_feedback(port.reader(), self.registry.project_id())
            .map_err(IntelligenceError::Calibration)?;
        Ok(Calibration::summarize(
            &observations,
            candidate,
            class,
            difficulty,
            now,
        ))
    }

    /// Only the owner's reviewed calibration policy can promote from a trial.
    /// The registry still rechecks the verified path and legal lifecycle edge.
    pub fn promote_calibrated<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        candidate: &RegistryCandidateIdentity,
        policy: CalibrationPromotion,
        observation: Observation,
        now: &ModelRoutingDateTimeV1,
    ) -> Result<EventPersistReceiptV1, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        let CalibrationPromotion {
            task_class,
            difficulty,
            minimum_samples,
            minimum_first_pass_rate,
        } = policy;
        if minimum_samples < 4
            || !(0.0..=1.0).contains(&minimum_first_pass_rate)
            || observation.confidence != crate::EvidenceConfidence::LocalEmpirical
            || observation.source_ref.is_none()
            || super::refresh::age(&observation.observed_at, now).is_none()
            || self
                .registry()
                .model(
                    candidate.provider_id().as_str(),
                    candidate.model_id().as_str(),
                )
                .and_then(|m| m.verified_path())
                .is_none_or(|path| &path.runtime_id != candidate.runtime_id())
        {
            return Err(IntelligenceError::InvalidEvidence);
        }
        let aggregate = self.calibration(port, candidate, task_class, difficulty, now)?;
        if aggregate.quality_samples() < u64::from(minimum_samples)
            || aggregate
                .rejection_rate()
                .is_none_or(|p| 1.0 - p < minimum_first_pass_rate)
        {
            return Err(IntelligenceError::InsufficientCalibration);
        }
        self.registry
            .try_transition(
                port,
                scope,
                candidate.provider_id(),
                candidate.model_id(),
                LifecycleTransition {
                    target: LifecycleState::Routable,
                    evidence: LifecycleEvidence::RoutablePromotion(
                        RoutablePromotionEvidence::LocalCalibration {
                            sufficient_acceptable_observations: true,
                        },
                    ),
                    observation,
                },
            )
            .map_err(IntelligenceError::Registry)
    }

    /// Registry mutations for sourced assessment, explicit lifecycle
    /// transitions and operator configuration remain on the existing port.
    pub fn registry_owner(&mut self) -> &mut PersistentRegistry {
        &mut self.registry
    }

    fn evaluate<P: RoutingStatePort>(
        &self,
        port: &P,
        request: &RoutingRequest,
        context: &LiveRouteContext<'_>,
    ) -> Result<crate::router::managed::Evaluation, IntelligenceError<P::Error>> {
        self.check_scope(context.project_id)?;
        let hold = durable_safety_hold(
            port.reader(),
            context.project_id,
            request.core().request_id(),
        )
        .map_err(IntelligenceError::Persistence)?;
        let feedback = load_feedback(port.reader(), self.registry.project_id())
            .map_err(IntelligenceError::Calibration)?;
        evaluate(
            request,
            context,
            LiveRegistry {
                registry: self.registry(),
                recorded_hold: hold,
                freshness: self.freshness,
                refresh_failures: &self.refresh_failures,
                capability_refresh_failures: &self.capability_refresh_failures,
                refreshed_at: &self.refreshed_at,
            },
            &feedback,
        )
        .map_err(IntelligenceError::Routing)
    }

    pub fn list_candidates<P: RoutingStatePort>(
        &self,
        port: &P,
        request: &RoutingRequest,
        context: &LiveRouteContext<'_>,
    ) -> Result<CandidateQuery, IntelligenceError<P::Error>> {
        Ok(self.evaluate(port, request, context)?.query())
    }

    /// Build one immutable proposal. Retain this object for a retry after an
    /// uncertain publication. Core independently admits every actual dispatch.
    pub fn plan<P: RoutingStatePort>(
        &mut self,
        port: &P,
        request: &RoutingRequest,
        context: &LiveRouteContext<'_>,
        decision_id: String,
        fallback_from: Option<String>,
    ) -> Result<RoutingPlan, IntelligenceError<P::Error>> {
        self.check_scope(context.project_id)?;
        if let Some(previous_id) = fallback_from.as_deref() {
            let previous = load_decision(port.reader(), self.registry.project_id(), previous_id)
                .map_err(|e| match e {
                    RoutingPersistError::State(e) => {
                        IntelligenceError::Persistence(RoutingPersistError::State(e))
                    }
                    RoutingPersistError::Decode(e) => {
                        IntelligenceError::Persistence(RoutingPersistError::Decode(e))
                    }
                    _ => IntelligenceError::InvalidFallback,
                })?;
            if previous_id == decision_id
                || previous.is_none_or(|p| {
                    p.request_id() != request.core().request_id()
                        || p.task_id() != request.core().task_id()
                        || p.selected_provider() != context.previous_provider
                        || super::refresh::age(p.occurred_at(), context.now).is_none()
                        || safety_hold_reason(&p).is_some()
                })
            {
                return Err(IntelligenceError::InvalidFallback);
            }
        }
        let started = Instant::now();
        let evaluation = self.evaluate(port, request, context)?;
        let routed = evaluation
            .decision(request, context, decision_id, fallback_from)
            .map_err(IntelligenceError::Routing)?;
        let candidates = evaluation.query();
        let selected = candidates.candidates.iter().find(|c| {
            routed.decision.selected_provider() == Some(c.identity.provider_id().as_str())
                && routed.decision.selected_model() == Some(c.identity.model_id().as_str())
                && routed.decision.selected_runtime() == Some(c.identity.runtime_id().as_str())
        });
        self.metrics.routing_seconds += started.elapsed().as_secs_f64();
        Ok(RoutingPlan {
            project: self.registry.project_id().into(),
            request: request.clone(),
            selected_tier: selected.and_then(|c| c.tier),
            routed,
        })
    }

    pub fn publish<P: RoutingStatePort>(
        &mut self,
        port: &mut P,
        scope: &EventScope,
        plan: &RoutingPlan,
    ) -> Result<PublicationReceipt, IntelligenceError<P::Error>> {
        self.check_scope(&scope.project_id)?;
        self.check_scope(&plan.project)?;
        let decision = &plan.routed.decision;
        // The admitted composition holds the exclusive State writer across this
        // recheck and publication. Exact retries still go through State's
        // replay validation, which also verifies event contents and scope.
        if safety_hold_reason(decision).is_none()
            && durable_safety_hold(port.reader(), &scope.project_id, decision.request_id())
                .map_err(IntelligenceError::Persistence)?
                .is_some()
            && !port
                .reader()
                .find_decision_record(
                    &scope.project_id,
                    DecisionRecordKind::RoutingDecision,
                    decision.decision_id(),
                )
                .map_err(|e| IntelligenceError::Persistence(RoutingPersistError::State(e)))?
                .is_some_and(|record| {
                    record.record_json() == crate::wire::encode_routing_decision(decision)
                })
        {
            return Err(IntelligenceError::DurableSafetyHold);
        }
        persist_request(port, scope, &plan.request).map_err(IntelligenceError::Persistence)?;
        let receipt = persist_managed_decision(port, scope, &plan.routed.decision)
            .map_err(IntelligenceError::Persistence)?;
        if !receipt.replayed {
            self.metrics.decisions += 1;
            if task_class_floor(plan.request.core().task_class()) == RoutingQualityFloor::Economy
                && plan.routed.decision.outcome() == RoutingDecisionOutcome::Selected
            {
                self.metrics.economy_selections += 1;
                if plan
                    .selected_tier
                    .is_some_and(|tier| tier != RoutingQualityFloor::Economy)
                {
                    self.metrics.economy_escalations += 1;
                }
            }
        }
        Ok(receipt)
    }

    pub fn metrics(
        &self,
        spend: Option<SpendTotals>,
        now: &ModelRoutingDateTimeV1,
        cutoff: &ModelRoutingDateTimeV1,
    ) -> Result<MetricsReport, ResolveError> {
        let mut slots = 0;
        let mut unknown = 0;
        for (subject, cap) in self.registry().capability_slots() {
            slots += 1;
            let resolution = self
                .registry()
                .resolve_capability(subject, cap, now, cutoff)?;
            let ttl = if matches!(subject, CapabilitySubject::Runtime { .. })
                && cap.as_str().starts_with(RUNTIME_PROBE_PREFIX)
            {
                self.freshness.runtime_seconds
            } else {
                self.freshness.capability_seconds
            };
            if resolution.freshness != Some(Freshness::Fresh)
                || !matches!(resolution.outcome, CapabilityOutcome::Established { evidence, .. }
                    if fresh(&evidence[0].observation.observed_at, now, ttl))
                || self
                    .capability_refresh_failures
                    .contains(&(subject.clone(), cap.clone()))
            {
                unknown += 1;
            }
        }
        Ok(self.metrics.report(spend, slots, unknown))
    }
}

#[derive(Debug)]
pub struct RoutingPlan {
    project: String,
    request: RoutingRequest,
    routed: RoutedDecision,
    selected_tier: Option<RoutingQualityFloor>,
}

impl RoutingPlan {
    pub fn routed(&self) -> &RoutedDecision {
        &self.routed
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalibrationPromotion {
    pub task_class: RoutingTaskClass,
    pub difficulty: DifficultyHint,
    pub minimum_samples: u32,
    pub minimum_first_pass_rate: f64,
}

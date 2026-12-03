//! Public Wave 5 selection over the shared registry and hard filters.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use receipts_runtime_adapters::RuntimeAuthStatus;

use super::*;
use crate::cost_estimator::{CostEstimate, CostPlan, amount, estimate};
use crate::intelligence::calibration::Calibration;
use crate::intelligence::refresh::{FreshnessPolicy, age, fresh};
use crate::persistence::{SAFETY_BLOCKED, SAFETY_PENDING, sha256_hex};
use crate::policy_eligibility::{
    PolicyEvidenceLabel, PolicyStatus, ProviderPolicyEligibility, TechnicalStatus, compare_instants,
};
use crate::registry::Observation;
use crate::wire::{encode_provider_policy_eligibility, encode_routing_request};
use crate::{
    AvailabilitySignalSource, AvailabilityState, AvailabilityStateNonTemporalCore, DifficultyHint,
    EvidenceSourceRef, EvidenceSourceRefType, ModelObservation, RoutingPriority,
    enumerate_registry_candidates,
};

/// Current, redacted observation of the exact credential path.
#[derive(Debug, Clone)]
pub struct AuthObservation {
    pub provider_id: String,
    pub runtime_id: String,
    pub credential_mode: String,
    pub connection_id: String,
    pub status: RuntimeAuthStatus,
    pub observation: Observation,
}

#[derive(Debug, Clone)]
pub struct RejectionPrior {
    pub task_class: RoutingTaskClass,
    pub difficulty: DifficultyHint,
    pub probability: f64,
    pub observation: Observation,
}

/// Inputs supplied by the trusted composition for one project and one
/// registry triple. Installation and CLI flags never synthesize these facts.
#[derive(Debug, Clone)]
pub struct LiveCandidateEvidence {
    pub connection_id: String,
    pub credential_mode: String,
    pub authorized: bool,
    pub auth: Option<AuthObservation>,
    pub policy: Option<ProviderPolicyEligibility>,
    pub availability: Option<AvailabilityState>,
    pub quote: Option<CostPlan>,
    pub prior: Option<RejectionPrior>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Budget {
    Unavailable,
    Uncapped,
    Remaining(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyStatus {
    Permitted,
    Pending,
    PolicyBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankingPolicy {
    pub max_repairs: u8,
    pub minimum_quality_samples: u32,
    pub cost_closeness_fraction: f64,
}

impl Default for RankingPolicy {
    fn default() -> Self {
        Self {
            max_repairs: 3,
            minimum_quality_samples: 10,
            cost_closeness_fraction: 0.05,
        }
    }
}

#[derive(Debug, Default)]
pub struct Preferences {
    pub prefer_model: Option<(String, String)>,
    pub prefer_provider: Option<String>,
    pub never_use_models: BTreeSet<(String, String)>,
}

/// A choice admitted by the composition from a user-facing request. The
/// request digest binds all constraints. Confirming a choice grants no gates.
#[derive(Debug)]
pub struct UserChoice {
    pub project_id: String,
    pub execution_context: String,
    pub connection_id: String,
    pub request_sha256: String,
    pub candidate: RegistryCandidateIdentity,
    pub source: EvidenceSourceRef,
}

pub struct LiveRouteContext<'a> {
    pub project_id: &'a str,
    pub inputs: &'a BTreeMap<RegistryCandidateIdentity, LiveCandidateEvidence>,
    pub execution_context: &'a str,
    pub now: &'a ModelRoutingDateTimeV1,
    pub freshness_cutoff: &'a ModelRoutingDateTimeV1,
    pub mode: RoutingDecisionMode,
    pub wait_budget_seconds: u64,
    pub budget: Budget,
    pub safety: SafetyStatus,
    pub ranking: RankingPolicy,
    pub preferences: &'a Preferences,
    pub difficulty: DifficultyHint,
    pub user_choice: Option<&'a UserChoice>,
    /// Composition authorization for an audited trial under the current finite
    /// budget. The verified runtime path and every ordinary gate still apply.
    pub audited_trial: Option<&'a RegistryCandidateIdentity>,
    /// Previous provider on a proposed failover or replan, if any.
    pub previous_provider: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedRouteError {
    InvalidRankingPolicy,
    InvalidUserChoice,
    Route(RouteError),
}

impl From<RouteError> for ManagedRouteError {
    fn from(value: RouteError) -> Self {
        Self::Route(value)
    }
}

/// Exact axes remain available even when several gates fail together.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub identity: RegistryCandidateIdentity,
    pub reasons: Vec<String>,
    pub auth: RuntimeAuthStatus,
    pub policy: PolicyStatus,
    pub availability: AvailabilityStateKind,
    pub authorized: bool,
    pub tier: Option<RoutingQualityFloor>,
    pub model_list_age_seconds: Option<u64>,
    pub stale: bool,
    pub calibration: Calibration,
    pub rejection_probability: Option<f64>,
    pub cost: CostEstimate,
    pub cost_class: EstimatedCostClass,
    pub latency_seconds: Option<f64>,
}

impl Candidate {
    pub fn eligible(&self) -> bool {
        self.reasons.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossProviderStatus {
    NotRequested,
    Available,
    UnavailableNoSecondEligibleRuntime,
}

impl CrossProviderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "NOT_REQUESTED",
            Self::Available => "AVAILABLE",
            Self::UnavailableNoSecondEligibleRuntime => "UNAVAILABLE_NO_SECOND_ELIGIBLE_RUNTIME",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateQuery {
    /// Eligible candidates in rank order, then refused candidates in registry order.
    pub candidates: Vec<Candidate>,
    pub cross_provider: CrossProviderStatus,
}

struct Ranked {
    assessed: Assessed,
    candidate: Candidate,
    evidence: Vec<CapabilityEvidenceNonTemporalCore>,
    preferred_model: bool,
    preferred_provider: bool,
    pending_trial: bool,
    awaiting_calibration: bool,
    freshness_unconfirmed: bool,
}

fn policy_ref(policy: &ProviderPolicyEligibility) -> EvidenceSourceRef {
    let digest = sha256_hex(encode_provider_policy_eligibility(policy).as_bytes());
    // The trusted producer retains the policy evidence. The immutable
    // decision carries its exact content identity, never credential material.
    EvidenceSourceRef::try_new(
        EvidenceSourceRefType::ArtifactId,
        format!("provider-policy-sha256:{digest}"),
        Some(format!("sha256:{digest}")),
        None,
    )
    .expect("digest reference is nonempty")
}

fn mark(
    name: &str,
    observation: &Observation,
    samples: Option<u64>,
) -> CapabilityEvidenceNonTemporalCore {
    CapabilityEvidenceNonTemporalCore::new(
        observation.observed_at.clone(),
        name.to_owned(),
        observation.confidence,
        observation.source_ref.clone(),
        samples.map(Some),
    )
}

fn is_sourced(observation: &Observation) -> bool {
    observation.source_ref.is_some() && confidence_rank(observation.confidence).is_some()
}

fn unavailable(
    identity: &RegistryCandidateIdentity,
    now: &ModelRoutingDateTimeV1,
) -> AvailabilityState {
    AvailabilityState::new(
        AvailabilityStateNonTemporalCore::try_new(
            identity.provider_id().as_str().into(),
            Some(identity.model_id().as_str().into()),
            Some(identity.runtime_id().as_str().into()),
            AvailabilityStateKind::Unknown,
            None,
            Some(AvailabilitySignalSource::Unknown),
            None,
        )
        .expect("registry identities are nonempty"),
        now.clone(),
    )
}

fn unknown_policy(
    identity: &RegistryCandidateIdentity,
    now: &ModelRoutingDateTimeV1,
) -> ProviderPolicyEligibility {
    ProviderPolicyEligibility::try_new(
        identity.provider_id().as_str().into(),
        identity.runtime_id().as_str().into(),
        "UNKNOWN".into(),
        TechnicalStatus::Unknown,
        PolicyStatus::Unknown,
        None,
        now.clone(),
        None,
        PolicyEvidenceLabel::Unverified,
        None,
        None,
        None,
        None,
    )
    .expect("registry identities are nonempty")
}

fn applicable_auth<'a>(
    identity: &RegistryCandidateIdentity,
    input: &'a LiveCandidateEvidence,
    now: &ModelRoutingDateTimeV1,
    freshness: FreshnessPolicy,
) -> Option<&'a AuthObservation> {
    input.auth.as_ref().filter(|auth| {
        !input.connection_id.trim().is_empty()
            && !input.credential_mode.trim().is_empty()
            && auth.connection_id == input.connection_id
            && auth.credential_mode == input.credential_mode
            && auth.provider_id == identity.provider_id().as_str()
            && auth.runtime_id == identity.runtime_id().as_str()
            && is_sourced(&auth.observation)
            && fresh(&auth.observation.observed_at, now, freshness.auth_seconds)
    })
}

fn policy_current(
    policy: &ProviderPolicyEligibility,
    now: &ModelRoutingDateTimeV1,
    ttl: u64,
) -> bool {
    fresh(policy.verified_at(), now, ttl)
        && matches!(
            policy.evidence_label(),
            PolicyEvidenceLabel::VerifiedCurrentSelfFetched
                | PolicyEvidenceLabel::ReviewerSuppliedCurrentPrimarySource
        )
        && (policy
            .evidence_source()
            .is_some_and(|s| !s.trim().is_empty())
            || policy
                .source_claim_id()
                .flatten()
                .is_some_and(|s| !s.trim().is_empty()))
        && policy
            .reverification_deadline()
            .flatten()
            .is_none_or(|deadline| compare_instants(now, deadline) == Ok(Ordering::Less))
}

fn minimum_cap(request: &RoutingRequest, budget: Budget) -> Result<Option<f64>, &'static str> {
    let remaining = match budget {
        Budget::Unavailable => return Err("BUDGET:UNAVAILABLE"),
        Budget::Uncapped => None,
        Budget::Remaining(value) => Some(value),
    };
    let ceiling = request
        .core()
        .constraints()
        .and_then(|c| c.max_cost())
        .flatten();
    let mut caps = [remaining, ceiling].into_iter().flatten();
    caps.try_fold(None::<f64>, |cap, value| {
        if !amount(value) {
            Err("BUDGET:INVALID")
        } else if value == 0.0 {
            Err("BUDGET:EXHAUSTED")
        } else {
            Ok(Some(cap.map_or(value, |c| c.min(value))))
        }
    })
}

fn prefer_lower_known(left: Option<f64>, right: Option<f64>) -> Ordering {
    match (left, right) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_rank(w: &Ranked, o: &Ranked, request: &RoutingRequest) -> (Ordering, &'static str) {
    let core = request.core();
    let weight = |p: RoutingPriority| match p {
        RoutingPriority::Highest => 4,
        RoutingPriority::High => 3,
        RoutingPriority::Secondary => 2,
        RoutingPriority::Low => 1,
    };
    let (quality_default, cost_default) =
        if core.task_class() == RoutingTaskClass::SecurityCriticalCode {
            (RoutingPriority::Highest, RoutingPriority::Low)
        } else {
            (RoutingPriority::Secondary, RoutingPriority::High)
        };
    let quality_first = weight(core.quality_priority().unwrap_or(quality_default))
        > weight(core.cost_priority().unwrap_or(cost_default));
    let tier = |r: &Ranked| r.candidate.tier.map_or(0, floor_rank);
    let quality = (
        tier(o).cmp(&tier(w)).then_with(|| {
            prefer_lower_known(
                w.candidate.rejection_probability,
                o.candidate.rejection_probability,
            )
        }),
        "QUALITY_PRIORITY",
    );
    let price = (
        prefer_lower_known(w.candidate.cost.expected, o.candidate.cost.expected),
        "EXPECTED_COST_TO_ACCEPTED_RESULT",
    );
    let proxy = (
        if w.candidate.cost.expected.is_none()
            && o.candidate.cost.expected.is_none()
            && !quality_first
        {
            tier(w).cmp(&tier(o))
        } else {
            Ordering::Equal
        },
        "COST_TIER_PROXY",
    );
    let latency = (
        if request.deadline().flatten().is_some() {
            prefer_lower_known(w.candidate.latency_seconds, o.candidate.latency_seconds)
        } else {
            Ordering::Equal
        },
        "DEADLINE_LATENCY",
    );
    let factors = [
        (o.preferred_model.cmp(&w.preferred_model), "PREFERRED_MODEL"),
        (
            o.preferred_provider.cmp(&w.preferred_provider),
            "PREFERRED_PROVIDER",
        ),
        (
            o.assessed.available.cmp(&w.assessed.available),
            "AVAILABILITY",
        ),
        (
            w.candidate.stale.cmp(&o.candidate.stale),
            "EVIDENCE_FRESHNESS",
        ),
        latency,
        if quality_first { quality } else { price },
        if quality_first { price } else { proxy },
        (
            o.assessed.preferred.cmp(&w.assessed.preferred),
            "PREFERRED_CAPABILITIES",
        ),
        (
            o.assessed
                .tier
                .as_ref()
                .map(|t| t.confidence_rank)
                .cmp(&w.assessed.tier.as_ref().map(|t| t.confidence_rank)),
            "EVIDENCE_CONFIDENCE",
        ),
    ];
    factors
        .into_iter()
        .find(|(ord, _)| *ord != Ordering::Equal)
        .unwrap_or((Ordering::Equal, "CANONICAL_IDENTITY_TIEBREAK"))
}

pub(crate) struct Evaluation {
    floor: RoutingQualityFloor,
    ranked: Vec<Ranked>,
    cross_provider: CrossProviderStatus,
    global_block: Option<&'static str>,
}

pub(crate) struct LiveRegistry<'a> {
    pub registry: &'a Registry,
    pub recorded_hold: Option<&'static str>,
    pub freshness: FreshnessPolicy,
    pub capability_refresh_failures: &'a BTreeSet<(CapabilitySubject, CapabilityId)>,
    pub refresh_failures: &'a BTreeMap<crate::registry::ProviderId, u32>,
    pub refreshed_at: &'a BTreeMap<crate::registry::ProviderId, ModelRoutingDateTimeV1>,
}

pub(crate) fn evaluate(
    request: &RoutingRequest,
    context: &LiveRouteContext<'_>,
    live: LiveRegistry<'_>,
    observations: &[ModelObservation],
) -> Result<Evaluation, ManagedRouteError> {
    let LiveRegistry {
        registry,
        recorded_hold,
        freshness,
        refresh_failures,
        capability_refresh_failures,
        refreshed_at,
    } = live;
    let ranking = context.ranking;
    if ranking.max_repairs > 32
        || ranking.minimum_quality_samples < 4
        || !(0.0..=1.0).contains(&ranking.cost_closeness_fraction)
    {
        return Err(ManagedRouteError::InvalidRankingPolicy);
    }
    if compare_instants(context.freshness_cutoff, context.now).map_err(RouteError::Time)?
        == Ordering::Greater
    {
        return Err(RouteError::Resolve(ResolveError::CutoffAfterNow).into());
    }
    let request_sha256 = sha256_hex(encode_routing_request(request).as_bytes());
    if let Some(choice) = context.user_choice
        && (choice.request_sha256 != request_sha256
            || choice.project_id != context.project_id
            || choice.execution_context != context.execution_context
            || !context.inputs.get(&choice.candidate).is_some_and(|input| {
                !choice.connection_id.trim().is_empty()
                    && input.connection_id == choice.connection_id
            }))
    {
        return Err(ManagedRouteError::InvalidUserChoice);
    }
    let core = request.core();
    let now = context.now;
    let identities = enumerate_registry_candidates(registry);
    let missing_availability: Vec<_> = identities.iter().map(|id| unavailable(id, now)).collect();
    let missing_policy: Vec<_> = identities
        .iter()
        .map(|id| unknown_policy(id, now))
        .collect();
    let bundles: Vec<_> = identities
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let input = context.inputs.get(id);
            let a = input
                .and_then(|v| v.availability.as_ref())
                .unwrap_or(&missing_availability[i]);
            let p = input
                .and_then(|v| v.policy.as_ref())
                .unwrap_or(&missing_policy[i]);
            let deadline = p
                .reverification_deadline()
                .flatten()
                .map(|d| compare_instants(now, d) != Ok(Ordering::Less));
            BoundedPreScoreCandidateEvidence::new(id.clone(), a, p, deadline)
        })
        .collect();
    let ctx = RouteContext {
        registry,
        evidence: &bundles,
        requested_execution_context: Some(context.execution_context),
        now,
        freshness_cutoff: context.freshness_cutoff,
        mode: context.mode,
        wait_budget_seconds: context.wait_budget_seconds,
    };
    let cap = minimum_cap(request, context.budget);
    let mut global_block = match (context.safety, recorded_hold) {
        (SafetyStatus::PolicyBlocked, _) | (_, Some(SAFETY_BLOCKED)) => Some(SAFETY_BLOCKED),
        (SafetyStatus::Pending, _) | (_, Some(SAFETY_PENDING)) => Some(SAFETY_PENDING),
        (SafetyStatus::Permitted, hold) => hold.or_else(|| cap.err()),
    };
    let (floor, assessed) = assess(request, &ctx, false)?;
    let mut ranked = Vec::with_capacity(assessed.len());
    for (mut a, bundle) in assessed.into_iter().zip(&bundles) {
        let id = &a.candidate;
        let provider = id.provider_id().as_str();
        let model = id.model_id().as_str();
        let input = context.inputs.get(id);
        let mut reasons = std::mem::take(&mut a.reasons);
        let mut evidence: Vec<_> = a
            .tier
            .iter()
            .flat_map(|tier| &tier.evidence)
            .map(evidence_core)
            .collect();
        let authorized = input.is_some_and(|v| v.authorized);
        if !authorized {
            reasons.push("AUTH:PATH_NOT_AUTHORIZED".into());
        }
        let auth = input.and_then(|v| applicable_auth(id, v, now, freshness));
        let auth_state = auth.map_or(RuntimeAuthStatus::Unknown, |o| o.status);
        if let Some(auth) = auth {
            evidence.push(
                mark("routing.live_auth", &auth.observation, None)
                    .with_value(serde_json::json!(auth_state.as_str())),
            );
        }
        if auth_state != RuntimeAuthStatus::Connected {
            reasons.push(format!("AUTH:{}", auth_state.as_str()));
        }
        let policy = bundle.policy();
        let policy_bound = input.is_some_and(|v| {
            v.policy.is_some()
                && !v.credential_mode.trim().is_empty()
                && policy.credential_mode() == v.credential_mode
                && policy.provider_id() == provider
                && policy.runtime_id() == id.runtime_id().as_str()
        });
        let mut policy_state = PolicyStatus::Unknown;
        if policy_bound {
            let reason = match policy.policy_status() {
                PolicyStatus::VerifiedDisallowed => {
                    policy_state = PolicyStatus::VerifiedDisallowed;
                    Some("PROVIDER_POLICY_DISALLOWED")
                }
                PolicyStatus::VerifiedAllowed
                    if policy_current(policy, now, freshness.policy_seconds) =>
                {
                    policy_state = PolicyStatus::VerifiedAllowed;
                    None
                }
                PolicyStatus::VerifiedAllowed
                | PolicyStatus::NeedsReview
                | PolicyStatus::Unknown => Some("PROVIDER_POLICY_UNKNOWN"),
            };
            if let Some(reason) = reason {
                reasons.push(reason.into());
            }
            evidence.push(
                CapabilityEvidenceNonTemporalCore::new(
                    policy.verified_at().clone(),
                    "routing.provider_policy".into(),
                    if policy_state == PolicyStatus::VerifiedAllowed {
                        EvidenceConfidence::OfficialVerified
                    } else {
                        EvidenceConfidence::Unverified
                    },
                    Some(policy_ref(policy)),
                    None,
                )
                .with_value(serde_json::json!(policy_state.as_str())),
            );
        } else {
            reasons.push(if input.is_some_and(|v| v.policy.is_some()) {
                "PROVIDER_POLICY:CREDENTIAL_OR_IDENTITY_MISMATCH".into()
            } else {
                "PROVIDER_POLICY_UNKNOWN".into()
            });
        }

        let avail = bundle.availability();
        let state = avail.core();
        let availability_bound = state.provider_id() == provider
            && state.model_id() == Some(model)
            && state.runtime_id() == Some(id.runtime_id().as_str());
        let hold = availability_bound
            && matches!(
                state.state(),
                AvailabilityStateKind::SafetyCheckPending | AvailabilityStateKind::PolicyBlocked
            );
        if hold && global_block != Some(SAFETY_BLOCKED) {
            global_block = Some(match state.state() {
                AvailabilityStateKind::PolicyBlocked => SAFETY_BLOCKED,
                _ => SAFETY_PENDING,
            });
        }
        let age_available = age(avail.observed_at(), now);
        let availability_current = availability_bound
            && age_available.is_some_and(|a| a < freshness.availability_seconds)
            && state
                .signal_source()
                .is_some_and(|s| s != AvailabilitySignalSource::Unknown);
        let mut availability = state.state();
        if !hold && !availability_current {
            reasons.push("AVAILABILITY:UNKNOWN_OR_STALE".into());
            availability = AvailabilityStateKind::Unknown;
        }
        // Floor elapsed seconds, so the remaining whole-second wait rounds up.
        a.waitable_after = if availability_current
            && matches!(
                availability,
                AvailabilityStateKind::RateLimited | AvailabilityStateKind::SessionExhausted
            ) {
            state
                .retry_after_seconds()
                .flatten()
                .zip(age_available)
                .and_then(|(retry, elapsed)| retry.checked_sub(elapsed))
                .filter(|remaining| *remaining > 0)
        } else {
            None
        };
        if availability == AvailabilityStateKind::Available
            && refresh_failures
                .get(provider)
                .is_some_and(|n| *n >= freshness.degrade_after_failures.max(1))
        {
            availability = AvailabilityStateKind::Degraded;
        }
        a.available = availability == AvailabilityStateKind::Available;
        let list = registry.model_list(provider);
        let model_list_age_seconds = list.and_then(|l| age(&l.observation.observed_at, now));
        if let Some(list) = list {
            if model_list_age_seconds.is_some() && list.models.binary_search(id.model_id()).is_err()
            {
                reasons.push("DISCOVERY:MODEL_NOT_LISTED".into());
            }
            evidence.push(mark("routing.model_list", &list.observation, None));
        }

        let pair = CapabilitySubject::ModelRuntimePair {
            provider_id: id.provider_id().clone(),
            model_id: id.model_id().clone(),
            runtime_id: id.runtime_id().clone(),
        };
        let mut stale = a.tier.as_ref().is_none_or(|tier| {
            !tier.fresh || tier.age_seconds as u64 >= freshness.capability_seconds
        }) || model_list_age_seconds
            .is_none_or(|a| a >= freshness.model_list_seconds)
            || refresh_failures.get(provider).is_some_and(|n| *n > 0);
        if let Some(tier) = &a.tier {
            let model_subject = CapabilitySubject::Model {
                provider_id: id.provider_id().clone(),
                model_id: id.model_id().clone(),
            };
            stale |= capability_refresh_failures
                .contains(&(model_subject, quality_tier_capability(tier.tier)));
        }
        let requirements = core.required_capabilities().iter().map(|name| (name, true));
        let preferences = core
            .preferred_capabilities()
            .unwrap_or_default()
            .iter()
            .map(|name| (name, false));
        for (name, required) in requirements.chain(preferences) {
            let Ok(capability) = CapabilityId::try_new(name.clone()) else {
                continue; // Empty optional preference.
            };
            let resolution = registry
                .resolve_capability(&pair, &capability, now, ctx.freshness_cutoff)
                .map_err(RouteError::Resolve)?;
            match resolution.outcome {
                CapabilityOutcome::Established {
                    value: true,
                    evidence: latest,
                } if latest
                    .iter()
                    .any(|e| e.observation.confidence == EvidenceConfidence::OfficialVerified)
                    && latest
                        .iter()
                        .all(|e| confidence_rank(e.observation.confidence).is_some()) =>
                {
                    let current = resolution.freshness == Some(Freshness::Fresh)
                        && fresh(
                            &latest[0].observation.observed_at,
                            now,
                            freshness.capability_seconds,
                        )
                        && !capability_refresh_failures.contains(&(pair.clone(), capability));
                    if current {
                        a.preferred += usize::from(!required);
                        evidence.extend(latest.into_iter().map(evidence_core));
                    } else if required {
                        stale = true;
                        reasons.push(format!("REQUIRED_CAPABILITY_STALE:{name}"));
                    }
                }
                _ if required => reasons.push(format!(
                    "REQUIRED_CAPABILITY_NOT_CURRENTLY_ESTABLISHED:{name}"
                )),
                _ => {}
            }
        }
        if context
            .preferences
            .never_use_models
            .iter()
            .any(|(p, m)| p == provider && m == model)
        {
            reasons.push("CONSTRAINT:NEVER_USE_MODEL".into());
        }
        let calibration =
            Calibration::summarize(observations, id, core.task_class(), context.difficulty, now);
        let samples = calibration.quality_samples();
        if let Some(digest) = &calibration.quality_evidence_sha256 {
            let provenance = EvidenceSourceRef::try_new(
                EvidenceSourceRefType::StateQuery,
                "model-observation-cohort".into(),
                Some(format!("sha256:{digest}")),
                None,
            )
            .expect("fixed reference");
            evidence.push(
                CapabilityEvidenceNonTemporalCore::new(
                    now.clone(),
                    "routing.local_calibration".into(),
                    EvidenceConfidence::LocalEmpirical,
                    Some(provenance),
                    Some(Some(samples)),
                )
                .with_value(serde_json::json!({
                    "task_class": core.task_class().as_str(),
                    "difficulty": context.difficulty.as_str(),
                    "first_pass": calibration.first_pass,
                    "accepted_after_repair": calibration.accepted_after_repair,
                    "rejected": calibration.rejected,
                })),
            );
        }
        let min_samples = u64::from(ranking.minimum_quality_samples);
        let prior = input.and_then(|v| v.prior.as_ref()).filter(|p| {
            p.task_class == core.task_class()
                && p.difficulty == context.difficulty
                && (0.0..=1.0).contains(&p.probability)
                && p.observation.source_ref.is_some()
                && matches!(
                    p.observation.confidence,
                    EvidenceConfidence::OfficialVerified | EvidenceConfidence::IndependentVerified
                )
                && fresh(&p.observation.observed_at, now, freshness.benchmark_seconds)
        });
        let rejection_probability = match prior {
            Some(prior) => {
                evidence.push(
                    mark("routing.rejection_prior", &prior.observation, None)
                        .with_value(serde_json::json!(prior.probability)),
                );
                let rejected = calibration.rejected + calibration.accepted_after_repair;
                Some(
                    (rejected as f64 + min_samples as f64 * prior.probability)
                        / (samples as f64 + min_samples as f64),
                )
            }
            None if samples >= min_samples => calibration.rejection_rate(),
            None => None,
        };
        let quote = input.and_then(|v| v.quote.as_ref()).filter(|quote| {
            quote.request_sha256 == request_sha256
                && is_sourced(&quote.observation)
                && fresh(
                    &quote.observation.observed_at,
                    now,
                    freshness.pricing_seconds,
                )
        });
        let cost = estimate(quote, rejection_probability, ranking.max_repairs);
        let cost_class = quote
            .filter(|_| cost.expected.is_some())
            .map_or(EstimatedCostClass::Unknown, |q| q.cost_class);
        if let Some(quote) = quote {
            evidence.push(
                mark("routing.cost_plan", &quote.observation, None).with_value(serde_json::json!({
                    "expected_total": cost.expected,
                    "plan_ceiling": cost.ceiling,
                    "escalation_cost": quote.escalation.filter(|n| amount(*n)),
                    "repair_limit": ranking.max_repairs,
                })),
            );
        }
        if let Ok(Some(limit)) = cap {
            if let Some(ceiling) = cost.ceiling {
                if ceiling > limit {
                    reasons.push("BUDGET:PLAN_EXCEEDS_LIMIT".into());
                }
            } else {
                reasons.push("BUDGET:PLAN_COST_UNKNOWN".into());
            }
        }
        if let Some(reason) = global_block {
            reasons.push(reason.into());
        }
        let awaiting_calibration = (reasons.as_slice() == ["LIFECYCLE:CALIBRATING"]
            || reasons.as_slice() == ["LIFECYCLE:CAPABILITY_VERIFIED"])
            && registry
                .model(provider, model)
                .and_then(|m| m.verified_path())
                .is_some_and(|path| &path.runtime_id == id.runtime_id());
        let pending_trial = awaiting_calibration
            && reasons.as_slice() == ["LIFECYCLE:CALIBRATING"]
            && !matches!(
                core.task_class(),
                RoutingTaskClass::SecurityCriticalCode | RoutingTaskClass::FrontierArchitecture
            );
        let freshness_unconfirmed = core.task_class() == RoutingTaskClass::SecurityCriticalCode
            && !refreshed_at
                .get(provider)
                .is_some_and(|t| compare_instants(t, now) == Ok(Ordering::Equal));
        let preferred_model = context
            .preferences
            .prefer_model
            .as_ref()
            .is_some_and(|(p, m)| p == provider && m == model);
        let preferred_provider = context.preferences.prefer_provider.as_deref() == Some(provider);
        let latency_seconds = calibration.mean_latency.mean;
        let tier = a.tier.as_ref().map(|t| t.tier);
        let identity = id.clone();
        ranked.push(Ranked {
            assessed: a,
            candidate: Candidate {
                identity,
                reasons,
                auth: auth_state,
                policy: policy_state,
                availability,
                authorized,
                tier,
                model_list_age_seconds,
                stale,
                calibration,
                rejection_probability,
                cost,
                cost_class,
                latency_seconds,
            },
            evidence,
            preferred_model,
            preferred_provider,
            pending_trial,
            awaiting_calibration,
            freshness_unconfirmed,
        });
    }
    // A safety hold discovered on a later candidate also blocks earlier rows.
    if let Some(reason) = global_block {
        for row in &mut ranked {
            if !row.candidate.reasons.iter().any(|r| r == reason) {
                row.candidate.reasons.push(reason.into());
            }
        }
    }
    if global_block.is_none()
        && matches!(cap, Ok(Some(_)))
        && let Some(trial) = context.audited_trial
        && (floor != RoutingQualityFloor::Frontier
            || (context.mode == RoutingDecisionMode::AskOnUncertainty
                && context.user_choice.is_some_and(|u| &u.candidate == trial)
                && ranked.iter().all(|r| !r.candidate.eligible())))
        && let Some(row) = ranked
            .iter_mut()
            .find(|r| &r.candidate.identity == trial && r.pending_trial)
    {
        row.candidate.reasons.clear();
    }
    ranked.sort_by(
        |w, o| match (w.candidate.eligible(), o.candidate.eligible()) {
            (true, true) => compare_rank(w, o, request).0,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => Ordering::Equal,
        },
    );
    let cross_provider = if core
        .constraints()
        .and_then(|c| c.distinct_provider_from())
        .is_none()
    {
        CrossProviderStatus::NotRequested
    } else if ranked.iter().any(|row| row.candidate.eligible()) {
        CrossProviderStatus::Available
    } else {
        CrossProviderStatus::UnavailableNoSecondEligibleRuntime
    };
    Ok(Evaluation {
        floor,
        ranked,
        cross_provider,
        global_block,
    })
}

impl Evaluation {
    pub(crate) fn query(self) -> CandidateQuery {
        CandidateQuery {
            candidates: self.ranked.into_iter().map(|r| r.candidate).collect(),
            cross_provider: self.cross_provider,
        }
    }

    pub(crate) fn decision(
        &self,
        request: &RoutingRequest,
        context: &LiveRouteContext<'_>,
        decision_id: String,
        fallback_from: Option<String>,
    ) -> Result<RoutedDecision, ManagedRouteError> {
        let core = request.core();
        let mut eligible = self.ranked.iter().filter(|r| r.candidate.eligible());
        let first = eligible.next();
        let second = eligible.next();
        let pinned = core
            .constraints()
            .is_some_and(|c| c.user_pinned_model().is_some() || c.user_pinned_provider().is_some());
        let user = context.user_choice;
        let proposed = if let Some(user) = user {
            self.ranked
                .iter()
                .find(|r| r.candidate.eligible() && r.candidate.identity == user.candidate)
        } else {
            first
        };
        let critical = self.floor == RoutingQualityFloor::Frontier;
        let wait = self
            .ranked
            .iter()
            .filter_map(|r| {
                if matches!(r.candidate.reasons.as_slice(), [reason] if matches!(
                    reason.as_str(), "AVAILABILITY:RATE_LIMITED" | "AVAILABILITY:SESSION_EXHAUSTED"
                )) {
                    r.assessed.waitable_after
                } else {
                    None
                }
            })
            .min();
        use RoutingDecisionOutcome::*;
        let (outcome, factor, wait) = if let Some(reason) = self.global_block {
            (Blocked, reason, None)
        } else if user.is_some() && proposed.is_none() {
            (UserInputRequired, "ASK_USER_CHOICE_INELIGIBLE", None)
        } else if let Some(w) = proposed {
            let c = &w.candidate;
            let small_sample = c.calibration.quality_samples()
                < u64::from(context.ranking.minimum_quality_samples);
            let close = second.is_some_and(|s| {
                if let (Some(a), Some(b)) = (c.cost.expected, s.candidate.cost.expected) {
                    (a - b).abs() <= a.max(b) * context.ranking.cost_closeness_fraction
                } else {
                    compare_rank(w, s, request).0 == Ordering::Equal
                }
            });
            let provider_change = context
                .previous_provider
                .is_some_and(|p| p != c.identity.provider_id().as_str());
            if user.is_some() {
                (Selected, "USER_CONFIRMED_CHOICE", None)
            } else if context.mode == RoutingDecisionMode::UserControlled && critical {
                (UserInputRequired, "ASK_USER_CONTROLLED", None)
            } else if context.mode == RoutingDecisionMode::AskOnUncertainty
                && ((critical
                    && (c.stale
                        || small_sample
                        || w.freshness_unconfirmed
                        || c.cost.expected.is_none()))
                    || close
                    || provider_change)
            {
                (UserInputRequired, "ASK_ROUTING_UNCERTAINTY", None)
            } else {
                (
                    Selected,
                    second.map_or("ONLY_ELIGIBLE_CANDIDATE", |s| compare_rank(w, s, request).1),
                    None,
                )
            }
        } else if let Some(after) = wait {
            if after <= context.wait_budget_seconds {
                (NoEligibleCandidate, "WAIT_RETRY_AFTER", Some(after))
            } else {
                (UserInputRequired, "ASK_WAIT_EXCEEDS_BUDGET", None)
            }
        } else if let Some(budget_reason) =
            self.ranked
                .iter()
                .find_map(|r| match r.candidate.reasons.as_slice() {
                    [reason] if reason == "BUDGET:PLAN_EXCEEDS_LIMIT" => {
                        Some("BUDGET:PLAN_EXCEEDS_LIMIT")
                    }
                    [reason] if reason == "BUDGET:PLAN_COST_UNKNOWN" => {
                        Some("BUDGET:PLAN_COST_UNKNOWN")
                    }
                    _ => None,
                })
        {
            (Blocked, budget_reason, None)
        } else if pinned {
            (UserInputRequired, "ASK_PIN_INELIGIBLE", None)
        } else if self.cross_provider == CrossProviderStatus::UnavailableNoSecondEligibleRuntime {
            (NoEligibleCandidate, self.cross_provider.as_str(), None)
        } else if critical
            && context.mode == RoutingDecisionMode::AskOnUncertainty
            && self.ranked.iter().any(|r| r.awaiting_calibration)
        {
            (
                UserInputRequired,
                "ASK_UNCALIBRATED_FRONTIER_CANDIDATE",
                None,
            )
        } else if let Some(reason) = ["PROVIDER_POLICY_DISALLOWED", "PROVIDER_POLICY_UNKNOWN"]
            .into_iter()
            .find(|code| {
                !self.ranked.is_empty()
                    && self
                        .ranked
                        .iter()
                        .all(|r| r.candidate.reasons.iter().any(|reason| reason == code))
            })
        {
            (NoEligibleCandidate, reason, None)
        } else if core.task_class() == RoutingTaskClass::SecurityCriticalCode {
            (NoEligibleCandidate, "HUMAN_REQUIRED", None)
        } else {
            (NoEligibleCandidate, "NO_ELIGIBLE_CANDIDATE", None)
        };
        let selected = proposed.filter(|_| outcome == Selected);
        let mut evidence = proposed.map(|w| w.evidence.clone()).unwrap_or_default();
        evidence.extend(
            self.ranked
                .iter()
                .filter(|row| proposed.is_none_or(|p| !std::ptr::eq(p, *row)))
                .flat_map(|row| row.evidence.iter())
                .filter(|e| e.capability() == "routing.provider_policy")
                .cloned(),
        );
        if let Some(user) = user {
            evidence.push(
                CapabilityEvidenceNonTemporalCore::new(
                    context.now.clone(),
                    "routing.user_choice".into(),
                    EvidenceConfidence::UserDeclared,
                    Some(user.source.clone()),
                    None,
                )
                .with_value(serde_json::json!({
                    "request_sha256": user.request_sha256,
                    "provider": user.candidate.provider_id().as_str(),
                    "model": user.candidate.model_id().as_str(),
                    "runtime": user.candidate.runtime_id().as_str(),
                })),
            );
        }
        let alternatives = self
            .ranked
            .iter()
            .filter(|r| selected.is_none_or(|s| !std::ptr::eq(s, *r)))
            .map(|r| {
                let reason = if !r.candidate.eligible() {
                    r.candidate.reasons.join("; ")
                } else if let Some(selected) = selected {
                    let factor = if user.is_some() {
                        "USER_CONFIRMED_CHOICE"
                    } else {
                        compare_rank(selected, r, request).1
                    };
                    format!("RANKED_BELOW_SELECTED:{factor}")
                } else {
                    "ELIGIBLE_AWAITING_USER".into()
                };
                let id = &r.candidate.identity;
                AlternativeCandidate::try_new(
                    id.provider_id().as_str().into(),
                    id.model_id().as_str().into(),
                    id.runtime_id().as_str().into(),
                    Some(r.candidate.cost.expected),
                    reason,
                )
                .expect("registry ids and computed costs are bounded")
            })
            .collect();
        let score = proposed.map_or_else(unknown_costs, |w| {
            RoutingScoreComponents::try_new(
                Some(w.candidate.cost.implementation),
                Some(w.candidate.rejection_probability),
                Some(w.candidate.cost.repair),
                Some(w.candidate.cost.review),
                Some(w.candidate.latency_seconds),
            )
            .expect("operational inputs are checked")
        });
        let confidence = proposed.map(|w| {
            if w.candidate.stale
                || w.freshness_unconfirmed
                || w.candidate.cost.expected.is_none()
                || w.candidate.calibration.quality_samples()
                    < u64::from(context.ranking.minimum_quality_samples)
            {
                DecisionConfidence::Low
            } else {
                DecisionConfidence::Medium
            }
        });
        let mut filters = SELECTED_HARD_FILTERS.map(str::to_owned).to_vec();
        filters[6] = format!("QUALITY_FLOOR_MET:{}", self.floor.as_str());
        if selected.is_some_and(|r| r.pending_trial) {
            filters[2] = "LIFECYCLE:AUTHORIZED_BOUNDED_AUDITED_TRIAL".into();
        }
        filters.extend(
            [
                "LIVE_CREDENTIAL_PATH_AUTHORIZED",
                "PROVIDER_EVIDENCE_CURRENT",
                "SAFETY_PERMITS",
                "BUDGET_PERMITS",
            ]
            .map(str::to_owned),
        );
        let decision =
            RoutingDecisionNonTemporalCore::try_new(
                context.now.clone(),
                decision_id,
                core.request_id().into(),
                core.task_id().map(str::to_owned),
                outcome,
                selected.map(|r| r.candidate.identity.provider_id().as_str().into()),
                selected.map(|r| r.candidate.identity.model_id().as_str().into()),
                selected.map(|r| r.candidate.identity.runtime_id().as_str().into()),
                Some(SelectionReason::new(
                    Some(self.floor),
                    selected.map(|_| filters),
                    Some(score),
                    Some(factor.into()),
                )),
                (!evidence.is_empty()).then_some(evidence),
                confidence,
                proposed.map(|r| r.candidate.availability.as_str().to_owned()),
                Some(proposed.map_or(EstimatedCostClass::Unknown, |r| r.candidate.cost_class)),
                Some(alternatives),
                RegistryFreshness::new(
                    Some(
                        proposed
                            .and_then(|r| r.candidate.model_list_age_seconds)
                            .and_then(|a| i64::try_from(a).ok()),
                    ),
                    Some(proposed.and_then(|r| r.assessed.tier.as_ref().map(|t| t.age_seconds))),
                    Some(proposed.and_then(|r| {
                        i64::try_from(r.candidate.calibration.quality_samples()).ok()
                    })),
                    proposed.is_some_and(|r| r.candidate.stale || r.freshness_unconfirmed),
                ),
                context.mode,
                Some(user.is_some()),
                Some(pinned && selected.is_some()),
                fallback_from,
            )
            .map_err(RouteError::Decision)?;
        Ok(RoutedDecision {
            decision,
            wait_after_seconds: wait,
        })
    }
}

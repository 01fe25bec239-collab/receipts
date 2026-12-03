//! Scoped refresh scheduling. Producers supply redacted observations.
use crate::policy_eligibility::{ModelRoutingDateTimeV1, elapsed_whole_seconds};
use crate::registry::{ProviderId, ProviderModelList};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreshnessPolicy {
    pub model_list_seconds: u64,
    pub capability_seconds: u64,
    pub pricing_seconds: u64,
    pub runtime_seconds: u64,
    pub availability_seconds: u64,
    pub auth_seconds: u64,
    pub policy_seconds: u64,
    pub benchmark_seconds: u64,
    pub degrade_after_failures: u32,
}

impl Default for FreshnessPolicy {
    fn default() -> Self {
        Self {
            model_list_seconds: 86_400,
            capability_seconds: 604_800,
            pricing_seconds: 604_800,
            runtime_seconds: 604_800,
            availability_seconds: 120,
            auth_seconds: 120,
            policy_seconds: 604_800,
            benchmark_seconds: 2_592_000,
            degrade_after_failures: 2,
        }
    }
}

pub(crate) fn age(observed: &ModelRoutingDateTimeV1, now: &ModelRoutingDateTimeV1) -> Option<u64> {
    u64::try_from(elapsed_whole_seconds(observed, now).ok()?).ok()
}

pub(crate) fn fresh(
    observed: &ModelRoutingDateTimeV1,
    now: &ModelRoutingDateTimeV1,
    ttl: u64,
) -> bool {
    age(observed, now).is_some_and(|a| a < ttl)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshTrigger {
    Ttl,
    ModelListChanged,
    Discovery,
    MissingCapability,
    Requested,
    CriticalDispatch,
    Failover,
    ConnectionChanged,
    RepeatedFailures,
    Deprecation,
    Installed,
}

/// The trusted composition supplies one producer for the requested provider.
/// An unknown enumeration must return Unknown, never an empty known list.
pub trait ModelListProducer {
    fn model_list(&mut self, provider: &ProviderId) -> ModelListObservation;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelListObservation {
    Known {
        provider: ProviderId,
        list: ProviderModelList,
    },
    Unknown,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshResult {
    Cached,
    Updated,
    Unknown,
    Failed,
}

impl ModelListProducer for receipts_runtime_adapters::Provider {
    fn model_list(&mut self, provider: &ProviderId) -> ModelListObservation {
        if self.provider_id != provider.as_str() {
            return ModelListObservation::Failed;
        }
        match self.models {
            receipts_runtime_adapters::RuntimeObservation::Unknown => ModelListObservation::Unknown,
        }
    }
}

/// One exact capability lookup. Benchmark observations have their own TTL.
pub struct CapabilityRefresh<'a> {
    pub subject: &'a crate::registry::CapabilitySubject,
    pub capability: &'a crate::registry::CapabilityId,
    pub trigger: RefreshTrigger,
    pub independent_benchmark: bool,
}

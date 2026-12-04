//! Read-only, process-local reports. Only numeric data crosses this boundary.
#[derive(Debug, Default)]
pub struct RoutingMetrics {
    pub(crate) decisions: u64,
    pub(crate) routing_seconds: f64,
    pub(crate) economy_selections: u64,
    pub(crate) economy_escalations: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpendTotals {
    /// Measured spend on routing, including refresh and intelligence.
    pub routing: f64,
    /// Measured spend on the whole operation, including routing.
    pub total: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricsReport {
    pub decisions: u64,
    pub routing_seconds: f64,
    pub routing_overhead_fraction: Option<f64>,
    pub registry_slots: u64,
    pub unknown_registry_slots: u64,
    pub registry_unknown_ratio: Option<f64>,
    pub economy_selections: u64,
    pub economy_escalations: u64,
    pub economy_escalation_rate: Option<f64>,
}

impl RoutingMetrics {
    pub(crate) fn report(
        &self,
        spend: Option<SpendTotals>,
        slots: u64,
        unknown: u64,
    ) -> MetricsReport {
        let ratio = |part: u64, total: u64| (total != 0).then(|| part as f64 / total as f64);
        MetricsReport {
            decisions: self.decisions,
            routing_seconds: self.routing_seconds,
            routing_overhead_fraction: spend
                .filter(|s| {
                    s.total.is_finite() && s.total > 0.0 && (0.0..=s.total).contains(&s.routing)
                })
                .map(|s| s.routing / s.total),
            registry_slots: slots,
            unknown_registry_slots: unknown,
            registry_unknown_ratio: ratio(unknown, slots),
            economy_selections: self.economy_selections,
            economy_escalations: self.economy_escalations,
            economy_escalation_rate: ratio(self.economy_escalations, self.economy_selections),
        }
    }
}

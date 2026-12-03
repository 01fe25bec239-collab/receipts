# Model Routing

Routing chooses a (provider, model, runtime) triple from registry evidence
only, records why, and fails over on availability limits without losing the
task. It never writes State directly.

## Router (`src/routing/router.rs`)

`route(request, ctx, decision_id, fallback_from)` evaluates every registry
association and keeps every reason a candidate fails:

1. registry candidates only (I-4); caller evidence must bind positionally;
2. request identity constraints (distinct/avoid/pins);
3. lifecycle `ROUTABLE`, required capabilities Confirmed on the runtime path,
   availability `AVAILABLE`/`DEGRADED`, recorded technical status `CONNECTED`,
   provider policy (existing bounded evaluators);
4. quality floor = stricter of request floor and task-class floor. A model
   meets it only with registry capability `quality_tier.<TIER>` (tier ≥ floor)
   established `true` at OFFICIAL/INDEPENDENT/LOCAL_EMPIRICAL confidence.
   UNKNOWN, conflicted, missing, false or USER_DECLARED/UNVERIFIED claims fail;
5. ranking: AVAILABLE > DEGRADED, fresh > stale tier evidence, more Confirmed
   preferred capabilities, stronger tier confidence, canonical id order.

The legacy entry point emits explicit null score components and UNKNOWN
`estimated_cost_class`. The public intelligence facade below adds the cost
estimator for compositions with scoped evidence.
`decisive_factor` names the first ranking key that separated the winner;
each alternative's `rejection_reason` lists all its reason codes (axis
prefixed: `AVAILABILITY:`, `AUTH:`, `PROVIDER_POLICY:`,
`SAFETY_OR_POLICY_HOLD:`, `LIFECYCLE:`, `QUALITY_FLOOR_UNMET:`, ...).

No eligible candidate never downgrades: `NO_ELIGIBLE_CANDIDATE`
(`WAIT_RETRY_AFTER` when an otherwise-eligible candidate is only rate/session
limited within the wait budget) or `USER_INPUT_REQUIRED` beyond the budget.

## Availability, backoff, failover (`src/availability/`)

Runtime `FailureClass` → `RATE_LIMITED`/`SESSION_EXHAUSTED`/`PROVIDER_DOWN`
for `retry_after` (used as given) or capped exponential backoff with jitter
(`BackoffPolicy`, config). Attempt n has the ceiling `min(cap, base·2^(n-1))`
and waits `ceil(ceiling/2) ..= ceiling` ("equal jitter": never zero, never past
the cap). The attempt history is per (provider, model): a runtime change does
not reset it and a restart rebuilds it from the persisted records, whose note
records `window_source`, the ceiling and the jitter drawn. Jitter comes from a
`JitterSource` (`RandomJitter` by default, `FixedJitter` for deterministic
tests); the manager clamps every draw to its bound.

`SafetyCheckPending`/`PolicyBlocked` never change availability; a failover
after one is `BLOCKED` (I-12, no provider-shopping). An active limit never
overwrites a SAFETY_CHECK_PENDING, POLICY_BLOCKED or AUTH_REQUIRED base state
in `effective`, so those refusals keep their axis and reason and never become
a WAIT. Retry windows are unsigned end to end: any `u64` window stays active
for its real duration. Other classes are not availability signals. Quota
scope stays UNKNOWN unless a QuotaState with `HEADERS` visibility reports it,
and MODEL scope additionally needs the report to name the observed model
(missing → UNKNOWN; another provider's or model's report is refused).
UNKNOWN scope limits only the exact candidate and marks the provider
DEGRADED. An elapsed window leaves the candidate DEGRADED until newer
evidence. `fail_over` keeps request/task ids, links `fallback_from`, and ASKs
past the backoff attempt or chain bound.

## Persistence (`src/routing/persistence.rs`, `src/registry/persistence.rs`)

`RoutingStatePort` is State's read-only repository plus ONE write callback,
`publish(&Publication)`, where a `Publication` is the records, the event
proposals (with the exact content each digest covers) and the D5 fact of one
outcome. A transaction failure publishes nothing; a success publishes everything.
Interruption or a lost acknowledgement can leave the complete package committed,
so an error alone cannot prove that nothing was written. An exact retry returns
the original receipts (`replayed`) without duplicate writes; conflicting content
under the same logical identity refuses. Routing advances registry/availability
memory only after proposal-bound event receipts matching State’s stored receipts
and an exact durable availability fact/receipt match (complete partition, fact
content, sequence, recorded timestamp and status through that sequence),
or rebuilds it from State.
A runtime probe report is one publication. The composition root implements the port over the
core's `CoreStateWriter`. Every event payload is the exact content its digest
names: a persisted record (`state-query:decision_record/<KIND>/<id>`,
`sha256:` State digest) or, for ROUTING_REQUESTED, the request's canonical
wire JSON (`routing-request:<request_id>`, `sha256:` of those bytes).
`persist_request` publishes it once per request, before the first decision;
the composition's content resolver must resolve that reference to exactly
the admitted request bytes, which the core re-hashes (no State table, no raw
writer).

| Record | State kind | Events |
|---|---|---|
| routing request | none (request body behind `routing-request:<id>`) | ROUTING_REQUESTED |
| RoutingDecision | ROUTING_DECISION | ROUTING_DECIDED + EXECUTOR_SELECTED, or ROUTING_FAILED_NO_CANDIDATE, or ROUTING_DECIDED |
| availability effect | AVAILABILITY_OBSERVATION (`availability-<seq>`) | RATE_LIMIT_OBSERVED / PROVIDER_DEGRADED, + D5 demotion fact |
| registry change | REGISTRY_CAPABILITY (`registry-<seq>`) | MODEL_DISCOVERED / MODEL_LIFECYCLE_CHANGED / REGISTRY_REFRESHED |

Registry structure and lifecycle rows use reserved `receipts.registry.*`
capability names; reload replays them through `ModelIntelligenceService`.
Runtime probe reports become RUNTIME-subject LOCAL_EMPIRICAL
`runtime_probe.<flag>` evidence and never confirm a pair capability.

## N6 exits (`src/intelligence/lifecycle_exits.rs`)

Side-state exits are checked against State's D5 order: pre-demotion,
non-durable (forged), unauthenticated-claim and retry-after evidence refuse.
No authenticated post-demotion producer exists (adopted D5 deferral, after
W3), so no exit can succeed yet; the success type is `Infallible`.

## Codecs (`src/routing/wire/`)

Strict JSON codecs for RoutingRequest, RoutingDecision, AvailabilityState,
QuotaState, ModelCapability, ModelObservation and ProviderPolicyEligibility.
Errors: `Json`, `Shape` (schema shape), `Refused` (schema-valid but outside
the carrier: non-RFC3339 timestamps, `1.0` integers, missing `occurred_at`,
numbers the carrier cannot hold exactly). Absent and null stay distinct;
output keys are sorted. Numbers are admitted on their exact value (raw token,
no `f64` detour) and only then converted: an integer field takes the
canonical spelling of an in-range `u64`/`i64`, an `f64` field takes a number
whose shortest round-trip decimal is the same value, and anything else that
is schema-valid (`1e400`, `2^64`, `9007199254740993`, `1e-400`) is `Refused`
rather than rounded, saturated or reported as malformed. Open capability
values are held to the same rule. Fixtures in `src/routing/wire/fixtures/`;
the numeric expectation tables come from an independent CPython oracle.

## Deferred recovery event

`PROVIDER_RECOVERED` remains deferred until an authenticated recovery
producer supplies the required post-demotion evidence.

## Core/State library composition

`receipts_e2e::CoreRoutingState::new(writer, clock, requests, project_id)`
implements `RoutingStatePort` using the real
`CoreStateWriter::publish_decision_package`. The composition supplies the
admitted Core writer, trusted clock, fixed project and project-scoped
`CoreContentResolverV1` for admitted requests. Merely attaching request bytes
to a proposal never admits them. The resolver must retain or reconstruct the
exact canonical `encode_routing_request` bytes for retry after restart.

The adapter resolves record references from the typed records in the current
publication, so newly written content needs no stale resolver cache. Core
independently resolves and hashes every event payload before building the State
package. State writes records, events/receipts and the availability fact in one
SQLite transaction and owns the durable retry identity; there is no second
journal. The project-scoped publication key is `routing-v1-<sha256>` of the first
record's reference (the registry/availability append slot or decision id), or
of the request reference for a request-only publication. Event keys are
`routing-event-<zero-based ordinal>`. Payload bytes, payload digests and sibling
counts do not define identity, so altered retries cannot become new operations.
Rebuild the same ordered publication for an exact retry. After a lost
acknowledgement, retry it before assessing a new jittered effect or allocating
a new append slot, or authoritatively reload the committed history.

Real SQLite controls in `crates/receipts-e2e/tests/routing_state.rs` cover late
transaction rollback, request/record content refusals, conflicting retries,
original receipt recovery after reopen, whole probe reports, availability facts
and unchanged memory on unconfirmed success. `sha256_hex` uses the pinned
`sha2` crate; all seven codecs and their exact numeric rules are unchanged.

This is the authorized library adapter. Production composition-root wiring,
deployed authority/isolation, authenticated D5/N6 recovery producers and
independent cumulative A3/Q06 remain separate boundaries.

Receipt validation refuses faulty-port success before advancing memory. It cannot
roll back any writes that the faulty port already committed. Historical fact
receipts remain valid after later facts and reopening; current lifecycle alone
does not establish a receipt’s identity.

## Public model intelligence (Waves 4/5)

`receipts_model_routing::intelligence::service::RoutingIntelligence` is the
ordinary public composition over `PersistentRegistry` and `RoutingStatePort`.
Trusted composition owns the writer port and supplies scoped, redacted live
evidence. Workers receive candidate queries or a read-only registry. Use
`list_candidates` to see eligible triples in rank order, each refusal and
the separate auth, policy, availability and path-authorization fields.
An unmet distinct-provider constraint reports
`UNAVAILABLE_NO_SECOND_ELIGIBLE_RUNTIME`. Same-provider review requires a
separate request admitted by the caller's assurance policy.

For an admitted request, retain the immutable result of `plan` and hand it to
`publish`. The existing Core adapter resolves the admitted request content.
Publishing records the decision and events through State, including
`USER_ROUTING_INPUT` when a supplied user choice was evaluated. Retry the same
plan after uncertain acknowledgement. Changed inputs need a new decision
identity. This path proposes an executor. Core owns current dispatch
admission, lease and budget reservation, safety and the actual launch.
The existing `route` and `RouteContext` remain usable by their callers.

### Discovery and freshness

Refresh one provider listing or one capability slot at a time. The composition
supplies the trigger and trusted time; a TTL hit avoids calling the producer.
Explicit, critical, discovery, connection, deprecation and failover triggers
can request refresh before expiry. A complete listing publishes new models
as DISCOVERED then UNASSESSED in a single transaction. It does not supply a
runtime association, a tier, or an assessment. A new complete list that omits
an old model leaves its history intact and excludes it from selection.
Historical ModelCapability records and the current State schema carry the
listing and its provenance. The minimum reader needs the reserved model-list
decoder introduced in `b879e4300030616dcdb643106322a70ee7a70c44` and present in
the reviewed precursor `84371b68d7cacb0bc7adece448768008958360ba` and its repair
successor. The baseline `3454ae23` reader can open State v28 and replay
original-format history. It refuses the first new model-list record.
Mixed-version operation and rollback of a populated new registry are
unsupported. State v28 compatibility covers the database schema.

The merged native Provider reports unobserved
model lists as Unknown. Runtime probe reports still establish only observed
flags; installation and flags supply no auth, compatibility or health proof.

Defaults are 24 hours for lists, 7 days for capability, quote, runtime and
provider-policy evidence, 30 days for benchmark priors and 120 seconds for
auth and availability. Policy reverification deadlines can expire sooner.
Project-local feedback has no TTL. An attempted capability refresh that
fails or returns unusable evidence keeps prior history and marks the
requested slot stale in the current process. Fresh, sourced evidence at a
new observation instant can clear that failure. Two provider-list
failures degrade eligible availability until a newer successful refresh.
A restart rebuilds the durable listings and capability evidence. It needs
fresh critical confirmation again. A cached replay cannot clear a failed
critical refresh. Provider policy, auth and availability expiry are hard
gates. Stale quality and model-list evidence lower rank and can trigger an ask.
Managed eligibility and provenance use the latest sourced, nonfuture
capability evidence. A correction can supersede older history. Unknown and
conflicting latest values cannot qualify or satisfy the TTL cache. Required
capabilities must meet the freshness cutoff, remain strictly within their TTL,
and have no outstanding refresh failure. Stale required evidence refuses both
selection and waiting. Optional stale evidence earns no preference. Legacy
compatibility continues to inspect all history.

Only a sourced current `VERIFIED_ALLOWED` policy for the exact provider,
runtime, credential mode and execution context passes the policy check.
Independent, fresh Runtime auth must match the configured connection.
A durable safety or policy hold blocks the whole project-scoped request
across reopen. Selecting a different provider, citing an earlier decision
or omitting the predecessor cannot clear it. Publication rechecks the hold
before writing and allows an exact retry to recover its original receipt.
Clearance requires an authenticated producer. Refreshed registry listings
and runtime probes have no D5/N6 recovery authority.

A rate or session limit permits a wait only when it is the sole final
managed gate refusal. The remaining window rounds up to whole seconds and
expires at the exact retry boundary. The configured wait budget still applies.

### Calibration and selection

Review feedback uses existing `ModelObservation` records, with idempotent
records-only publication. Query aggregates one project, provider/model/runtime
triple, task class and difficulty cohort at a trusted cutoff. First-pass
acceptance, acceptance after repair and rejection count toward the quality
sample. Accepted-after-repair counts as a first-pass rejection. Excluded
observations stay in history. Outage, timeout, cancellation and override
counts remain separate. The observation schema carries no test verdict, so
test-failure rate remains unknown. Amounts and latency must be finite and nonnegative
for calculations. Historical invalid values are skipped and reported.
Quoted pricing is distinct from observed spend and accepted-result cost.

The descriptive Wilson interval shows local sample uncertainty. A sourced,
fresh, matched official or independent prior has weight equal to the
configured sample threshold. The local rejection estimate has weight equal
to its sample size. Without a prior, the estimate stays Unknown below the
threshold. The default threshold is ten. Decisions record sample size and a
digest of the exact canonical contributing observation cohort. A bounded
calibration trial needs an assessed exact runtime path, explicit audited
trial authorization and a finite budget. Initial security and architecture
work cannot use a trial. The normal promotion method checks the configured
cohort threshold and first-pass acceptance rate before applying the
existing lifecycle transition.

Cost ranking uses priced implementation, review, repair and bounded
escalation in the same monetary unit as the budget. For rejection probability
`p`, it charges implementation and review once, then a repair and review
with weights `p, p², ...` through the configured repair limit, and escalation
with the probability of rejecting the last review. The budget compares the
complete plan at `p = 1` with the tighter of available funds and the request
cap. The budget ceiling sums represented binary64 charges exactly and rounds
up once. Overflow leaves the ceiling Unknown. Missing, invalid, stale and
wrong-request quotes stay Unknown. An
uncapped query can use a relative tier proxy when both costs are Unknown.
A finite budget requires a known ceiling.

The effective floor is the higher of the request and task-class floor.
Security-critical work defaults to quality-first ranking. Within the same
tier, quality-first uses the evidence-backed rejection estimate. Preferences rank eligible triples; pins restrict them. Neither can grant
authorization, clear a hold, raise a budget, or lower a floor.
`AUTO_CURRENT` selects from the ranked set. `ASK_ON_UNCERTAINTY` can ask on
thin or stale evidence for frontier work, close ranks or a changed provider.
`USER_CONTROLLED` asks before frontier work. A user choice binds the request
digest, project, execution context and connection, and all gates are
recomputed. A pin with no eligible match is surfaced without switching models.

### Local metrics

The read-only report includes measured process-local routing time, routing
spend as a fraction of supplied measured total spend, unknown/stale/conflicted
latest capability slots among recorded slots, and above-economy selections
among published economy-class selections. A zero denominator produces
Unknown. Publication replays do not increment selection counts. Reports
contain numbers only, with no prompts, source text, credential or account
identifiers. Slot freshness applies the caller's cutoff, the capability TTL
(runtime TTL for recorded runtime probe flags), and scoped refresh failures.
Benchmark cache and prior TTLs apply at their respective consumers.
Fixture coverage is separate from live native provider and merged CLI
admission proofs.

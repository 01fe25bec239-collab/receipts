# Public capability admission

Trusted compiled composition supplies versioned capability definitions and the
operations each definition supports. The known inventory contains 24 entries
and initially reports every entry as unsupported. Composition supplies build
support from admitted implementations. Project configuration cannot enable
an unsupported build or establish cross-host resume support.

Use `public_capability_catalog_v1` to project the definitions and configuration
in capability-ID order. `CONFIGURED` means the build supports the capability and
the project enabled it. An absent setting is unknown. Safety validation,
checkpointing, custody and redaction still apply independently of catalog
settings.

Use `admit_public_capability_v1` with current trusted time and scoped user
authorization. The grant binds the capability, operation, project, goal,
graph, graph version, context epoch, optional node and workstream, and both
catalog and configuration revisions. A grant is current on the half-open
interval from `valid_from` through the instant before `expires_at`. Malformed and
foreign inputs refuse before producing a decision. An applicable grant with a
stale revision or time takes precedence over other product denials. Otherwise,
admission checks capability, build, operation, configuration and user grant
in that order.

`PublicCapabilityDecisionWireV1` and `PublicCapabilityCatalogWireV1` parse the
separate public schemas. Structural decoding keeps exact number spellings and
whether optional fields were supplied. Operational conversion requires
canonical decimal graph versions and epochs, canonical nanosecond UTC decision
times, and valid operation scope. Catalog conversion checks unique capability
IDs and statuses against build and configuration, and canonical encoding sorts
entries and operation sets. Fixtures describe synthetic product inputs.

Both APIs return data only. Consumers must obtain fresh trusted time and user
authority, rederive at the effect boundary, and check the remaining dispatch,
lease and budget gates. The historical entitlement records and codecs retain
their existing behavior.

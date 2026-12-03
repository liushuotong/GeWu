# gewu-graph

Typed state graphs with deterministic BSP reduction, additive conditional routing,
waiting joins, parallel `GraphSend` activations and nested graphs. Existing
`StateGraph`, `NodeResult`, `GraphTool`, invocation and stream APIs remain available.

## Managed in-memory execution

`runtime::GraphRuntime` adds attempt records, bounded retries/backoff, deadlines,
cancellation, shared named-resource admission and output acceptance. Ordinary
builder nodes still receive only their state; `add_node_with_context` additionally
receives attempt identity, frozen handler configuration, scoped paths, cancellation,
bounded previous-attempt feedback and an observation sink.

- `NodePolicy::max_attempts` includes the first invocation and defaults to one.
- Only retryable execution/validation failures are retried. A valid negative
  verdict, such as `passed: false`, is normal output.
- `set_output_contract` binds a JSON pointer/schema and optional artifact checks.
  Custom validators implement `validation::OutputValidator`.
- Required outputs are checked before acceptance, including Send expansion.
  A Custom stream event is not a required output.
- Each sibling is accepted immediately; state is merged in deterministic task
  order only after the full superstep settles. Legacy stream ordering is retained.
- `GraphRuntime` and `store::memory::MemoryStore::default()` retain attempts, rejected candidates,
  validation receipts and events. Implicit invocation stores use transient retention
  so ordinary graphs do not accumulate historical state/input snapshots.
- Share an `AdmissionController` across runtimes to share execution capacity.
  Waiting/backoff and nested coordinators hold no worker slot. Resource keys are
  acquired together; unknown named keys have capacity one. Host limits may tighten,
  not relax, a registered plan's limits for those same keys.
- A handler that starts external resources must register an owned-resource cleanup
  hook. It must use identity-checked receipts, not kill arbitrary processes.
  Cancellation/timeouts wait for cleanup; failed cleanup quarantines capacity.
  Losing a data lease does not waive cleanup or permit stale output acceptance.

`NodeContext::observe` accepts a stable **source-event** ID. IDs are scoped to the
activation/attempt: repeated delivery of one source event is deduplicated, whereas
separate deltas for the same provider request are retained. Events are bounded to
64 KiB; large payloads belong in artifacts. Do not put credentials in configuration
or event payloads. The graph does not invent token counts or prices.

## Versioned plans

`graph::plan::GraphPlan` describes node/edge/join/routing definitions, output
contracts, policies and exported-port metadata. `BindingRegistry` supplies actual
handlers, routers, validators, cleanup and state schemas by name/version.
`validate_and_bind` rejects missing bindings, invalid references and unsupported
schema drafts. Initial and merged state are checked against the bound state schema.

The bound fingerprint includes the resolved plan, schemas, child manifests and
host-supplied executable build identity. Use a real frozen build hash for production,
not a mutable label. Anonymous closures remain valid for ordinary memory graphs;
they have no restorable code identity.

```sh
cargo run -p gewu-graph --example validated_workflow
cargo test -p gewu-graph --all-targets
cargo test -p gewu-graph --doc
```

The example is deterministic and prints `{"passed":false}`: this demonstrates a
valid report, not a scientific benchmark result.

## Artifacts and current boundary

Artifact paths are normalized and relative. Unix reads use descriptor-relative
`openat` with `NOFOLLOW` on every component, including the root; non-regular files
are rejected. Publication copies into a unique candidate directory, syncs bytes,
hashes the published files and uses an atomic no-replace rename. Receipts detect
missing/changed content on reuse. Unaccepted candidates may remain for diagnosis.
Filesystem ownership still matters: checksums detect corruption, not a malicious
owner with permission to rewrite the receipt and the artifact together.

**This layer provides the in-memory runtime.**
There is no bundled SQLite store, process-restart recovery, durable child/export
wakeup protocol, or invocation-scoped exclusion reservation yet. Export declarations
are binding metadata, not an operational cross-instance subscription API. Named
resource admission is not OS CPU/memory containment; hosts still own that enforcement.
The benchmark/Issue Hub and GeWu workflow-tool scheduling adapters have not migrated.
Do not deploy this milestone as the complete durable runtime.

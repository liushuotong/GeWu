# YAML workflows

Write a workflow once as readable YAML: review it in git, share it with a teammate,
or ask an agent to create and edit it. Compose agents and scripts, fan out parallel
analyses, join their outputs and bound review/revise rounds. Workflow Studio makes
that same definition and its actual execution inspectable.

There is one authoring format, `schema_version: 1`, and two node types:
`@basic_agent` and `@script`. Reliable execution supports the YAML experience:

```text
YAML/JSON -> strict check + resource resolution -> frozen execution package
          -> GraphPlan + BindingRegistry -> GraphRuntime + GraphStore
```

The `workflow` agent tool and `gewu workflow` CLI share the same typed operations
and server-owned service. The older JSON `workflow_start` tools remain compatible
and now use the same graph runtime. See [`gewu-graph`](../gewu-graph/README.md) for
the reusable runtime, store and binding contracts.

## Create and inspect in Workflow Studio

In Build mode, ask the agent to create a workflow/team. It writes the YAML and
companion scripts, calls `workflow apply` to save a revision, then `workflow show`
to reveal that exact target. Chat cards offer **Open workflow** and a separate,
explicit **Run workflow** action. Creating/showing a definition never runs it.

Studio is bundled under **PREVIEW → Plugins → Workflow Studio → Open…**; no
marketplace installation is needed. Its canvas supports pan/zoom/Fit, keyboard
selection and saved per-target view state. It shows blocked drafts, readiness,
checks/runs/cancel/resume, node settings, full prompts, bound inputs, review rounds,
public activity and accepted-output downloads. Hidden views pause inspection.
Progress counts accepted deliveries rather than estimating execution time.

Selection is validated against the exact revision/run before entering the next
chat turn. Edits still require the current head revision; selecting an old run
does not permit overwriting current source. Studio reopens only in sessions that
explicitly showed it. Completion notices open the exact run without executing it.

## Quickstart: no model calls

On **Linux**, from the repository root, start a configured GeWu server in this
workspace. This example uses Python scripts and makes no model requests:

```sh
gewu serve --ws-port 8420
gewu workflow describe
gewu workflow apply examples/workflows/review-loop.yaml --workflow-id review-loop --expected-revision 0
gewu workflow check-definition review-loop --revision 1
# Copy package_digest from the ready check above:
digest='<package_digest>'
gewu workflow run review-loop --revision 1 --run-id review-demo --expected-package-digest "$digest"
gewu workflow get review-demo
gewu workflow output review-demo publish result
```

Poll `get` until `succeeded`; the output decodes to `{"published":true}`. The
fixture revises draft 1, accepts draft 2, then runs a local assertion—not a real
publication. No-model does not mean arbitrary scripts are free or side-effect-free.

The recommended path is **apply → check-definition → run(revision, digest)**.
Creating/checking/showing never executes agents or scripts. Real agent workflows
such as `report.yaml` and `team.yaml` may incur provider charges when run.

CLI output is JSON; workflow errors exit nonzero with a structured error on
stdout, while connection errors go to stderr. The CLI never starts another host.
`--server` selects its WebSocket endpoint, `--workspace` a configured server root,
and `GEWU_SERVE_TOKEN` supplies authentication. `-` reads source from stdin.

`apply` takes a **server-workspace-relative** YAML path. Companion scripts and
selected files resolve relative to that file's directory on the server. Resources
must stay inside the selected workspace; they are not uploaded from the client.

For a one-shot run, `check <local-file>` and `submit <local-file> --run-id <id>`
read source text on the CLI client (`-` reads stdin). Their default resource base
is the file's parent; use `--base-dir` for differing client/server layouts. `check`
resolves resources without publishing a package or run. `submit` captures current
resources again: it does **not** promise to execute a previously checked digest.

## Define components and explicit data flow

```yaml
schema_version: 1
name: report
nodes:
  - id: write
    uses: "@basic_agent"
    with:
      prompt: Write report.md using write_file.
      tools: [write_file]
    outputs:
      report: {type: file, path: report.md, min_bytes: 1}
    policy: {max_attempts: 2, attempt_timeout_ms: 120000}
  - id: score
    uses: "@script"
    with: {interpreter: python3, script: score_report.py}
    inputs: {report: {from: write.report}}
    outputs: {result: {type: json}}
```

Only the two unversioned author names above are accepted. Internal component,
binding and package versions are execution identities, not extra YAML dialects.
Unknown fields, old experimental names/versions and unsafe paths fail before execution.
`describe --section definition|components|example|models` exposes one authoring
detail at a time, including safe model IDs but no provider credentials.

- Omitted edges chain nodes in declaration order. Explicit edges support
  fan-out and waiting joins. Edges schedule work; they **do not pass data**.
  Bind each required input to an existing upstream `node.output` explicitly.
- Agent model, effort, instructions, tools and selected skills are resolved and
  frozen. Omitted tools use the base profile's allowed tools; an explicit list
  replaces that selection. Worker agents cannot delegate or invoke workflows.
- Outputs are `text`, `json` (optional pointer/schema) or confined `file`
  snapshots. Delivery validation gates acceptance; downstream scoring does not.
  A negative score such as `{"passed":false}` is a valid result, not a failure.
- Scripts receive JSON stdin with accepted inputs and exact origin
  receipts, and must emit one JSON value on stdout; diagnostics belong on stderr.
  Optional node `validation` scripts receive `{schema_version,candidate,work_dir}`
  and return `{valid,violations}`. Only retryable delivery/execution failures
  consume another attempt under the node policy.
- Worker file tools see attempt-local staged inputs, not the host checkout.
  Large tool results are spooled under that attempt's `.gewu-truncation/`, so
  explicitly granted `read_file`/`grep` tools can continue reading them.

See the [report](../examples/workflows/report.yaml),
[parallel review team](../examples/workflows/team.yaml) and zero-model
[review loop](../examples/workflows/review-loop.yaml) examples.

## Authoring fields and defaults

`describe --section definition` and `--section components` generate schemas from
the executable types. Use them for exact structure; the constraints below also
apply during compilation. YAML and JSON source have the same contract. Duplicate
keys, custom tags, merge keys, multiple documents and excessive alias expansion
are rejected.

| Workflow field | Contract / default |
| --- | --- |
| `schema_version` | Required, exactly `1`; supports DAGs, loops and sources |
| `name`, `nodes` | Nonempty name ≤200 bytes; 1–128 nodes |
| `entry` | First declared node by default; every node must be reachable |
| `edges` | Omitted: chain declaration order. Explicit list replaces that chain |
| `timeout_ms` | 1,800,000 by default; positive, at most 7,200,000 (two hours) |
| `max_steps` | 1,000 by default; 1–10,000 runtime supersteps, including loop control |
| `loops`, `sources` | Empty by default; definitions below |

Node `id` is a unique 1–64 character identifier (letters, digits, `_`, `-`);
`__gewu_loop_` is host-reserved. `uses` and `with` are required. `inputs` and
`outputs` default to empty maps; `validation` is optional. Input keys `sources`
and `_loop` are host-owned and cannot be declared, even on nodes not using them.

| `with` field | `@basic_agent` | `@script` |
| --- | --- | --- |
| `prompt` | Required, nonempty, ≤64 KiB | Not accepted |
| `base` | `build` by default | Not accepted |
| `instructions` | Optional extension to base instructions | Not accepted |
| `model`, `effort` | Optional; resolved from host defaults at check | Not accepted |
| `tools` | Omitted: base-profile defaults; `[]`: none; explicit list must be permitted by base | Not accepted |
| `skills` | Empty list by default; named host skills frozen with companions | Not accepted |
| `interpreter`, `script` | Not accepted | Required: executable absolute interpreter/PATH command and normalized relative UTF-8 script |
| `args` | Not accepted | Empty by default; ≤64 NUL-free argv entries, not shell text |
| `sources` | Empty by default; must explicitly allow `read_file` or `grep` when selected | Empty by default |

There is no environment/container selector. Script nodes and custom validators
require Linux; `describe --section components` and Studio advertise capabilities.
Script source is ≤1 MiB; stdout is ≤1 MiB and must contain exactly one JSON value.
Agent text is ≤1 MiB; combined accepted node data is ≤2 MiB. Use file ports for
larger payloads. Script imports, installed packages, external data/services and
OS environment are **not** frozen by capturing the script and interpreter.

At most 16 output ports per node:

- `{type: text}` publishes the agent text or JSON-rendered script result.
- `{type: json, pointer: /result, schema: {...}}` selects a JSON value. Pointer
  defaults to the root; schema is optional. Agent text must parse as JSON.
- `{type: file, path: report.md, min_bytes: 1, max_bytes: 65536}` publishes a
  confined regular-file snapshot. Minimum defaults to 0, maximum to 32 MiB and
  cannot exceed 128 MiB. An optional schema validates JSON file content. Symlinks,
  absolute paths and `..` segments are rejected. Schema references must be local
  fragments; supported drafts are 4/6/7/2019-09/2020-12 (7 by default).

An ordinary script receives `{"schema_version":1,"inputs":{...}}`. A scalar input
is `{value, origin}`; a file input is `{path, bytes, sha256, origin}` with a staged
read-only copy. `origin` identifies run, activation, attempt, token and port.
Write declared file outputs relative to the attempt working directory. Validation
receives `{schema_version,candidate,work_dir}` and returns
`{"valid":true,"violations":[]}`. A rejection uses `false` with violations shaped
as `{code, path, message, retryable}`; a nonempty list is required. Validation
sources use the same interpreter/script/args fields; they do not stage additional
`sources` themselves. A validator is not a downstream score: it gates acceptance.

### Delivery policy

Omitted policy defaults to one attempt, except a loop reviewer gets three.
A declared policy (including `{}`) uses its own defaults, not the reviewer override.

| `policy` field | Default / constraint |
| --- | --- |
| `max_attempts` | 1; 1–8, including the initial attempt |
| `backoff_ms`, `max_backoff_ms` | 0 / 30,000; initial backoff cannot exceed the cap |
| `attempt_timeout_ms` | Optional per-attempt execution deadline |
| `total_timeout_ms` | Optional admitted execution/retry budget; excludes admission waiting |
| `queue_timeout_ms` | Optional admission budget; otherwise derived from configured execution budget |
| `cleanup_timeout_ms` | 10,000; 1–60,000 |

Declared attempt/total/queue deadlines must be positive and ≤two hours; the run
deadline still caps them. Only retryable errors spend another attempt. Runtime
`resources`/`reservations` are not authoring fields. Cleanup failures block reuse
of owned capacity rather than letting a replacement race still-running work.

## Save and run an exact revision

```sh
gewu workflow apply examples/workflows/report.yaml --workflow-id report --expected-revision 0
gewu workflow definition report --revision 1
gewu workflow check-definition report --revision 1
# Use package_digest from that successful check:
gewu workflow run report --revision 1 --run-id report-v1 --expected-package-digest <digest>
```

`apply` saves an immutable source revision without executing it. Zero creates a
definition; edits require the current head revision. Identical retries return
the same revision, while stale edits return `REVISION_CONFLICT`. `preview` checks
structure without reading resources. `check_definition` distinguishes a valid
draft from a runnable package and reports concrete field/resource diagnostics.

Source revisions freeze YAML, not external files. Every run freezes its resolved
scripts, prompts, skill bytes/permissions, tool schemas/settings, model request
and endpoint identity, interpreter and executable build. `run` requires the exact
checked digest; drift returns `PACKAGE_CHANGED`. Repeating a run ID with the same
source returns the original run; conflicting source/ownership is rejected.

## Bounded review and selected sources

Declare bounded sequential review loops in the same YAML v1:

```yaml
loops:
  - id: peer-review
    body: [report, review]
    max_rounds: 3
    candidate: {from: report.candidate}
    review: {from: review.decision}
```

Bodies contain 2–8 consecutively connected nodes; `max_rounds` is 1–8. The reviewer
must consume that candidate and emit exactly `{decision,feedback,issues}`.
`decision` is `accept` or `revise`; `revise` requires a blocking issue and `accept`
cannot contain one. Prior candidate/feedback arrive under reserved `inputs._loop`.
A final `revise` fails with `LOOP_LIMIT_REACHED`; downstream publication waits for
acceptance. Delivery `max_attempts` is distinct from semantic `max_rounds`, and
neither resets the run's global budgets.

Declare `sources: {code: {files: [src/example.rs]}}` and attach
`sources: [code]` in a component's `with` block. Checks freeze bounded UTF-8 bytes
and hashes; execution stages them read-only under `inputs/sources/code`. Files
are relative to the YAML resource base. Each bundle lists 1–128 explicit files
(no globs), each ≤1 MiB, total ≤8 MiB. Symlinks, path escapes, non-UTF-8/NUL-containing
files and unconsumed bundles are rejected. Folder names are not a content policy;
the author chooses appropriate evidence. A subset proves nothing about omitted files.

### Six-node team

The shipped [team.yaml](../examples/workflows/team.yaml) composes the same two node
types without another runner or component:

```text
        analyst_a ─┐
start ─┤          ├─ report → review → score
        analyst_b ─┘     ↑       │
                         └─revise┘
```

The start script supplies a task; two agents analyze it in parallel. The joined
reporter writes a file, the reviewer reads that accepted candidate and may request
bounded revisions. Only acceptance releases the score script. Scoring checks a
fixture criterion, not scientific correctness or publication. Real reviewers may
accept round one; only deterministic test providers force revise/accept sequences.

## Inspection, cancellation and recovery

`list`, `get`, `inspect-node`, `events`, `transcript`, `read-node-text`,
`trace-output` and `output` are bounded read operations. Trace references are
server-issued and attempt-scoped; public activity excludes private model
reasoning and redacts credentials before storage. Large text/artifacts use
base64 chunks with byte cursors and size/hash metadata, not browser links to
host-local paths. Inspection does not start or resume execution.

Output windows are at most 256 KiB. File downloads return receipt-verified private
snapshot bytes, not unchecked disk ranges. The host caches at most 128 MiB/128
snapshots, serializes fills and safely re-verifies after eviction. File metadata
changes invalidate snapshots; metadata collisions cannot change their private
verified bytes. Reading one port attests that port, not unrelated artifacts.
Full receipt checks still run on reuse, staging and resume.

Errors contain `code`, `path`, `message`, `retryable` and `suggested_fix`. Common
authoring errors include `PARSE_ERROR`, `UNSUPPORTED_VERSION`, `UNKNOWN_COMPONENT`,
`INVALID_INPUT`, `INVALID_LOOP` and `INVALID_SOURCE`; fix the named field and check
again. `RESOURCE_UNAVAILABLE` names a missing/disallowed resource.
`PACKAGE_CHANGED` requires rechecking and approving the new digest, not silently
retrying the old approval. `SCRIPT_EXECUTION` is a script failure;
`VALIDATION_PROTOCOL` means a custom validator returned a malformed verdict.
`LOOP_REVIEW_INVALID` retries delivery within policy; `LOOP_LIMIT_REACHED` ends the
semantic loop unsuccessfully. Runtime success is not an evidence-quality verdict.

`cancel` drains owned work; after a crash, `resume` reuses the original package,
accepted outputs, deadlines and attempt budgets. Retain both the database and
the sibling `workflow-runs/` directory: the database alone does not back up file
outputs. Resume requires the original executable build and compatible frozen
bindings. Changed process identity is never blindly signaled. Interrupted
shell-capable agents refuse automatic replacement when effects cannot be
reconciled; no exactly-once promise is made for external side effects.

Old experimental schema-2 YAML and old component aliases are not automatically
migrated. Preserve their original binary/database/artifacts to inspect or resume
with that build; edit source explicitly for this contract. Never reset a database
or rewrite checksummed migrations to make an incompatible run appear resumable.

Completed runs persist one notice for their initiating session and replay unread
notices on reconnect, without starting another model turn. Headless submissions
without a session have no invented recipient. GraphStore owns execution status;
`running:false` means no driver is active, so inspect the saved error before
resuming. `succeeded` means configured execution/delivery checks passed, not that
the report is scientifically correct.

The host defaults to four shared workers; configure
`"workflows": {"max_concurrency": 8}` (1–16) to change that budget. Source is capped
at 256 KiB, definitions at 128 nodes, attempts at 8 and run duration at two hours.
YAML topology is static; loop bodies are sequential, non-nested and disjoint.
Dynamic fan-out, nested reusable YAML workflows, cross-instance exports, containers,
arbitrary component registration and MCP/plugin node adapters are not implemented.
Only run trusted YAML/scripts:
path confinement is not an OS sandbox, and external environments are not
hermetically packaged.

# YAML workflows

Complex agent workflows are definitions, not a new scheduler or plugin package:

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

## Start with a check

Start a configured GeWu server in the workspace containing the definition:

```sh
gewu serve --ws-port 8420
gewu workflow describe
gewu workflow describe --section components
gewu workflow check examples/workflows/report.yaml
gewu workflow submit examples/workflows/report.yaml --run-id report-1
gewu workflow get report-1
gewu workflow output report-1 score result
```

`check` resolves resources but starts no agents, scripts or runs and publishes
no artifacts. `submit` executes configured agents and may incur provider charges.
CLI output is JSON; workflow errors exit nonzero with a structured error on
stdout, while connection errors go to stderr. The CLI never starts another host.
`--server` selects its WebSocket endpoint, `--workspace` a configured server root,
and `GEWU_SERVE_TOKEN` supplies authentication. `-` reads source from stdin.

Companion scripts and selected files are resolved on the **server**. A file's
parent is the default resource base; use `--base-dir` when client/server layouts
differ. Resources must stay inside the selected workspace.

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
    uses: "@evaluation"
    with: {interpreter: python3, script: score_report.py}
    inputs: {report: {from: write.report}}
    outputs: {result: {type: json}}
```

`@basic_agent` and `@evaluation` resolve to version 1 component implementations;
authoring schema version 2 does not change those component versions. Unknown
fields, component versions, bindings and unsafe paths fail before execution.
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
- Evaluation scripts receive JSON stdin with accepted inputs and exact origin
  receipts, and must emit one JSON value on stdout; diagnostics belong on stderr.
  Optional node `validation` scripts receive `{schema_version,candidate,work_dir}`
  and return `{valid,violations}`. Only retryable delivery/execution failures
  consume another attempt under the node policy.
- Worker file tools see attempt-local staged inputs, not the host checkout.
  Large tool results are spooled under that attempt's `.gewu-truncation/`, so
  explicitly granted `read_file`/`grep` tools can continue reading them.

See the portable [report](../examples/workflows/report.yaml),
[parallel team](../examples/workflows/team.yaml) and deterministic
[review loop](../examples/workflows/review-loop.yaml) examples.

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

Authoring version 2 adds explicit sequential review loops:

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

Version 2 can also declare `sources: {code: {files: [src/example.rs]}}` and attach
`sources: [code]` in a component's `with` block. Checks freeze bounded UTF-8 bytes
and hashes; execution stages them read-only under `inputs/sources/code`. Files
are relative to the YAML resource base. Symlinks, generated records and unconsumed
bundles are rejected. A selected subset is not evidence about omitted files.

## Inspection, cancellation and recovery

`list`, `get`, `inspect-node`, `events`, `transcript`, `read-node-text`,
`trace-output` and `output` are bounded read operations. Trace references are
server-issued and attempt-scoped; public activity excludes private model
reasoning and redacts credentials before storage. Large text/artifacts use
base64 chunks with byte cursors and size/hash metadata, not browser links to
host-local paths. Inspection does not start or resume execution.

`cancel` drains owned work; after a crash, `resume` reuses the original package,
accepted outputs, deadlines and attempt budgets. Retain both the database and
the sibling `workflow-runs/` directory: the database alone does not back up file
outputs. Resume requires the original executable build and compatible frozen
bindings. Changed process identity is never blindly signaled. Interrupted
shell-capable agents refuse automatic replacement when effects cannot be
reconciled; no exactly-once promise is made for external side effects.

Completed runs persist one notice for their initiating session and replay unread
notices on reconnect, without starting another model turn. Headless submissions
without a session have no invented recipient. GraphStore owns execution status;
`running:false` means no driver is active, so inspect the saved error before
resuming. `succeeded` means configured execution/delivery checks passed, not that
the report is scientifically correct.

The host defaults to four shared workers; configure
`"workflows": {"max_concurrency": 8}` (1–16) to change that budget. Source is capped
at 256 KiB, definitions at 128 nodes, attempts at 8 and run duration at two hours.
General feedback loops, containers, arbitrary component registration and
MCP/plugin node adapters are not implemented. Only run trusted YAML/scripts:
path confinement is not an OS sandbox, and external environments are not
hermetically packaged.

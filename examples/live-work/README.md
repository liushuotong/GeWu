# Live Work: fix, background, review — then let the agent finish

A small, deliberately broken CSV → HTML project, not a pre-solved demo.
`report.py` splits physical lines and commas instead of parsing CSV records.
Quoted commas and embedded newlines fail real acceptance tests; Unicode and
HTML escaping must remain correct. Repair the parser, **not the tests/input**.

## Reproducible browser case

From the repository root, with Rust 1.96.0, Node 24, Python 3.11+, and Chromium:

```bash
cargo +1.96.0 build -p gewu --locked
npm --prefix gewu-gui/tests/browser ci
cd gewu-gui/tests/browser
npx playwright install chromium
cd ../../..
GEWU_BIN="$PWD/target/debug/gewu" npm --prefix gewu-gui/tests/browser test -- live-work-case.spec.mjs
```

The last line is the runnable case. The fixture uses a private workspace,
database, HOME and ephemeral ports, and cleans up its own processes/files.
Only provider decisions and a bounded CI-only provider-stream observation gate
are scripted. File reads/edits, failing/passing tests, Bash processes, child
agents, notifications and the HTML preview use the real application.

The case proves:

1. Real acceptance fails for the quoting bug; EditFile repairs the parser.
2. Acceptance captures code/tests/input and prints `DEMO_GATE_READY`.
3. **Move to background** releases the wait without changing the process PID
   or executing the command twice.
4. An independent `explore` child actually reads the source, tests, baseline
   failure log and captured manifest. Its public output can be followed.
5. Completion arrives while another conversation is selected and automatically
   resumes the owning agent. It reads job output and the final artifacts, then
   summarizes them without a second user prompt.
6. The generated report opens through Files → Preview and contains the correct
   quoted/Unicode cells, with script-like input escaped as text.
7. Clicking the notice, inspecting output and previewing the report add no model
   calls beyond the automatic continuation.

There is also a temporary input-drift probe after capture: the frozen candidate
still passes and its digest is **not** the changed working file's digest. The
fixture restores the input afterward. This proves snapshot identity, not that
later edits passed earlier tests. Existing output/record overwrite is rejected.
Successful runs save `review.png` and `report.png` under Playwright's ignored
`test-results/` directory.

## Try the same case with your own provider

Build this branch and use a fresh copy, keeping the checked-in exercise intact:

```bash
export GEWU_BIN="$PWD/target/debug/gewu"
WORKSPACE=$(mktemp -d "$PWD/target/live-work.XXXXXX")
cp examples/live-work/{report.py,test_report.py,input.csv,acceptance.py} "$WORKSPACE/"
printf 'Workspace: %s\n' "$WORKSPACE"
cd "$WORKSPACE"
"$GEWU_BIN" --llm-config /absolute/path/to/your/config.jsonc
```

Use a configured provider as described in the main README. This starts a local
matched server/GUI; choose unused ports if another instance is running. In Build,
send:

```text
Read this CSV report project. Reproduce its real acceptance failure with:
  set -o pipefail; python3 acceptance.py --output baseline.html 2>&1 | tee baseline.log
Fix only report.py's CSV parsing using the standard library. Preserve tests/input.
Then start this command in the foreground (I will click Move to background):
  set -o pipefail; python3 acceptance.py --wait-for release --output report.html 2>&1 | tee acceptance.log
After handoff, delegate an independent explore reviewer to read report.py,
test_report.py, baseline.log and report.acceptance.json. Do not edit in review.
Distinguish code review from a completed acceptance result. Do not poll or sleep
for completion. If no useful work remains, finish your response; completion will
resume you automatically. When notified, read the Bash result, report.acceptance.json
and report.html, then give a final summary grounded in those artifacts.
```

Expand the tool group if needed, click **Move to background**, then **View
subagent**. When review is finished, switch conversations and release the
explicit demo gate from a second terminal:

```bash
touch /absolute/printed/workspace/path/release
```

The gate expires after **120 seconds**; it is labeled demo synchronization,
not simulated test runtime. Normal acceptance has no gate:

```bash
python3 acceptance.py --output report.html
```

Click the completion notice → inspect output → close the inspector → Files →
Refresh files → right-click `report.html` → Preview. The agent should return
automatically to inspect and summarize the artifacts; no follow-up prompt is
needed. This makes additional model calls. Explicit Stop or closing the session
tab pauses continuation; switching conversations does not. Real-model choices may differ;
the automated fixture result is not a claim that a particular live provider ran.

## Artifact contract

- Acceptance freezes `report.py`, `test_report.py` and `input.csv` before the
  gate, and runs four named unittest checks plus the CLI export on that snapshot.
- `report.acceptance.json` records `captured`/`failed`/`passed`, each input's
  SHA-256, the combined snapshot SHA-256, test IDs, and the final report SHA-256.
  Combined hashing concatenates, in that file order, UTF-8 filename, NUL,
  decimal byte length, NUL, and raw bytes. A passed snapshot is not a claim about
  edits made after capture.
- Existing reports/records are never overwritten. For another attempt choose
  a fresh `--output`, such as `report-2.html`. Failed baseline evidence remains.
- Stop the demo instance when finished; its graceful shutdown drains held jobs.
  Generated results stay in the copied workspace for inspection. The script's
  temporary snapshot is not a durable execution/recovery database.

For lifetimes, limits and protocol details, see [Live Work](../../docs/live-work.md).

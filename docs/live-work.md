# Live Work

Background Bash, inspectable delegation, and actionable in-app completion.
Start with the [runnable fix/test/review case](../examples/live-work/README.md).

## Use

- `bash({"command":"…","run_in_background":true})` returns an owned `job_id`.
- A running managed foreground Bash offers **Move to background**. It promotes
  the same execution, readers and output; it does not run the command again.
  Other calls in the same batch may still block that batch.
- **Bash job output** reads stdout/stderr and status. **Stop job** requests
  cancellation and waits for owned cleanup; repeated stops are safe.
- **View subagent** / **Subagents** opens read-only saved history and, while an
  ordinary task runs, a bounded public live window. Closing it never stops or
  resumes the child. An intentional task resume must belong to its parent;
  concurrent resumes are rejected. Ordinary session activation cannot bypass
  that ownership boundary.
- Completion notices show success, failure, timeout or neutral cancellation,
  even when another open conversation is selected. Click to select/reopen the
  owner and inspect output. Notifications, reads and job stops do not call a model.

Agent completion is passive: an active agent may consume it at its next normal
model boundary. An idle/paused agent is not automatically resumed. `task` remains
synchronous; this feature is not an asynchronous task scheduler.

## Lifetimes and permissions

| Action | Effect |
| --- | --- |
| Switch conversation / disconnect browser | Server-owned work continues. |
| Close session tab | Stops its current turn, closes the view, **keeps history**; already-backgrounded jobs continue. |
| Stop conversation | Cancels foreground/child work, not promoted jobs. Original execution links remain. |
| Close inspector | Closes observation only. |
| Delete session explicitly | Cleans jobs in its subtree before deleting stored history. Cleanup failure prevents deletion. |
| Graceful server shutdown | Cancels/drains owned jobs. |
| Server restart | No Bash adoption/recovery. Old job links explicitly show unavailable; they are not success results. |

Reload/reconnect restores this browser tab's open views and active selection,
not every saved conversation. Open-view state is endpoint-scoped sessionStorage;
a first visit (or unavailable storage after reload) opens only the newest saved
session. **Session history** opens other conversations on demand. Closing a view
does not delete its history or change another browser's open views.

Background admission/detach/kill are enabled for server-hosted Build/General and
eligible config-defined profiles, not Plan, safe-mode Explore, embedded CLI
Bash or durable workflow component agents. Plan still permits ordinary foreground
Bash, preserving its existing policy; new background/kill operations are refused.
Owner-scoped output reads are allowed. GUI controls and model routes enforce the
resolved mode permission without locking the busy agent.

Missing foreground timeout means 120 seconds. Preset background without an
explicit timeout has no deadline. Promotion removes only the implicit foreground
deadline; an explicit millisecond deadline, including zero, is never restarted.
Unrepresentable deadlines are rejected before spawning.

## Bounds and honest failure

- At most **3 active background jobs/session**, **32 host-wide**.
- Retain at most **32 settled terminal jobs/session**, **64 host-wide**, evicting
  oldest terminal records, never live/quarantined jobs.
- Capture **256 KiB per stream** for preset background; promoted foreground
  keeps its initial **1 MiB per stream**. Readers continue draining after the cap.
- Model output pages default to **16 KiB**, cap at **64 KiB**, and use stable,
  redacted UTF-8 byte cursors. Output clipping, drain errors and process failure
  are distinct; inspect both streams and error metadata.
- Sensitive JSON fields are redacted before output is paged or wrapped for a
  model. JSON-like objects are buffered until parseable; incomplete/malformed
  objects (including capture-clipped objects) are withheld rather than exposed
  as plaintext. Ordinary text and bracketed progress logs still stream.
- Failed cleanup reports `cleanup_pending: true`, retains the actual owned
  scope and its admission capacity, and allows Stop job to retry. A cancellation
  request is not proof that the process stopped.
- Admission includes work still being spawned; spawn/identity I/O does not hold
  manager metadata locks. Deletion/shutdown also cancels and drains admitted
  spawns, or reports unresolved cleanup rather than forgetting them.
- Cleanup retries require the original in-memory process identity proof. An
  unverifiable/recycled identity stays quarantined; neither retry nor Drop
  sweeps a retired numeric session. This is not durable Bash recovery.
- Child history pages are bounded by rows and **4 MiB** of message payload;
  oversized messages get explicit placeholders. Live windows are bounded by
  event count/bytes, carry invocation identity/sequence and disclose clipping.
  They contain public text/tool labels, not private reasoning or complete live
  tool argument/result streams. Saved media is noted but omitted from this
  text-only child view; detailed saved text remains readable.

Recorded child profile/model are stored metadata, not a reconstructed per-attempt
ledger. Missing metadata is unknown. Interrupted saved tool calls are repaired
only on intentional resume, not by observation. History with no active invocation
is never presented as proof of a successful terminal outcome.

Linux process ownership is verified; macOS parity is not claimed here. Arbitrary
daemon escape, durable Bash/log recovery, OS notifications, automatic repair and
idle continuation are outside this feature.

## Notification recovery and wire boundary

The manager commits authoritative state before publishing compact `BashCompleted`
hints. Subscribers receive no command/output bodies in these hints. Retained
summaries are included in `SessionSnapshot.bash_jobs`; broadcast lag reconciles
from that same manager instead of silently dropping completion. Process output
and repeated notification history are not accumulated in `LiveTurn.frames`.
The post-result observer handoff reconciles these summaries even when transcript
replacement is skipped, so a job finishing during the handoff still notifies.

Other open conversations receive immediate in-app notices. Closed/disconnected
owners reconcile when reopened/reconnected, **within host retention**. The browser
deduplicates endpoint + owner + job using a bounded sessionStorage set with an
in-memory fallback; this is not an exactly-once/durable delivery guarantee.

Old saved messages without execution links remain readable. Host `invocation_id`
is separate from provider `tool_call_id`; links/control never fall back to an
unrelated same-name invocation. New public Rust fields/event variants are source
changes. Use matched server/client/GUI versions: older clients may reject unknown
wire events. No speculative mixed-version negotiation is included.

Example scoped requests (replace IDs with those returned by your session):

```json
{"id":1,"op":"list_bash_jobs","session_id":"owner-session"}
{"id":2,"op":"bash_detach","session_id":"owner-session","invocation_id":"host-invocation"}
{"id":3,"op":"observe","session_id":"owner-session","query":{"kind":"bash","job_id":"owned-job","stderr":false,"cursor":0,"stop":false}}
{"id":4,"op":"observe","session_id":"owner-session","query":{"kind":"subagents","cursor":null}}
{"id":5,"op":"observe","session_id":"owner-session","query":{"kind":"subagent","child_session_id":"child-session","cursor":null}}
{"id":6,"op":"observe","session_id":"owner-session","query":{"kind":"subagent_live","child_session_id":"child-session"}}
```

These reads do not activate a child session. The GUI polls only an open, visible
detail with one current read in flight; live child polling does not repeatedly
download saved history. The client correlates Ready/errors and routes unrelated
replies while buffering a bounded acknowledgement window; overflow requires
reconnect and authoritative reconciliation.

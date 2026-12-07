# Session navigation and optional titles

Sessions remain grouped by workspace. Within a group, the most recently active
conversation comes first. A group shows eight recent sessions and, if older,
the currently selected session. **Show more / Show less** reveals the rest.
This is independent of collapsing the whole workspace header. Saved sessions
restore when the app reconnects. **Close session still deletes that conversation
from storage**; this feature does not add a history picker or view-only close.

New submissions and completed turns update activity. Merely reading a conversation,
refreshing the page or receiving a title does not. Numeric persisted activity
restores ordering on reconnect; viewing a session does not write a new timestamp.
Stored message times have second precision; equal-time conversations use stable
session-ID ordering.

On desktop, drag the sessions sidebar's right edge, or focus its separator and use
Left/Right arrows (24 px steps). The default is 280 px, bounded to 200–560 px and
the space remaining beside the visible right dock and conversation. Collapse
keeps the chosen width without reserving its column. Narrow screens retain the
existing overlay, without a resize handle. Canvas focus retains its own layout.
Widths and group expansion are local browser preferences, not account settings.

## Optional automatic titles

Without a title, existing prompt/short-ID labels continue working. To generate a
short title after a new conversation's initial text request succeeds, select an
existing model from your catalog:

```jsonc
{
  "title_model": "my-endpoint/small-model"
}
```

`gewu serve --title-model my-endpoint/small-model` overrides the file setting.
Set `title_model` to `"off"` (or pass `--title-model off`) to disable requests.
When neither is specified, GeWu uses a catalog entry whose final segment is
`title`, but only if exactly one exists. An absent or ambiguous alias means **no
title request**; GeWu never guesses the cheapest model or substitutes the main one.
An explicit unknown selector is a configuration error.

For an automatic alias, an entry in an existing endpoint can use:

```jsonc
"title": {
  "provider": "openai-compatible",
  "model": "YOUR_SMALL_MODEL_API_ID"
}
```

The normal answer finishes before title generation. The host makes at most one
attempt per session, with a 30-second deadline covering connection and streaming.
Only the first user text is sent: registered credentials are redacted, then the
text is limited to 2,048 characters. Conversation history, plugin selection
context, tool output and attachment payloads are not included. This is not a
general detector for arbitrary sensitive text: disable titles if the prompt must
not be sent to a separate model.

Titles are plain, escaped, single-line labels up to 80 characters, persisted as
session metadata. Failures leave the original label and are not retried on later
turns. Stop, a failed initial request, background auto-resume, replay and existing
conversations do not trigger backfill. A delayed title never creates a message,
announces completion, reorders/focuses a conversation or resumes an agent.
Deleting a session fences out its pending title, including if the ID is reused.

Title requests are additional provider calls, not agent turns; their usage is not
added to the conversation's token meter. Choose the provider/model accordingly.
There is no manual rename, regenerate or cross-device preference sync in this
feature. Existing deletion and cancellation rules are unchanged.

## Reproduce the complete case without credentials

Build the binary, install the existing browser test dependencies, then run:

```sh
cargo build --workspace --locked
npm --prefix gewu-gui/tests/browser ci
npm --prefix gewu-gui/tests/browser test -- session-sidebar.spec.mjs session-ux.spec.mjs
```

These tests start isolated local services with a scripted provider and disposable
databases. They create saved conversations in two workspaces, exercise sorting,
fold counts, the old active row, width/keyboard controls and reload. A title is
held while another turn completes and a draft is typed, then released: the label
changes without replacing the transcript or modifying saved messages. Refresh
retains the same title; closing deletes the conversation as before, and `off`
makes no title calls. No running personal service or paid model is used.

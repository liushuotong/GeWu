# gewu-gui

Browser-based GUI for a GeWu server (`gewu-server serve`), built on the
[`gewu-client`](../gewu-client/README.md) library.

> Tip: `cargo run -p gewu` starts the server and this GUI together in one
> process and opens the browser — no need to run the two commands below by
> hand. Use them when you want the pieces split across machines or terminals.

Start a server first:

```bash
cargo run -p gewu-server -- serve
```

Then launch the GUI and open <http://127.0.0.1:8430>:

```bash
cargo run -p gewu-gui
# or open the browser automatically
cargo run -p gewu-gui -- --open
```

The GUI is a stateful proxy, not a separate agent runtime. It opens its own
upstream connections to `gewu-server` and serves a single-page app to the
browser, so the server does not need to be exposed to every browser.

## Options

| Flag | Default | Description |
|------|---------|-------------|
| `--host` | `127.0.0.1` | Host the GUI's HTTP/WebSocket listener binds to; use `0.0.0.0` for remote browsers |
| `--port` | `8430` | Port for the GUI's HTTP and WebSocket listener |
| `--server` | `ws://127.0.0.1:8420` | Upstream server: `ws://`, `wss://`, or `tcp://host:port` (also `GEWU_SERVER`) |
| `--server-http` | `http://127.0.0.1:8422` | Upstream HTTP file-download endpoint (also `GEWU_SERVER_HTTP`) |
| `--token` | — | Shared token required from browsers (also `GEWU_GUI_TOKEN`) |
| `--allow-anonymous` | off | Permit a non-loopback bind without a token |
| `--open` | off | Open the GUI in the default browser after starting |
| `--log-level` | `info` | `error`, `warn`, `info`, `debug`, or `trace` |

A bare `host:port` in `--server` is treated as TCP.

## Remote access

The browser only needs to reach the GUI port. The upstream server connection
is made by `gewu-gui`.

```bash
# on the machine running the agent
cargo run -p gewu-server -- serve

# expose the GUI to the network, protected by a token
cargo run -p gewu-gui -- --host 0.0.0.0 --token "$(openssl rand -hex 16)"
```

The first browser frame must then carry the token; the page asks for it and
remembers it in `localStorage`. Wrong tokens are rejected with `unauthorized`
and the socket is closed. Supplying a token on a loopback bind is allowed but
optional.

**`gewu-gui` runs an agent with tool access.** A browser that passes the token
— or any browser at all when `--allow-anonymous` is used off-loopback — can
run shell commands on the GUI's machine. Bind to loopback unless you have a
reverse proxy, TLS, and a strong token.

File uploads (picker or drag-and-drop) are part of the same surface: they
write into the upstream server's working-directory root, capped at 50 MB per
file, with traversal names sanitized and existing files overwritten.

Downloads use a separate HTTP path because a browser download cannot carry the
WebSocket auth frame. Right-clicking a file or folder in the tree offers
**Download…**; the GUI mints a 120-second ticket and returns a same-origin
`/download/<ticket>` URL. The browser never sees the GUI or server token in a
URL. The GUI streams the file (or folder ZIP) from the upstream endpoint
configured with `--server-http`, attaching the server token as a bearer
credential when one is configured.

## Sessions

Running turns belong to the upstream server, not the browser connection.
Closing or refreshing the browser detaches without interrupting work; opening
the GUI again restores the saved transcript and subscribes to active turns.
Stop explicitly cancels a turn. Closing a session stops its current turn and
closes its view, **keeping its saved history**. Turns do not survive an
agent-server restart.

Active-turn reconnect history is limited to 16 MiB; exceeding it cancels the
turn. Turns also have a one-hour execution limit. These are currently fixed
server safeguards, not configurable options.

Reload restores this browser tab's open views and selected conversation, not
every saved session. A fresh browser tab opens the newest conversation; the
history icon beside **Open workspace** lists only closed conversations, with the
workspace each belongs to, and reopens them there. History is loaded on focus,
not for every sidebar row. Open views use endpoint-keyed
`sessionStorage`; this is not cross-device or guaranteed browser-restart restore.
Name an empty conversation to keep it in saved history; an unnamed view with
only a transient plugin-inventory binding may be omitted on reload.

Groups sort by server-recorded activity, not viewing or renaming. They show five
recent open views plus an older selected session. **Show more** reveals five more
at a time; **Show less**, or clicking the already selected session again, returns
to the compact list. Saved timestamps retain second precision and stable
session-ID ties. Labels use a saved title, the first user prompt, the short
session id, or `new`. A running turn can keep streaming while you work elsewhere.
**Open workspace** at the top of the left sidebar opens the workspace picker;
choosing a directory starts a fresh session there. Each workspace header also
has a compose icon for a new session in that workspace. `×` closes a view without
deleting it, and it stays closed after reload.

Right-click a workspace/session, use its `⋯` button, or press Shift+F10 to open
the same actions. **Rename** saves a display name on the server; it never changes
a workspace ID, moves a directory or modifies the transcript. Names accept
1–80 Unicode characters without control characters. Even an empty named session
can be restored. A manual name always wins over a pending automatic title.
Subagent sessions are not listed independently; they belong to their parent.

The left sessions sidebar and the right files sidebar collapse independently
with an animated transition. When the sessions sidebar is collapsed, the brand
icon floats in the top-left corner; hovering or focusing it reveals
**Open sidebar**. The files sidebar starts hidden and its floating control
reopens it. On narrow screens both sidebars become overlay drawers with a
clickable scrim, and `Esc` closes an open drawer.

Drag the sessions divider or use its Left/Right keys (24px steps) to resize it
from the default 280px within 200–560px and the available space. Width and group
expansion are remembered in this browser, not synchronized across devices.

Automatic titles use the **server's default model**, without configuring a
separate small model. Disable them with `"title_model": "off"` or
`gewu serve --title-model off`; the CLI overrides the file. Legacy model
selectors remain loadable but warn and use the default model.
After the initial text request succeeds, one additional provider call sends only
its first 2,048 characters after registered-credential redaction, never history
or attachments. This is not general sensitive-text detection. The one attempt
has a 30-second deadline, no later-turn retry or historical backfill, and produces
at most 80 characters of metadata. Pending, unavailable or failed generation
keeps the prompt label. Its cost is outside the conversation token meter.

## Interaction

Application Preview has an **Expand editor** control. It makes the application
the main canvas without reloading its iframe. **Restore layout** returns the
original sidebars and widths. Conversation can dock right (with a resizable
divider), below as a compact composer, or stay hidden. Pending questions and
**Stop conversation** remain reachable in the canvas toolbar. Narrow windows
use the bottom dock without changing the saved right-dock preference. Widths
and dock preference are remembered locally; refresh starts in the normal layout.

| Control | Action |
|---------|--------|
| `Enter` | Send the prompt |
| `Shift+Enter` | Insert a newline |
| `Esc` | Interrupt the running ask |
| `Ctrl+B` | Show or hide the files sidebar (available tools, working directory) |
| Workspace header | Expand or collapse its session list |
| Send / Stop | Send the composer / interrupt (buttons) |
| Session click | Switch sessions; clicking the current session again compacts an expanded group |
| Workspace compose icon | New session in that workspace |
| Right-click / `⋯` / Shift+F10 on navigation | Workspace/session actions, including Rename |
| `×` on a session | Stop the current turn and close its view; keep history |
| History icon (beside Open workspace) | Reopen a closed conversation; open views are not listed |
| Tool row / `… +N lines` | Expand or collapse tool output |
| `+ Explored: …` | Expand or collapse a run of tool calls |
| Question card tabs | Switch between the agent's questions; Submit answers them all, Dismiss returns "dismissed" |
| Scroll to top / `Load earlier messages` | Fetch the previous page of the transcript |
| `⬆` in the file tree | Open a file picker; selected files upload into the working-directory root |
| Drag files onto the page | Upload the dropped files the same way |
| `↻` in the file tree | Refresh the file listing |
| Right-click a tree file or folder | Download it (folders arrive as a ZIP) |
| Right-click an `.html` file → Preview | Render the page in a sandboxed new window |

The transcript streams assistant text and replaces it with rendered Markdown
when the reply finishes. The status line shows the phase, `provider/model`, the
short session id, and context usage (`34k (26%)`), turning yellow from 80%.
While the agent is blocked on a `question` form the phase reads `WAITING` in
amber; answering or dismissing the form restores the usual `THINKING`.
Models that support reasoning effort get an `effort` picker next to the model
(`low`, `medium`, `high`, `max`). It starts at the model's configured effort;
`default` leaves the effort to the provider (no effort is sent), so a
configured effort can be overridden by the provider's own default. The choice
is saved per session.
Scrolling up pins the history; scrolling back to the bottom re-follows streamed
output. A dropped GUI connection reconnects with backoff and asks for a fresh
snapshot; an `unauthorized` error returns to the token prompt.

Only the active session's transcript is rendered. Long conversations open on
the newest 100 blocks; scrolling to the top auto-loads older 50-block pages.
While following output, the rendered window is kept under roughly 150 blocks
and evicted back to the newest 100; scrolling up pauses eviction so older
history stays readable.

## Incremental updates

The GUI avoids re-rendering the transcript while an ask streams. Submitting a
prompt appends the user block; the first assistant delta appends a streaming
block and later deltas append text in place; tool runs append their card and
fill its output in place; only the terminal frame (and session switches) re-render
the whole transcript. When a targeted update does not match the browser's DOM,
it falls back to a full refresh.

## Rendering and safety

Server-rendered HTML fragments are the only thing inserted with `innerHTML`.
All user- and model-authored text is HTML-escaped by Rust, Markdown raw HTML is
neutralized into text, and `javascript:`, `vbscript:`, and `data:` link/image
destinations are replaced with `#`. Streamed deltas are appended with
`textContent`, so partial assistant output cannot inject markup either.

`read_file` images are the one place the GUI emits a `data:` URL itself. Only
the raster allowlist (`image/png`, `image/jpeg`, `image/gif`, `image/webp`)
produced by the tool is inlined, the payload is attribute-escaped, and cards
wider than 4 MB of base64 show a text note instead. The CSP therefore allows
`img-src 'self' https: data:`; Markdown cannot use that allowance because its
`data:` destinations never reach the page.

**Preview** on an `.html`/`.htm` file renders it in a new window through the
same kind of short-lived ticket as downloads (one hour, so reloading works).
The response is `text/html` with a CSP `sandbox` (scripts, forms, popups and
downloads allowed, no `allow-same-origin`): the page runs its own JavaScript in
an opaque origin, so it cannot read the GUI token from `localStorage`, reuse
its cookies, or call the authenticated socket. External CDN assets still load;
relative files next to the HTML are not resolved, so pages must be
self-contained.

Assistant Markdown supports LaTeX math: `$…$` and `\(…\)` render inline,
`$$…$$` and `\[…\]` render as display blocks, converted server-side to MathML
Core (`math-core`) so no JavaScript or external fonts are needed. Math inside
code spans and fenced blocks stays literal; TeX that fails to convert shows
its escaped source instead. Prices like `$5 and $10` are left as plain text.

## Layout

```
gewu-gui
  src/cli.rs        flags and upstream endpoint parsing
  src/protocol.rs   browser <-> GUI JSON messages
  src/download.rs   short-lived HTTP download and HTML preview tickets
  src/workspace.rs  tabs over the shared SessionModel
  src/session.rs    per-browser workspace, upstream connections, event loop
  src/view.rs       transcript/Markdown/tool/status rendering to HTML
  src/server.rs     axum router, static assets, token auth, /ws, /download
  src/lib.rs        startup, security checks, listener
  assets/           index.html, app.js, app.css (embedded at build time)
  assets/fonts/     Inter and JetBrains Mono (woff2, SIL OFL 1.1; see OFL-*.txt)
```

Conversation state lives in `gewu-client::session`, which replays history
and applies streamed events. Rendering stays in Rust; the browser script only
swaps in HTML snapshots and appends text deltas.
The **Applications** panel shows configured plugins, running calls, and views. The GUI can run on a different machine from the agent server; set `--server-http` as well as `--server` so resource tickets can reach the backend. See [plugin installation](../docs/plugins/installation.md).

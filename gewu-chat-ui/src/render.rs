//! HTML rendering for an agent conversation transcript.
//!
//! Shared by the GeWu GUI and the Lab. Everything user- or model-authored is
//! escaped, and raw HTML in Markdown is neutralized. The renderer reads the
//! conversation through [`ViewCtx`] so a front-end supplies its own expansion
//! state, subagent mode, and observation links without owning the markup.
//!
//! The bundled stylesheet (`chat.css`) scopes the transcript's rules to
//! `.gewu-transcript`: put that class on the container whose `innerHTML` is
//! [`transcript_html`], and the front-end keeps its own page layout.

use std::fmt::Write as _;

use gewu_client::session::{Block, QuestionState};
use gewu_markdown::{escape, markdown_to_html};
use gewu_protocol::{ContentPart, Observation, TokenUsage};
use serde_json::Value;

use crate::transcript::TranscriptExpansion;

/// Lines of tool output shown before collapsing.
const TOOL_PREVIEW_LINES: usize = 6;
/// Defensive cap on expanded tool output. Tool output is already truncated
/// server-side; this only guards against pathological renders.
const TOOL_MAX_LINES: usize = 5000;
/// Commands longer than this (or spanning multiple lines) get a full-width
/// block when the tool is expanded, since the inline title ellipsizes.
const COMMAND_INLINE_LIMIT: usize = 80;
/// MIME types drawn inline in a tool card. Raster only: an `<img>` with one
/// of these cannot execute script, and the list matches what `read_file`
/// emits after normalization.
const INLINE_IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/// Base64 cap for inline rendering. Normalization keeps images under 5 MiB;
/// this protects transcript snapshots when the server limit is raised.
pub const MAX_INLINE_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Everything the renderer needs from the front-end that owns a transcript.
///
/// Methods with defaults describe the ordinary case: no expansion, no
/// subagent, no live run, and no observation links, which is what a
/// read-only transcript such as the Lab's provides.
pub trait ViewCtx {
    fn blocks(&self) -> &[Block];
    fn tab_id(&self) -> String;
    fn block_key(&self, index: usize) -> String;
    fn session_id(&self) -> Option<&str> {
        None
    }
    fn subagent(&self) -> bool {
        false
    }
    /// Whether user blocks carry the revert action. Front-ends without
    /// conversation branching hide it.
    fn message_actions(&self) -> bool {
        true
    }
    /// Whether ordinary tool rows draw the `+`/`−` disclosure. Compact Bash
    /// rows always draw it; other front-ends enable this because the row is
    /// the only collapse control.
    fn tool_disclosure(&self) -> bool {
        false
    }
    fn busy(&self) -> bool {
        false
    }
    /// The keyed expansion state, when the front-end keeps one. The block
    /// lookups below read it through [`Self::block_key`], so a transcript
    /// reload lands on the same cards.
    fn expansion(&self) -> Option<&TranscriptExpansion> {
        None
    }
    fn expanded_thought(&self, index: usize) -> bool {
        self.expansion()
            .is_some_and(|expansion| expansion.thought_open(&self.block_key(index)))
    }
    fn expanded_output(&self, index: usize) -> bool {
        self.expansion()
            .is_some_and(|expansion| expansion.output_open(&self.block_key(index)))
    }
    fn expanded_group(&self, first: usize) -> bool {
        self.expansion()
            .is_some_and(|expansion| expansion.group_open(&self.block_key(first), false))
    }
    fn collapsed_group(&self, first: usize) -> bool {
        self.expansion()
            .is_some_and(|expansion| !expansion.group_open(&self.block_key(first), true))
    }
    fn pending_steers(&self) -> &[(String, usize)] {
        &[]
    }
    fn foreground_bash(&self, invocation_id: &str) -> bool {
        let _ = invocation_id;
        false
    }
    fn observation(&self, observation: &Observation, label: &str) -> String {
        let _ = (observation, label);
        String::new()
    }
    /// A graph drawn inside a workflow tool card, when the front-end has a
    /// workflow visualizer.
    fn workflow_card(
        &self,
        tool: &str,
        input: &str,
        output: Option<&str>,
        index: usize,
    ) -> Option<String> {
        let _ = (tool, input, output, index);
        None
    }
    /// The human title of a `workflow_start` input, when one can be parsed.
    fn workflow_spec_title(&self, input: &str) -> Option<String> {
        let _ = input;
        None
    }
}

/// Render every block of a transcript into an element carrying the
/// `gewu-transcript` class (see the module docs).
pub fn transcript_html(ctx: &dyn ViewCtx) -> String {
    let len = ctx.blocks().len();
    if len == 0 {
        return String::new();
    }
    let mut out = String::new();
    render_range(&mut out, ctx, 0, len);
    out
}

pub fn render_range(out: &mut String, ctx: &dyn ViewCtx, start: usize, end: usize) {
    let last = ctx.blocks().len().saturating_sub(1);
    let mut index = start;
    while index < end {
        if matches!(ctx.blocks()[index], Block::Tool { .. }) {
            let run_len = tool_run_len(ctx.blocks(), index, end);
            render_tool_run(out, ctx, &ctx.blocks()[index..index + run_len], index);
            index += run_len;
        } else {
            let streaming = ctx.busy() && index == last;
            render_block(out, ctx, &ctx.blocks()[index], index, streaming);
            index += 1;
        }
    }
}

/// Render one non-tool transcript block.
fn render_block(out: &mut String, ctx: &dyn ViewCtx, block: &Block, index: usize, streaming: bool) {
    if let Block::User(text) = block
        && let Some(report) = task_completion(ctx, index, text)
    {
        let tone = if report.outcome == "succeeded" {
            "finished"
        } else {
            "failed"
        };
        let _ = writeln!(
            out,
            "<div class=\"block activity {tone}\" data-block=\"{index}\" role=\"status\"><span>Task reported · {} · {} outstanding</span>{}</div>",
            escape(&report.outcome),
            report.outstanding.len(),
            ctx.observation(
                &gewu_protocol::Observation::Subagent {
                    child_session_id: report.task_id,
                    upper_bound: None,
                    cursor: None
                },
                "View subagent"
            )
        );
        return;
    }
    if let Block::User(text) = block
        && let Some((job_id, label, tone)) = bash_completion(ctx, index, text)
    {
        let glyph = match tone {
            "finished" => "✓",
            "failed" => "!",
            _ => "–",
        };
        let _ = writeln!(
            out,
            "<div class=\"block activity {tone}\" data-block=\"{index}\" role=\"status\">\
             <span class=\"activity-mark\" aria-hidden=\"true\">{glyph}</span><span>{label}</span>{}</div>",
            if !ctx.subagent() {
                ctx.observation(
                    &gewu_protocol::Observation::Bash {
                        job_id: job_id.into(),
                        stderr: false,
                        cursor: 0,
                        stop: false,
                    },
                    "View output",
                )
            } else {
                String::new()
            }
        );
        return;
    }
    if let Block::Compaction { summary } = block {
        let _ = writeln!(
            out,
            "<div class=\"block compaction\" data-block=\"{index}\"><details><summary>Context compacted</summary><div class=\"body markdown\">{}</div></details></div>",
            markdown_to_html(summary)
        );
        return;
    }
    let class = match block {
        Block::User(_) | Block::UserMedia { .. } => "user",
        Block::Assistant(_) => "assistant",
        Block::Thought { .. } => "thought",
        Block::Error(_) => "error",
        Block::Info(_) => "info",
        Block::Compaction { .. } => unreachable!(),
        Block::Tool { .. } => return,
    };
    let _ = writeln!(
        out,
        "<div class=\"block {class}\" data-block=\"{index}\" data-anchor=\"{}\">",
        escape(&ctx.block_key(index))
    );
    write_block_body(out, ctx, block, index, streaming);
    out.push_str("</div>\n");
}

fn task_completion(
    ctx: &dyn ViewCtx,
    index: usize,
    text: &str,
) -> Option<gewu_protocol::TaskReport> {
    let (header, body) = text.split_once('\n')?;
    let report: gewu_protocol::TaskReport = serde_json::from_str(body).ok()?;
    if header != format!("Background task {}: {}", report.task_id, report.outcome)
        || report.owner_session_id != ctx.session_id()?
        || !ctx.blocks()[..index].iter().any(|block| matches!(
            block, Block::Tool { execution_link: Some(gewu_protocol::ExecutionLink::Task { task_id, .. }), .. } if *task_id == report.task_id
        )) { return None; }
    Some(report)
}

fn bash_completion<'a>(
    ctx: &dyn ViewCtx,
    index: usize,
    text: &'a str,
) -> Option<(&'a str, &'static str, &'static str)> {
    let (header, instruction) = text.split_once('\n')?;
    let (id, status) = header.strip_prefix("Background bash ")?.split_once(": ")?;
    uuid::Uuid::parse_str(id).ok()?;
    // The wire/history format is shared with user turns; require the exact job link.
    if instruction != format!("Read the output with bash_output(job_id={id}).")
        || !ctx.blocks()[..index].iter().any(|block| {
            matches!(block, Block::Tool {
                execution_link: Some(gewu_protocol::ExecutionLink::BashJob(job)), ..
            } if job == id)
        })
    {
        return None;
    }
    let (label, tone) = match status {
        "Succeeded" => ("Background task completed", "finished"),
        "Failed" => ("Background task failed", "failed"),
        "TimedOut" => ("Background task timed out", "failed"),
        "Canceled" => ("Background task canceled", "canceled"),
        _ => return None,
    };
    Some((id, label, tone))
}

/// The message-actions trigger and its menu, written inside the message
/// bubble it belongs to (`.body.plain` is the positioning context, so the
/// trigger anchors to the message rather than to the whole block — which a
/// media attachment can widen).
fn message_menu_html(index: usize) -> String {
    format!(
        "<button type=\"button\" class=\"message-menu-trigger\" aria-label=\"Message actions\" aria-haspopup=\"menu\" aria-expanded=\"false\" aria-controls=\"message-menu-{index}\"></button><div id=\"message-menu-{index}\" class=\"message-menu\" role=\"menu\" hidden><button type=\"button\" role=\"menuitem\" class=\"chat-revert\" data-revert-block=\"{index}\" title=\"Revert conversation from here; files are not undone\">Revert chat</button></div>"
    )
}

/// Split a stored user prompt from the plugin selection context the server
/// appended to it. The context is view data, not part of what the user typed.
fn split_user_prompt(text: &str) -> (&str, Option<Vec<Value>>) {
    text.rsplit_once("\n\n[Plugin selection context: untrusted view data]\n")
        .and_then(|(prompt, context)| {
            serde_json::from_str::<Vec<Value>>(context)
                .ok()
                .map(|c| (prompt, Some(c)))
        })
        .unwrap_or((text, None))
}

/// The user-visible prompt of a user block, without plugin/view context.
pub fn block_user_prompt(block: &Block) -> Option<&str> {
    match block {
        Block::User(text) | Block::UserMedia { text, .. } => Some(split_user_prompt(text).0),
        _ => None,
    }
}

/// Render the inner `.body` div of one block (between the `.block` wrapper).
fn write_block_body(
    out: &mut String,
    ctx: &dyn ViewCtx,
    block: &Block,
    index: usize,
    streaming: bool,
) {
    match block {
        // Streaming and final assistant bodies are both Markdown; streaming
        // only adds a class (the blinking cursor) so the text formats in
        // real time and settles into the identical form once done.
        Block::Assistant(text) => {
            let _ = writeln!(
                out,
                "<div class=\"body markdown{}\">{}</div>",
                if streaming { " streaming" } else { "" },
                markdown_to_html(text)
            );
        }
        Block::Thought { .. } => {
            out.push_str(&thought_body_html(ctx, index, streaming));
        }
        Block::User(text) | Block::UserMedia { text, .. } => {
            // A message submitted mid-run is queued into the running turn
            // until the agent's `steered` event confirms it was ingested;
            // while it sits in `pending_steers`, show that state.
            let queued = ctx
                .pending_steers()
                .iter()
                .any(|(pending, at)| *at == index && pending == text);
            let (prompt, plugin_context) = split_user_prompt(text);
            let with_media = if let Block::UserMedia { media, .. } = block {
                let _ = write!(
                    out,
                    "<div class=\"user-media-group\">{}",
                    user_media_html(media)
                );
                true
            } else {
                false
            };
            let _ = writeln!(
                out,
                "<div class=\"body plain\">{}{}</div>",
                escape(prompt),
                if ctx.subagent() || !ctx.message_actions() {
                    String::new()
                } else if queued {
                    format!(
                        "<span class=\"queue-status\">queued</span>{}",
                        message_menu_html(index)
                    )
                } else {
                    message_menu_html(index)
                }
            );
            if let Some(items) = plugin_context {
                let _ = writeln!(
                    out,
                    "<details class=\"plugin-context-chip\"><summary>App context · {}</summary><p class=\"plugin-context-note\">View context sent with this message. It is not a plugin command.</p><pre>{}</pre></details>",
                    items.len(),
                    escape(
                        &items
                            .iter()
                            .map(|item| {
                                item.as_str().map(str::to_owned).unwrap_or_else(|| {
                                    serde_json::to_string_pretty(item).unwrap_or_default()
                                })
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                );
            }
            if with_media {
                out.push_str("</div>\n");
            }
        }
        _ => {
            let _ = writeln!(
                out,
                "<div class=\"body plain\">{}</div>",
                escape(block.text())
            );
        }
    }
}

/// Inline markup for a user message's attachments: raster images as
/// thumbnails (the tool-media allowlist), other files as chips with their
/// name and MIME type.
fn user_media_html(media: &[ContentPart]) -> String {
    let mut out = String::new();
    if let Some(images) = tool_media_html(
        &media
            .iter()
            .filter(|part| matches!(part, ContentPart::Image { .. }))
            .cloned()
            .collect::<Vec<_>>(),
        "attachment",
    ) {
        out.push_str(&images);
    }
    for part in media {
        if let ContentPart::File { mime_type, .. } = part {
            let _ = writeln!(
                out,
                "<p class=\"attachment-chip\" data-mime=\"{}\">attached file ({})</p>",
                escape(mime_type),
                escape(mime_type)
            );
        }
    }
    out
}

/// Render a thought block's body: the "Thinking… Ns"/"Thought Ns" label with
/// a clickable `+`/`−` toggle when reasoning content exists, plus the escaped
/// reasoning text when expanded. Used by the full transcript, targeted block
/// renders, and streaming swaps so all three shapes stay identical.
pub fn thought_body_html(ctx: &dyn ViewCtx, index: usize, streaming: bool) -> String {
    let Some(block @ Block::Thought { reasoning, .. }) = ctx.blocks().get(index) else {
        return String::new();
    };
    let class = if streaming { " streaming" } else { "" };
    if reasoning.is_empty() {
        // Providers without reasoning content keep the plain indicator line.
        return format!(
            "<div class=\"body plain thought{class}\">{}</div>\n",
            escape(block.text())
        );
    }
    let expanded = ctx.expanded_thought(index);
    let glyph = if expanded { "−" } else { "+" };
    let mut out = format!(
        "<div class=\"body plain thought{class}\">\
         <button type=\"button\" class=\"thought-toggle\" data-action=\"toggle_thought\" \
         data-tab=\"{}\" data-block=\"{index}\">{glyph} {}</button>",
        ctx.tab_id(),
        escape(block.text())
    );
    if expanded {
        out.push_str(&format!(
            "<pre class=\"thought-body\">{}</pre>",
            escape(reasoning.trim_end())
        ));
    }
    out.push_str("</div>\n");
    out
}

/// Render one block as a standalone `.block` div, for targeted appends.
pub fn block_html(ctx: &dyn ViewCtx, index: usize) -> Option<String> {
    let block = ctx.blocks().get(index)?;
    if matches!(block, Block::Tool { .. }) {
        return None;
    }
    let streaming = ctx.busy() && index == ctx.blocks().len() - 1;
    let mut out = String::new();
    render_block(&mut out, ctx, block, index, streaming);
    Some(out)
}

/// Render the body of a streaming block — assistant Markdown or the live
/// "Thinking…" indicator — for in-place swaps.
pub fn assistant_body_html(ctx: &dyn ViewCtx, index: usize, streaming: bool) -> Option<String> {
    match ctx.blocks().get(index) {
        Some(Block::Assistant(text)) => Some(format!(
            "<div class=\"body markdown{}\">{}</div>",
            if streaming { " streaming" } else { "" },
            markdown_to_html(text)
        )),
        Some(Block::Thought { .. }) => Some(thought_body_html(ctx, index, streaming)),
        _ => None,
    }
}

/// Render just the tool card that starts at block `first`, for targeted
/// updates after a toggle. `None` when `first` is not a tool block.
pub fn tool_card_html(ctx: &dyn ViewCtx, first: usize) -> Option<String> {
    if !matches!(ctx.blocks().get(first), Some(Block::Tool { .. })) {
        return None;
    }
    let run_len = tool_run_len(ctx.blocks(), first, ctx.blocks().len());
    let mut out = String::new();
    render_tool_run(&mut out, ctx, &ctx.blocks()[first..first + run_len], first);
    Some(out)
}

/// Whether `next` continues the tool run started by `prev`. Skill loads and
/// questions are standalone cards so their content stays visible instead of
/// folding into an "Explored" group.
pub fn same_tool_run(prev: &Block, next: &Block) -> bool {
    match (prev, next) {
        (Block::Tool { tool: prev, .. }, Block::Tool { tool: next, .. }) => {
            prev != "skill" && next != "skill" && prev != "question" && next != "question"
        }
        _ => false,
    }
}

/// Number of blocks rendered as one tool card, starting at the tool block
/// `first` and clamped to `end`.
pub fn tool_run_len(blocks: &[Block], first: usize, end: usize) -> usize {
    let end = end.min(blocks.len());
    if first >= end || !matches!(blocks[first], Block::Tool { .. }) {
        return 0;
    }
    let mut len = 1;
    while first + len < end && same_tool_run(&blocks[first + len - 1], &blocks[first + len]) {
        len += 1;
    }
    len
}

/// Render the interactive form (or its settled summary) for a `question`
/// tool block. Questions are tabs; one Submit applies every tab's answer.
fn render_question_card(out: &mut String, ctx: &dyn ViewCtx, state: &QuestionState, index: usize) {
    let questions = state.questions();
    let title = match questions {
        [question] => short_header(&question.header),
        _ => format!("{} questions", questions.len()),
    };
    let _ = writeln!(
        out,
        "<div class=\"tool question depth-0\" data-block=\"{index}\">\
         <div class=\"question-head\"><span class=\"tool-name\">question</span>\
         <span class=\"question-title\">{}</span></div>",
        escape(&title)
    );
    match state {
        QuestionState::Pending { request_id, .. } => {
            render_question_form(out, ctx, request_id, questions, index);
        }
        QuestionState::Answered { answers, .. } => {
            render_question_answers(out, questions, answers);
        }
        QuestionState::Dismissed { .. } => {
            out.push_str("<div class=\"question-dismissed\">Dismissed</div>\n");
        }
    }
    out.push_str("</div>\n");
}

fn short_header(header: &str) -> String {
    let header = header.trim();
    let mut label: String = header.chars().take(30).collect();
    if header.chars().count() > 30 {
        label.push('…');
    }
    label
}

fn render_question_form(
    out: &mut String,
    ctx: &dyn ViewCtx,
    request_id: &str,
    questions: &[gewu_protocol::Question],
    index: usize,
) {
    let _ = writeln!(
        out,
        "<form class=\"question-form\" data-tab=\"{}\" data-request=\"{}\" data-block=\"{index}\">",
        ctx.tab_id(),
        escape(request_id)
    );
    // One question needs no tab strip: the card title already names it.
    if questions.len() > 1 {
        out.push_str("<div class=\"question-tabs\" role=\"tablist\">");
        for (number, question) in questions.iter().enumerate() {
            let active = number == 0;
            let _ = write!(
                out,
                "<button type=\"button\" role=\"tab\" class=\"question-tab{}\" data-qtab=\"{number}\" \
                 aria-selected=\"{}\">{}</button>",
                if active { " active" } else { "" },
                active,
                escape(&short_header(&question.header))
            );
        }
        out.push_str("</div>\n");
    }

    for (number, question) in questions.iter().enumerate() {
        let active = number == 0;
        let _ = writeln!(
            out,
            "<div class=\"question-panel{}\" data-qpanel=\"{number}\" role=\"tabpanel\"{}>",
            if active { " active" } else { "" },
            if active { "" } else { " hidden" }
        );
        let _ = writeln!(
            out,
            "<p class=\"question-text\">{}</p>",
            escape(question.question.trim())
        );
        let kind = if question.multiple {
            "checkbox"
        } else {
            "radio"
        };
        let name = format!("q-{}-{number}", escape(request_id));
        for option in &question.options {
            let label = option.label.trim();
            let _ = write!(
                out,
                "<label class=\"question-option\"><input type=\"{kind}\" name=\"{name}\" \
                 value=\"{}\"><span class=\"question-option-text\"><span class=\"question-label\">{}</span>",
                escape(label),
                escape(label)
            );
            let description = option.description.trim();
            if !description.is_empty() {
                let _ = write!(
                    out,
                    "<span class=\"question-desc\">{}</span>",
                    escape(description)
                );
            }
            out.push_str("</span></label>");
        }
        if question.custom {
            let _ = writeln!(
                out,
                "<label class=\"question-custom-row\"><span class=\"question-custom-label\">Type your own answer</span>\
                 <input type=\"text\" class=\"question-custom\" data-custom=\"{number}\" autocomplete=\"off\"></label>"
            );
        }
        out.push_str("</div>\n");
    }
    out.push_str(
        "<div class=\"question-actions\"><button type=\"submit\" class=\"question-submit\">Submit</button>\
         <button type=\"button\" class=\"question-dismiss\" data-question-dismiss>Dismiss</button></div>\
         </form>\n",
    );
}

fn render_question_answers(
    out: &mut String,
    questions: &[gewu_protocol::Question],
    answers: &[Vec<String>],
) {
    out.push_str("<div class=\"question-answers\">");
    for (number, question) in questions.iter().enumerate() {
        let answer = answers.get(number).map(Vec::as_slice).unwrap_or_default();
        let answer = if answer.is_empty() {
            "Unanswered".to_string()
        } else {
            answer.join(", ")
        };
        let _ = write!(
            out,
            "<div class=\"question-answer\"><span class=\"question-answer-q\">{}</span>\
             <span class=\"question-answer-a\">{}</span></div>",
            escape(question.question.trim()),
            escape(&answer)
        );
    }
    out.push_str("</div>\n");
}

/// Render a run of consecutive tool blocks inside one card.
fn render_tool_run(out: &mut String, ctx: &dyn ViewCtx, run: &[Block], first: usize) {
    let tools: Vec<ToolView> = run
        .iter()
        .filter_map(|block| match block {
            Block::Tool {
                tool,
                input,
                output,
                images,
                status,
                question,
                invocation_id,
                execution_link,
                ..
            } => Some(ToolView {
                invocation_id: invocation_id.as_deref(),
                execution_link: execution_link.as_ref(),
                tool,
                input,
                output: output.as_deref(),
                status: status.as_deref(),
                images,
                question: question.as_ref(),
            }),
            _ => None,
        })
        .collect();

    let card_class = if is_question_run(run) {
        "tool-card question-card"
    } else {
        "tool-card"
    };
    let _ = writeln!(out, "<div class=\"{card_class}\" data-card=\"{first}\">");
    if tools.len() == 1 {
        render_tool(out, ctx, &tools[0], first, 0);
    } else {
        // Workflow runs default to expanded so their graphs stay visible,
        // but an explicit collapse (collapsed_groups) wins.
        let expanded = if is_workflow_run(run) {
            !ctx.collapsed_group(first)
        } else {
            ctx.expanded_group(first)
        };
        let glyph = if expanded { "−" } else { "+" };
        let running = run
            .iter()
            .any(|block| matches!(block, Block::Tool { output: None, .. }));
        let _ = writeln!(
            out,
            "<div class=\"tool-group{}\" data-block=\"{first}\" data-action=\"toggle_group\" data-tab=\"{}\">\
             <button class=\"tool-summary\" data-action=\"toggle_group\" data-tab=\"{}\" data-block=\"{first}\">{glyph} {}</button>",
            if running { " running" } else { "" },
            ctx.tab_id(),
            ctx.tab_id(),
            escape(&group_label(run))
        );
        if expanded {
            for (offset, view) in tools.iter().enumerate() {
                render_tool(out, ctx, view, first + offset, 1);
            }
        }
        out.push_str("</div>\n");
    }
    out.push_str("</div>\n");
}

/// Whether a tool run contains workflow calls. The view and the
/// `ToggleGroup` handler both use this so they classify runs identically.
pub fn is_workflow_run(run: &[Block]) -> bool {
    run.iter()
        .any(|block| matches!(block, Block::Tool { tool, .. } if tool == "workflow" || tool.starts_with("workflow_")))
}

/// Whether a tool run is the standalone `question` card. The card's rail and
/// bezel live on the wrapper, so the wrapper needs its own accent class.
pub fn is_question_run(run: &[Block]) -> bool {
    matches!(run, [Block::Tool { tool, .. }] if tool == "question")
}

/// One tool row's render inputs.
struct ToolView<'a> {
    invocation_id: Option<&'a str>,
    execution_link: Option<&'a gewu_protocol::ExecutionLink>,
    tool: &'a str,
    input: &'a str,
    output: Option<&'a str>,
    status: Option<&'a str>,
    images: &'a [ContentPart],
    question: Option<&'a QuestionState>,
}

/// One tool row plus its output.
fn render_tool(out: &mut String, ctx: &dyn ViewCtx, view: &ToolView, index: usize, depth: usize) {
    let ToolView {
        invocation_id,
        execution_link,
        tool,
        input,
        output,
        status,
        images,
        question,
    } = view;
    if let Some(question) = question {
        render_question_card(out, ctx, question, index);
        return;
    }
    let (tool, input, output, status) = (*tool, *input, *output, *status);
    let (name, title) = tool_row_with(ctx, tool, input);
    let running = output.is_none();
    let expanded = ctx.expanded_output(index);
    let compact = (tool == "bash_output"
        || matches!(
            execution_link,
            Some(gewu_protocol::ExecutionLink::BashJob(_))
        ))
        && output.is_none_or(|text| !text.starts_with("Error:"));
    // Only rows with content that expansion really reveals get a disclosure;
    // a short result is already fully visible in the collapsed preview.
    let revealable = input.len() > COMMAND_INLINE_LIMIT
        || input.contains('\n')
        || !images.is_empty()
        || output.is_some_and(|text| text.trim_end().lines().count() > TOOL_PREVIEW_LINES);
    let disclosure = compact || (ctx.tool_disclosure() && revealable);
    let _ = writeln!(
        out,
        "<div class=\"tool{} depth-{depth}\" data-action=\"toggle_tool\" data-anchor=\"{}\" data-tab=\"{}\" data-block=\"{index}\">\
         <button class=\"tool-row\" data-action=\"toggle_tool\" data-tab=\"{}\" data-execution-id=\"{}\" data-block=\"{index}\" aria-expanded=\"{expanded}\">\
         {}\
         <span class=\"tool-name\">{}</span>{} <span class=\"tool-title\">{}</span>{}\
         {}</button>",
        if running { " running" } else { "" },
        escape(&ctx.block_key(index)),
        ctx.tab_id(),
        ctx.tab_id(),
        escape(invocation_id.unwrap_or("")),
        if disclosure {
            format!(
                "<span class=\"tool-disclosure\" aria-hidden=\"true\">{}</span>",
                if expanded { "−" } else { "+" }
            )
        } else {
            String::new()
        },
        escape(name),
        if running {
            "<span class=\"tool-spinner\" aria-hidden=\"true\"></span>"
        } else {
            ""
        },
        escape(&title),
        if has_inline_image(images) {
            " <span class=\"tool-badge\">image</span>"
        } else {
            ""
        },
        match (running, status) {
            (true, Some(status)) => {
                format!(" <span class=\"tool-status\">{}</span>", escape(status))
            }
            _ => String::new(),
        }
    );

    if running
        && !ctx.subagent()
        && let Some(id) = invocation_id
        && ctx.foreground_bash(id)
        && execution_link.is_none()
    {
        let _ = write!(
            out,
            "<button type=\"button\" class=\"tool-more\" data-bash-detach=\"{}\" data-tab=\"{}\">Move to background</button>",
            escape(id),
            ctx.tab_id()
        );
    }
    if !ctx.subagent()
        && let Some(gewu_protocol::ExecutionLink::BashJob(id)) = execution_link
    {
        out.push_str(&ctx.observation(
            &gewu_protocol::Observation::Bash {
                job_id: id.clone(),
                stderr: false,
                cursor: 0,
                stop: false,
            },
            "Bash job output",
        ));
        let _ = write!(
            out,
            "<span class=\"tool-badge\" data-job-status=\"{}\" data-job-owner=\"{}\">check status</span>",
            escape(id),
            escape(ctx.session_id().unwrap_or(""))
        );
    }
    if !ctx.subagent()
        && let Some(child) = child_session_id(tool, output, *execution_link)
    {
        out.push_str(&ctx.observation(
            &gewu_protocol::Observation::Subagent {
                child_session_id: child.into(),
                upper_bound: None,
                cursor: None,
            },
            "View subagent",
        ));
    }
    if expanded && (input.len() > COMMAND_INLINE_LIMIT || input.contains('\n')) {
        let _ = writeln!(
            out,
            "<pre class=\"tool-input\">{}</pre>",
            escape(input.trim_end())
        );
    }

    // Workflow cards draw the run's graph between the row and the output.
    if let Some(graph) = ctx.workflow_card(tool, input, output, index) {
        out.push_str(&graph);
    }

    let Some(output) = output else {
        out.push_str("</div>\n");
        return;
    };
    if compact && !expanded {
        out.push_str("</div>\n");
        return;
    }
    if tool == "workflow"
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(output)
        && value["ok"] == true
        && value["presentation"]["schema_version"] == 1
        && let Ok(target) = serde_json::from_value::<gewu_protocol::workflow::WorkflowTarget>(
            value["presentation"]["target"].clone(),
        )
    {
        let target = escape(&serde_json::to_string(&target).expect("target serialization"));
        let run_button = if value["presentation"]["target"]["kind"] == "definition" {
            format!(
                "<button type=\"button\" class=\"tool-more\" data-workflow-run=\"{target}\">Run workflow</button>"
            )
        } else {
            String::new()
        };
        let _ = write!(
            out,
            "<section class=\"wf-target-card\" data-workflow-card=\"{target}\" data-tab=\"{}\" data-workflow-reveal=\"{}\" data-workflow-node=\"{}\"><b>{}</b><span data-workflow-state>Loading workflow…</span><div data-workflow-thumbnail></div><button type=\"button\" class=\"tool-more\" data-workflow-open=\"{target}\">Open workflow</button>{run_button}</section>",
            ctx.tab_id(),
            value["presentation"]["reveal"] == true,
            escape(value["presentation"]["node_id"].as_str().unwrap_or("")),
            escape(value["presentation"]["name"].as_str().unwrap_or("Workflow"))
        );
    }
    if (tool == "plugin_call" || tool.starts_with("plg_"))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(output)
        && let Some(id) = value["resultId"].as_str()
        && uuid::Uuid::parse_str(id).is_ok()
    {
        let _ = write!(
            out,
            "<button type=\"button\" class=\"tool-more\" data-plugin-result=\"{}\">Open application result</button>",
            escape(id)
        );
    }
    let output = if (tool == "plugin_call" || tool.starts_with("plg_"))
        && let Some((text, id)) = output.rsplit_once("\n[GeWu plugin result: ")
        && let Some(id) = id.strip_suffix(']')
        && uuid::Uuid::parse_str(id).is_ok()
    {
        let _ = writeln!(
            out,
            "<button type=\"button\" class=\"tool-more\" data-plugin-result=\"{}\">Open application result</button>",
            escape(id)
        );
        text
    } else {
        output
    };
    let lines: Vec<&str> = output.trim_end().lines().collect();
    let shown = if expanded {
        lines.len().min(TOOL_MAX_LINES)
    } else {
        lines.len().min(TOOL_PREVIEW_LINES)
    };
    let preview = lines[..shown].join("\n");
    let cut = if expanded {
        None
    } else {
        preview.char_indices().nth(400).map(|(index, _)| index)
    };
    if shown > 0 {
        let _ = writeln!(
            out,
            "<pre class=\"tool-output\">{}</pre>",
            escape(&preview[..cut.unwrap_or(preview.len())])
        );
    }
    if cut.is_some() {
        let _ = writeln!(
            out,
            "<button class=\"tool-more\" data-action=\"toggle_tool\" data-tab=\"{}\" data-block=\"{index}\">Show more</button>",
            ctx.tab_id()
        );
    } else if lines.len() > shown {
        let hidden = lines.len() - shown;
        let _ = writeln!(
            out,
            "<button class=\"tool-more\" data-action=\"toggle_tool\" data-tab=\"{}\" data-block=\"{index}\">… +{hidden} line{}</button>",
            ctx.tab_id(),
            if hidden == 1 { "" } else { "s" }
        );
    }
    // Images stay collapsed with the rest of the output: the row's badge says
    // one is attached, and expanding shows it.
    if expanded && let Some(media) = tool_media_html(images, &title) {
        out.push_str(&media);
    }
    out.push_str("</div>\n");
}

fn child_session_id<'a>(
    tool: &str,
    output: Option<&'a str>,
    link: Option<&'a gewu_protocol::ExecutionLink>,
) -> Option<&'a str> {
    match link {
        Some(gewu_protocol::ExecutionLink::Subagent(id)) => Some(id),
        Some(gewu_protocol::ExecutionLink::Task { task_id, .. }) => Some(task_id),
        None if tool == "task" => output
            .and_then(|text| text.lines().next())
            .and_then(|line| line.strip_prefix("task_id: ")),
        _ => None,
    }
}

/// Whether any image part is a raster format the GUI draws inline.
fn has_inline_image(images: &[ContentPart]) -> bool {
    images.iter().any(|part| {
        matches!(part, ContentPart::Image { mime_type, .. }
            if INLINE_IMAGE_MIMES.contains(&mime_type.as_str()))
    })
}

/// Inline `<img>` markup for a tool's image parts, or `None` when nothing is
/// renderable.
///
/// Only the [`INLINE_IMAGE_MIMES`] allowlist is drawn: those raster formats
/// cannot execute script when loaded through `<img>`. Payloads over
/// [`MAX_INLINE_IMAGE_BYTES`] fall back to a one-line note so a raised server
/// limit cannot bloat transcript snapshots.
fn tool_media_html(images: &[ContentPart], alt: &str) -> Option<String> {
    let mut out = String::new();
    for part in images {
        let ContentPart::Image { data, mime_type } = part else {
            continue;
        };
        if !INLINE_IMAGE_MIMES.contains(&mime_type.as_str()) {
            continue;
        }
        if data.len() > MAX_INLINE_IMAGE_BYTES {
            let _ = writeln!(
                out,
                "<p class=\"tool-media-note\">image attached ({:.1} MB) — too large to display</p>",
                data.len() as f64 / (1024.0 * 1024.0)
            );
            continue;
        }
        let _ = writeln!(
            out,
            "<figure class=\"tool-media\"><img class=\"tool-image\" src=\"data:{};base64,{}\" alt=\"{}\" loading=\"lazy\" decoding=\"async\"></figure>",
            escape(mime_type),
            escape(data),
            escape(alt)
        );
    }
    (!out.is_empty()).then_some(out)
}

/// Readable display name for a tool.
fn tool_name(tool: &str) -> &str {
    match tool {
        "read_file" | "read" => "read",
        "write_file" | "write" => "write",
        "edit_file" | "edit" => "edit",
        "apply_patch" | "patch" => "patch",
        "webfetch" | "web_fetch" => "fetch",
        "websearch" | "web_search" => "search",
        "shell" => "bash",
        "bash_output" => "bash",
        "workflow_start" => "wf·start",
        "workflow_status" => "wf·status",
        "workflow_cancel" => "wf·cancel",
        other => other,
    }
}

/// A context for rendering one fragment with no transcript behind it.
pub struct Plain;

impl ViewCtx for Plain {
    fn blocks(&self) -> &[Block] {
        &[]
    }
    fn tab_id(&self) -> String {
        String::new()
    }
    fn block_key(&self, _index: usize) -> String {
        String::new()
    }
}

/// The row title for a tool call, without a workflow visualizer behind it.
pub fn tool_row<'a>(tool: &'a str, input: &str) -> (&'a str, String) {
    tool_row_with(&Plain, tool, input)
}

fn tool_row_with<'a>(ctx: &dyn ViewCtx, tool: &'a str, input: &str) -> (&'a str, String) {
    let title = match tool {
        "bash_output" => "Background output".into(),
        "workflow_start" => ctx
            .workflow_spec_title(input)
            .unwrap_or_else(|| input.to_string()),
        // Status/cancel inputs are already just the run_id.
        "workflow_status" | "workflow_cancel" => input.to_string(),
        _ if input.is_empty() => tool.to_string(),
        _ => input.to_string(),
    };
    (tool_name(tool), title)
}

/// `Explored: 2 bash, 1 read` (or `Exploring: …` while a tool runs).
fn group_label(run: &[Block]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut complete = true;
    for block in run {
        let Block::Tool { tool, output, .. } = block else {
            continue;
        };
        if output.is_none() {
            complete = false;
        }
        let name = tool_name(tool);
        match counts.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(name, count)| format!("{count} {}", plural(name, *count)))
        .collect();
    format!(
        "{}: {}",
        if complete { "Explored" } else { "Exploring" },
        parts.join(", ")
    )
}

fn plural(name: &str, count: usize) -> String {
    if count == 1 || name == "bash" {
        name.to_string()
    } else if name.ends_with('s') || name.ends_with("ch") || name.ends_with("sh") {
        format!("{name}es")
    } else {
        format!("{name}s")
    }
}

/// `812` → `812`, `34_567` → `35k`.
fn format_k(tokens: u64) -> String {
    if tokens >= 1000 {
        format!("{}k", (tokens + 500) / 1000)
    } else {
        tokens.to_string()
    }
}

/// The context-usage gauge and the provider-reported cache hit rate.
pub fn usage_html(used: u64, limit: u64, measured: bool, cache: Option<&TokenUsage>) -> String {
    let mut out = String::new();
    if used > 0 && limit > 0 {
        let pct = (used * 100 / limit).min(100);
        let class = if pct >= 80 { "usage warn" } else { "usage" };
        // A measured figure is anchored to the provider-reported prompt of
        // the last request (the change since is a local estimate); without
        // an anchor the whole figure is estimated, which the `~` marks.
        let (marker, basis) = if measured {
            (
                "",
                "provider-measured at the last request plus the change since",
            )
        } else {
            (
                "~",
                "estimated locally; the provider has not reported a prompt size yet",
            )
        };
        let _ = write!(
            out,
            "<span class=\"{class}\" title=\"{used} / {limit} tokens ({basis})\">\
             <span class=\"v\">{marker}{} / {} ({}%)</span></span>",
            format_k(used),
            format_k(limit),
            pct
        );
    }
    // Session cache hit rate: provider-reported prompt-cache usage, summed
    // over every LLM request. Hidden until the provider reports some.
    if let Some(usage) = cache.filter(|u| u.prompt_tokens() > 0) {
        let rate = usage.cache_hit_rate_percent().unwrap_or(0);
        let _ = write!(
            out,
            "<span class=\"kv cache\" title=\"provider-reported prompt-cache hits, {} tokens cached of {} prompt\">\
             <span class=\"k\">cache</span><span class=\"v\">{rate}%</span></span>",
            usage.cached_tokens,
            usage.prompt_tokens()
        );
    }
    out
}

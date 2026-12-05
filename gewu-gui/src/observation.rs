use crate::view::escape;
use gewu_protocol::Observation;
use serde_json::Value;
use std::fmt::Write;

pub fn button(query: &Observation, caption: &str) -> String {
    format!(
        "<button type=\"button\" class=\"tool-more\" data-observe=\"{}\">{}</button>",
        escape(&serde_json::to_string(query).expect("observation serialization")),
        escape(caption)
    )
}

pub fn render(query: &Observation, value: &Value) -> String {
    if matches!(query, Observation::SubagentLive { .. }) {
        return live(value);
    }
    let title = if matches!(query, Observation::Bash { .. }) {
        "Bash job"
    } else {
        "Subagents"
    };
    let mut out = format!(
        "<section id=\"observation\" class=\"workspace-browser\" role=\"dialog\" aria-label=\"{title}\"><div class=\"workspace-browser-card observation-card\"><header><strong>{title}</strong><button type=\"button\" data-observation-close aria-label=\"Close\">×</button></header>"
    );
    if !matches!(query, Observation::Bash { .. })
        && let Some(error) = value["error"].as_str()
    {
        let _ = write!(
            out,
            "<p role=\"status\">Unavailable: {}</p></div></section>",
            escape(error)
        );
        return out;
    }
    match query {
        Observation::Subagents { .. } => {
            out.push_str("<p>Read-only delegated work. Opening a child does not ask, resume or cancel it.</p>");
            for agent in value["agents"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                if let Some(id) = agent["session_id"].as_str() {
                    out.push_str(&button(
                        &Observation::Subagent {
                            child_session_id: id.into(),
                            cursor: None,
                        },
                        &format!(
                            "{} · {}",
                            agent["profile"].as_str().unwrap_or("unknown"),
                            id
                        ),
                    ));
                }
            }
            if let Some(cursor) = value["next_cursor"].as_i64() {
                out.push_str(&button(
                    &Observation::Subagents {
                        cursor: Some(cursor),
                    },
                    "Earlier children",
                ));
            }
            out.push_str(&button(&Observation::Subagents { cursor: None }, "Refresh"));
        }
        Observation::Subagent {
            child_session_id, ..
        } => {
            let _ = write!(
                out,
                "<p>Recorded profile: {} · Recorded model: {}</p>",
                escape(value["agent"]["profile"].as_str().unwrap_or("unknown")),
                escape(value["agent"]["model"].as_str().unwrap_or("Unknown model"))
            );
            out.push_str(&button(
                &Observation::Subagents { cursor: None },
                "All subagents",
            ));
            if let Some(cursor) = value["next_cursor"].as_i64() {
                out.push_str(&button(
                    &Observation::Subagent {
                        child_session_id: child_session_id.clone(),
                        cursor: Some(cursor),
                    },
                    "Earlier messages",
                ));
            }
            out.push_str("<div data-subagent-live>");
            out.push_str(&live(&value["live"]));
            out.push_str("</div><p>Public transcript (text view); provider replay and private reasoning are not rendered.</p><div class=\"child-history\">");
            let messages: Vec<gewu_protocol::Message> =
                match serde_json::from_value(value["messages"].clone()) {
                    Ok(messages) => messages,
                    Err(error) => {
                        let _ = write!(
                            out,
                            "<p>Transcript unavailable: {}</p>",
                            escape(&error.to_string())
                        );
                        Vec::new()
                    }
                };
            let mut model = gewu_client::SessionModel::new();
            model.load_history(&messages);
            for block in &model.blocks {
                use gewu_client::session::Block;
                match block {
                    Block::Tool {
                        tool,
                        input,
                        output,
                        images,
                        ..
                    } => {
                        let _=write!(out,"<details open><summary>{}</summary><pre>{}</pre><pre>{}</pre>",escape(tool),escape(input),escape(output.as_deref().unwrap_or("No saved result; consult live activity or treat this historical call as interrupted/unavailable.")));
                        if !images.is_empty() {
                            let _ = write!(
                                out,
                                "<p>{} stored media items omitted from this text view.</p>",
                                images.len()
                            );
                        }
                        out.push_str("</details>");
                    }
                    Block::Thought { .. } => {}
                    other => {
                        let _ = write!(
                            out,
                            "<article><strong>{}</strong>{}</article>",
                            escape(other.label()),
                            crate::view::markdown_to_html(other.text())
                        );
                    }
                }
            }
            out.push_str("</div>");
        }
        Observation::SubagentLive { .. } => unreachable!(),
        Observation::Bash {
            job_id,
            stderr,
            cursor,
            ..
        } => {
            let status = value["status"].as_str().unwrap_or("unavailable");
            let _ = write!(
                out,
                "<p role=\"status\">{} · {} ms",
                escape(status),
                value["elapsed_ms"]
            );
            if !value["exit_code"].is_null() {
                let _ = write!(out, " · exit {}", value["exit_code"]);
            }
            if !value["signal"].is_null() {
                let _ = write!(out, " · signal {}", value["signal"]);
            }
            out.push_str("</p>");
            if let Some(error) = value["error"].as_str() {
                let _ = write!(out, "<p>{}</p>", escape(error));
            }
            if status == "unavailable" {
                out.push_str("<p>No retained job on this host. The server may have restarted or the record was evicted; this is not a success result.</p>");
            }
            for (stderr, label) in [(false, "Stdout"), (true, "Stderr")] {
                out.push_str(&button(
                    &Observation::Bash {
                        job_id: job_id.clone(),
                        stderr,
                        cursor: 0,
                        stop: false,
                    },
                    label,
                ));
            }
            if status == "running" || value["cleanup_pending"] == true {
                out.push_str(&button(
                    &Observation::Bash {
                        job_id: job_id.clone(),
                        stderr: *stderr,
                        cursor: *cursor,
                        stop: true,
                    },
                    "Stop job",
                ));
            }
            if value["more"] == true {
                out.push_str(&button(
                    &Observation::Bash {
                        job_id: job_id.clone(),
                        stderr: *stderr,
                        cursor: value["next_cursor"].as_u64().unwrap_or(0) as usize,
                        stop: false,
                    },
                    "Next output page",
                ));
            }
            let _ = write!(
                out,
                "<pre>{}</pre>",
                escape(value["output"].as_str().unwrap_or(""))
            );
            if value["truncated"] == true {
                let _ = write!(
                    out,
                    "<p>Output truncated; {} bytes discarded.</p>",
                    value["dropped_bytes"]
                );
            }
            if value["cleanup_pending"] == true {
                out.push_str("<p>Cleanup is not confirmed. Capacity remains occupied; Stop job retries cleanup.</p>");
            }
        }
    }
    out.push_str("</div></section>");
    out
}

fn live(value: &Value) -> String {
    let mut out = String::from(
        "<section role=\"region\" aria-label=\"Live subagent output\"><h3>Live output</h3>",
    );
    if let Some(error) = value["error"].as_str() {
        let _ = write!(out, "<p>Unavailable: {}</p></section>", escape(error));
        return out;
    }
    if value["running"] != true {
        out.push_str("<p>No active invocation on this host. Stored history is not a complete outcome ledger.</p>");
    }
    if value["clipped"] == true {
        out.push_str("<p>Live output clipped; stored transcript remains available.</p>");
    }
    let mut text = String::new();
    for event in value["events"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(label) = event["label"].as_str() {
            let _ = writeln!(text, "{label}");
        }
        if let Some(delta) = event["text"].as_str() {
            text.push_str(delta);
        }
    }
    let _ = write!(out, "<pre>{}</pre></section>", escape(&text));
    out
}

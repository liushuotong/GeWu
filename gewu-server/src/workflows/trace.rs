//! Public attempt activity; private model reasoning never crosses this boundary.
use anyhow::{Context, Result};
use gewu_core::{
    redaction::{redact_output, redact_stream_prefix, redact_text},
    types::AgentEvent,
};
use gewu_graph::runtime::NodeContext;
use gewu_tools::workflow::script::sha256;
use serde_json::{Value, json};
use std::{fs, io::Write, path::PathBuf};

pub(super) struct Recorder<'a> {
    ctx: &'a NodeContext,
    root: PathBuf,
    seq: u64,
    text: Vec<u8>,
    published: usize,
}
impl<'a> Recorder<'a> {
    pub async fn new(ctx: &'a NodeContext) -> Result<Self> {
        let root = ctx
            .work_dir
            .as_ref()
            .and_then(|p| p.parent())
            .context("Attempt root unavailable")?
            .join("trace");
        fs::create_dir_all(&root)?;
        ctx.observe(
            "trace-start".into(),
            json!({"type":"ask_started","trace_version":1}),
        )
        .await?;
        Ok(Self {
            ctx,
            root,
            seq: 0,
            text: vec![],
            published: 0,
        })
    }
    async fn observe(&mut self, mut value: Value, detail: Option<&str>) -> Result<()> {
        self.seq += 1;
        if let Some(text) = detail {
            let text = scrub_text(text, 0);
            let original = text.as_bytes();
            let bytes = super::inspection::preview(&text, 2 * 1024 * 1024).into_bytes();
            let name = format!("{}.txt", self.seq);
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.root.join(&name))?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            value["detail"] = json!({"name":name,"bytes":bytes.len(),"sha256":sha256(&bytes),"original_bytes":original.len(),"original_sha256":sha256(original),"truncated":bytes.len()!=original.len()});
        }
        self.ctx
            .observe(format!("trace-{}", self.seq), value)
            .await?;
        Ok(())
    }
    pub fn content(&mut self, delta: &str) {
        self.text.extend_from_slice(delta.as_bytes());
    }
    pub async fn flush(&mut self, complete: bool) -> Result<()> {
        // The growing safe prefix retains a split configured secret until it is complete.
        let safe = redact_stream_prefix(&self.text, complete);
        while self.published < safe.len() {
            let part = super::inspection::preview(&safe[self.published..], 4096);
            self.published += part.len();
            self.observe(json!({"type":"content_delta","text":part}), None)
                .await?;
            if !complete {
                break;
            }
        }
        if complete {
            self.text.clear();
            self.published = 0;
        }
        Ok(())
    }
    pub async fn event(&mut self, event: &AgentEvent) -> Result<()> {
        let (value, detail) = match event {
            AgentEvent::ContentDelta { delta } => {
                self.content(delta);
                return Ok(());
            }
            AgentEvent::ReasoningDelta { .. } => return Ok(()),
            AgentEvent::ToolStart {
                tool,
                input,
                invocation_id,
            } => {
                let cleaned = scrub_text(input, 0);
                (
                    json!({"type":"tool_start","tool":tool,"invocation_id":invocation_id,"status":"running","message":super::inspection::preview(&cleaned,400)}),
                    Some(cleaned),
                )
            }
            AgentEvent::ToolFinish {
                tool,
                output,
                invocation_id,
                ..
            } => (
                json!({"type":"tool_finish","tool":tool,"invocation_id":invocation_id,"status":if output.starts_with("Error:"){"error"}else{"completed"},"message":super::inspection::preview(&scrub_text(output,0),400)}),
                Some(output.clone()),
            ),
            AgentEvent::ToolProgress {
                tool,
                message,
                invocation_id,
            } => (
                json!({"type":"tool_progress","tool":tool,"invocation_id":invocation_id,"message":super::inspection::preview(&redact_text(message),600)}),
                None,
            ),
            AgentEvent::Retrying {
                message,
                attempt,
                delay_secs,
                ..
            } => (
                json!({"type":"retrying","message":super::inspection::preview(&redact_text(message),600),"request_attempt":attempt,"delay_secs":delay_secs}),
                None,
            ),
            AgentEvent::Status { message } => (
                json!({"type":"status","message":super::inspection::preview(&redact_text(message),600)}),
                None,
            ),
            AgentEvent::Usage {
                used_tokens,
                context_limit,
                provider,
                measured,
            } => (
                json!({"type":"usage","used_tokens":used_tokens,"context_limit":context_limit,"provider":provider,"measured":measured}),
                None,
            ),
            AgentEvent::Finish { .. } => {
                (json!({"type":"ask_finished","coverage":"complete"}), None)
            }
            AgentEvent::Error { error } => (
                json!({"type":"error","message":super::inspection::preview(&redact_text(error),600)}),
                None,
            ),
            _ => return Ok(()),
        };
        self.flush(true).await?;
        self.observe(value, detail.as_deref()).await
    }
    pub async fn stopped(&mut self, kind: &str) -> Result<()> {
        self.flush(true).await?;
        self.observe(json!({"type":kind,"coverage":"interrupted"}), None)
            .await
    }
}

// Tool envelopes often carry another JSON document in an input/output string.
pub(super) fn scrub_text(text: &str, depth: usize) -> String {
    if depth >= 8 {
        return redact_output(text);
    }
    match serde_json::from_str::<Value>(text) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => {
            fn nested(v: Value, depth: usize) -> Value {
                match v {
                    Value::String(s) => json!(scrub_text(&s, depth + 1)),
                    Value::Array(a) => {
                        Value::Array(a.into_iter().map(|v| nested(v, depth)).collect())
                    }
                    Value::Object(a) => {
                        Value::Object(a.into_iter().map(|(k, v)| (k, nested(v, depth))).collect())
                    }
                    other => other,
                }
            }
            redact_output(&nested(v, depth).to_string())
        }
        _ => redact_text(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batched_text_holds_secret_prefixes_and_large_receipts_are_explicitly_bounded() {
        gewu_core::redaction::register_secret("recorder-test-secret");
        let root = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = NodeContext {
            work_dir: Some(root.path().join("work")),
            observations: Some(tx),
            ..Default::default()
        };
        let mut recorder = Recorder::new(&ctx).await.unwrap();
        recorder.content("visible recorder-test-");
        recorder.flush(false).await.unwrap();
        recorder.content("secret 中文");
        recorder.flush(true).await.unwrap();
        let output=json!({"output":json!({"api_key":"nested-never-show"}).to_string(),"body":"x".repeat(2*1024*1024+100)}).to_string();
        recorder
            .event(&AgentEvent::ToolFinish {
                tool: "read_file".into(),
                invocation_id: Some("call".into()),
                title: String::new(),
                output,
                metadata: Default::default(),
            })
            .await
            .unwrap();
        let mut text = String::new();
        let mut receipt = None;
        while let Ok((_, event)) = rx.try_recv() {
            if let Some(t) = event["text"].as_str() {
                text.push_str(t);
            }
            if event["type"] == "tool_finish" {
                receipt = Some(event["detail"].clone());
            }
        }
        assert_eq!(text, "visible [redacted] 中文");
        let receipt = receipt.unwrap();
        assert_eq!(receipt["truncated"], true);
        assert!(receipt["bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
        let path = root
            .path()
            .join("trace")
            .join(receipt["name"].as_str().unwrap());
        let bytes = fs::read(path).unwrap();
        assert_eq!(receipt["sha256"], sha256(&bytes));
        assert!(
            !String::from_utf8(bytes)
                .unwrap()
                .contains("nested-never-show")
        );
    }
}

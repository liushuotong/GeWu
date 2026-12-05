//! Bounded public activity for ordinary synchronous tasks; no execution ledger.
use gewu_core::types::AgentEvent;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct TraceBook(Mutex<HashMap<String, Live>>);
struct Live {
    invocation_id: String,
    seq: u64,
    events: VecDeque<Value>,
    bytes: usize,
    clipped: bool,
}
pub struct LiveTrace {
    book: Arc<TraceBook>,
    child: String,
}

impl TraceBook {
    pub fn start(self: &Arc<Self>, child: &str, invocation_id: &str) -> anyhow::Result<LiveTrace> {
        let mut live = self.0.lock().unwrap();
        anyhow::ensure!(!live.contains_key(child), "subagent already running");
        anyhow::ensure!(live.len() < 256, "host subagent limit reached");
        live.insert(
            child.into(),
            Live {
                invocation_id: invocation_id.into(),
                seq: 0,
                events: VecDeque::new(),
                bytes: 0,
                clipped: false,
            },
        );
        Ok(LiveTrace {
            book: self.clone(),
            child: child.into(),
        })
    }
    pub fn snapshot(&self, child: &str) -> Value {
        self.0.lock().unwrap().get(child).map(|live| {
            let events:Vec<Value>=live.events.iter().map(|event| {
                if let Some(text)=event["text"].as_str() {json!({"text":gewu_core::redaction::redact_stream_prefix(text.as_bytes(),false)})} else {event.clone()}
            }).collect();
            json!({"running":true,"invocation_id":live.invocation_id,"seq":live.seq,"events":events,"clipped":live.clipped})
        }).unwrap_or_else(||json!({"running":false}))
    }
}
impl LiveTrace {
    pub fn event(&self, event: &AgentEvent) {
        let value = match event {
            AgentEvent::ContentDelta { delta } => json!({"text":delta}),
            AgentEvent::ToolStart { tool, .. } => json!({"label":format!("Started {tool}")}),
            AgentEvent::ToolFinish { tool, .. } => json!({"label":format!("Finished {tool}")}),
            AgentEvent::Error { error } => json!({"label":error}),
            _ => return,
        };
        let value = if value["text"].is_string() {
            value
        } else {
            gewu_core::redaction::redact_value(value)
        };
        let mut book = self.book.0.lock().unwrap();
        let Some(live) = book.get_mut(&self.child) else {
            return;
        };
        live.seq += 1;
        if let Some(delta) = value["text"].as_str()
            && let Some(last) = live.events.back_mut()
            && let Some(previous) = last["text"].as_str()
        {
            if previous.len() + delta.len() > 48 * 1024 {
                // Keep a redactable prefix rather than expose a secret split by clipping.
                live.clipped = true;
                return;
            }
            let old = last.to_string().len();
            *last = json!({"text":format!("{previous}{delta}")});
            live.bytes = live.bytes - old + last.to_string().len();
        } else {
            let size = value.to_string().len();
            if size > 16384 {
                live.clipped = true;
                return;
            }
            live.bytes += size;
            live.events.push_back(value);
        }
        while live.bytes > 256 * 1024 || live.events.len() > 256 {
            if let Some(value) = live.events.pop_front() {
                live.bytes -= value.to_string().len();
                live.clipped = true;
            }
        }
    }
}
impl Drop for LiveTrace {
    fn drop(&mut self) {
        self.book.0.lock().unwrap().remove(&self.child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_views_are_bounded_public_redacted_and_separate_each_resume() {
        let book = Arc::new(TraceBook::default());
        let trace = book.start("child", "first").unwrap();
        assert!(book.start("child", "second").is_err());
        gewu_core::redaction::register_secret("trace-split-secret");
        trace.event(&AgentEvent::ReasoningDelta {
            delta: "private reasoning".into(),
        });
        trace.event(&AgentEvent::ContentDelta {
            delta: "trace-split-".into(),
        });
        trace.event(&AgentEvent::ContentDelta {
            delta: "secret public text\n".into(),
        });
        let snapshot = book.snapshot("child");
        assert!(!snapshot.to_string().contains("private reasoning"));
        assert!(!snapshot.to_string().contains("trace-split-"));
        assert_eq!(snapshot["events"][0]["text"], "[redacted] public text\n");
        for _ in 0..1000 {
            trace.event(&AgentEvent::ToolStart {
                tool: "read_file".into(),
                input: "unpublished arguments".into(),
                invocation_id: None,
            });
        }
        let snapshot = book.snapshot("child");
        assert!(snapshot.to_string().len() < 300 * 1024);
        assert_eq!(snapshot["clipped"], true);
        assert!(!snapshot.to_string().contains("unpublished arguments"));
        drop(trace);
        assert_eq!(book.snapshot("child")["running"], false);
        let _trace = book.start("child", "second").unwrap();
        assert_eq!(book.snapshot("child")["invocation_id"], "second");
        assert_eq!(book.snapshot("child")["seq"], 0);
    }
}

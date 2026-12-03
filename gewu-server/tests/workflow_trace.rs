use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use gewu_core::{
    traits::{LlmProvider, Tool},
    types::{Message, ProviderEvent},
};
use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    bootstrap::ModelEntry,
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Provider {
    requests: AtomicUsize,
    waiting: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}
#[async_trait]
impl LlmProvider for Provider {
    fn build(
        &self,
        messages: &[Message],
        _: &[Arc<dyn Tool>],
    ) -> Result<Value, Box<dyn Error + Send + Sync>> {
        Ok(json!({"messages":messages}))
    }
    async fn send<'a>(
        &'a self,
        _: Value,
    ) -> Result<
        BoxStream<'a, Result<ProviderEvent, Box<dyn Error + Send + Sync>>>,
        Box<dyn Error + Send + Sync>,
    > {
        let events = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![
                ProviderEvent::ReasoningDelta {
                    delta: "PRIVATE-REASONING-CONTENT".into(),
                },
                ProviderEvent::ToolCallStart {
                    id: "one".into(),
                    name: "read_file".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "one".into(),
                    delta: json!({"file_path":".","api_key":"never-expose"}).to_string(),
                },
                ProviderEvent::ToolCallStart {
                    id: "two".into(),
                    name: "read_file".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "two".into(),
                    delta: json!({"file_path":"/outside-attempt"}).to_string(),
                },
                ProviderEvent::Finish {
                    reason: Some("tool_calls".into()),
                },
            ]
        } else {
            self.waiting.notify_one();
            self.release.notified().await;
            vec![
                ProviderEvent::ContentDelta {
                    delta: "中文 public trace-sec".into(),
                },
                ProviderEvent::ContentDelta {
                    delta: format!("ret-unsafe {}finished", "long public activity ".repeat(600)),
                },
                ProviderEvent::Finish { reason: None },
            ]
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
    async fn list_models(&self) -> Result<Vec<String>, Box<dyn Error + Send + Sync>> {
        Ok(vec!["fixture".into()])
    }
}
async fn call(s: &Arc<WorkflowService>, root: &std::path::Path, args: Value) -> Value {
    s.handle(
        "owner",
        root,
        serde_json::from_value::<WorkflowAction>(args).unwrap(),
    )
    .await
}

// Missing driver event capture loses live tools, call identity, failures and the terminal text tail.
#[tokio::test]
async fn live_tools_are_durable_scoped_redacted_and_finish_tail_is_readable() {
    gewu_core::redaction::register_secret("trace-secret-unsafe");
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let waiting = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let provider = Arc::new(Provider {
        requests: AtomicUsize::new(0),
        waiting: waiting.clone(),
        release: release.clone(),
    });
    let entry = ModelEntry {
        provider,
        provider_name: "fixture".into(),
        label: "fixture".into(),
        context_limit: 10000,
        default_effort: None,
        effort_providers: BTreeMap::new(),
        supports_reasoning_effort: false,
        configuration_id: "fixture".into(),
    };
    let host = WorkflowHost::new(
        pool.clone(),
        ModelCatalog {
            default: "local/fixture".into(),
            entries: Arc::new(BTreeMap::from([("local/fixture".into(), entry)])),
        },
        vec![],
        Arc::new(BTreeMap::new()),
        Default::default(),
    );
    let s = WorkflowService::new(pool.clone(), root.path().join("runs"), Arc::new(host))
        .await
        .unwrap();
    let source = "schema_version: 1\nname: trace\nnodes:\n - id: agent\n   uses: '@basic_agent'\n   with: {base: explore, model: local/fixture, tools: [read_file], prompt: 'Read evidence.'}\n   outputs: {answer: {type: text}}\n";
    s.submit("owner", root.path(), "live", source)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), waiting.notified())
        .await
        .unwrap();
    let events = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let events = call(&s, root.path(), json!({"action":"events","run_id":"live"})).await;
            if events["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["data"]["type"] == "tool_start")
                .count()
                == 2
            {
                break events;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(events["ok"], true, "{events}");
    let items = events["data"]["items"].as_array().unwrap();
    let starts = items
        .iter()
        .filter(|e| e["data"]["type"] == "tool_start")
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 2, "{events}");
    assert_ne!(
        starts[0]["data"]["invocation_id"],
        starts[1]["data"]["invocation_id"]
    );
    assert_eq!(s.get("owner", "live").await.unwrap().status, "running");
    let activation = starts[0]["activation_id"].as_str().unwrap().to_owned();
    let start_seq = starts[0]["seq"].as_u64().unwrap();
    let detail=call(&s,root.path(),json!({"action":"read_trace_output","run_id":"live","activation_id":activation,"attempt":1,"reference":{"kind":"event","seq":start_seq}})).await;
    assert_eq!(detail["ok"], true, "{detail}");
    assert_eq!(
        detail["data"]["original_sha256"], detail["data"]["sha256"],
        "A complete receipt reports the same original and retained identity"
    );
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(detail["data"]["content_base64"].as_str().unwrap())
        .unwrap();
    assert!(!String::from_utf8(raw).unwrap().contains("never-expose"));
    let wrong=call(&s,root.path(),json!({"action":"read_trace_output","run_id":"live","activation_id":activation,"attempt":2,"reference":{"kind":"event","seq":start_seq}})).await;
    assert_eq!(wrong["ok"], false);
    release.notify_one();
    assert_eq!(s.wait("owner", "live").await.unwrap().status, "succeeded");
    let all = call(
        &s,
        root.path(),
        json!({"action":"events","run_id":"live","activation_id":activation,"attempt":1}),
    )
    .await;
    let text = all.to_string();
    assert!(
        all["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["data"]["type"] == "usage" && e["data"]["used_tokens"].is_u64()),
        "Usage events must include their recorded counters"
    );
    assert!(text.contains("finished"), "{all}");
    let content = all["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["data"]["type"] == "content_delta")
        .map(|e| e["data"]["text"].as_str().unwrap())
        .collect::<String>();
    assert_eq!(
        content,
        format!(
            "中文 public [redacted] {}finished",
            "long public activity ".repeat(600)
        ),
        "Live text must not silently lose middle chunks"
    );
    assert!(!text.contains("PRIVATE-REASONING-CONTENT"));
    assert!(!text.contains("trace-secret-unsafe"));
    assert!(
        all["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["data"]["type"] == "ask_finished")
    );
    let get = s.get("owner", "live").await.unwrap();
    assert_eq!(get.progress["trace_source"], "events");
    let page = call(
        &s,
        root.path(),
        json!({"action":"events","run_id":"live","after":start_seq,"limit":1}),
    )
    .await;
    assert_eq!(page["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["data"]["has_more"], true);
    let persisted: Vec<String> =
        sqlx::query_scalar("SELECT record_json FROM gg_events WHERE instance_id='live'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(!persisted.join("").contains("PRIVATE-REASONING-CONTENT"));
}

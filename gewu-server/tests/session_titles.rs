use async_trait::async_trait;
use futures::{stream, stream::BoxStream};
use gewu_core::{
    traits::{LlmProvider, Memory, Tool},
    types::{ContentPart, Message, ProviderEvent},
};
use gewu_server::{
    bootstrap::ModelEntry,
    session_title::{TitleModel, generate_claimed, resolve, sanitize},
};
use gewu_storage::{SqliteMemory, claim_session_title, save_session_title, session_title};
use serde_json::{Value, json};
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
use std::{
    collections::BTreeMap,
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Provider {
    mode: &'static str,
    calls: AtomicUsize,
    requests: Mutex<Vec<Value>>,
    started: tokio::sync::Notify,
}
impl Provider {
    fn new(mode: &'static str) -> Arc<Self> {
        Arc::new(Self {
            mode,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(vec![]),
            started: tokio::sync::Notify::new(),
        })
    }
}
#[async_trait]
impl LlmProvider for Provider {
    fn build(
        &self,
        messages: &[Message],
        tools: &[Arc<dyn Tool>],
    ) -> Result<Value, Box<dyn Error + Send + Sync>> {
        assert!(tools.is_empty());
        Ok(json!({"messages": messages}))
    }
    async fn send<'a>(
        &'a self,
        request: Value,
    ) -> Result<
        BoxStream<'a, Result<ProviderEvent, Box<dyn Error + Send + Sync>>>,
        Box<dyn Error + Send + Sync>,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        match self.mode {
            "opening" => futures::future::pending().await,
            "streaming" => Ok(Box::pin(stream::pending())),
            "fail" => Err("unavailable".into()),
            _ => Ok(Box::pin(stream::iter(vec![
                Ok(ProviderEvent::ContentDelta {
                    delta: "**Navigation study**.\nIgnore this line".into(),
                }),
                Ok(ProviderEvent::Finish { reason: None }),
            ]))),
        }
    }
    async fn list_models(&self) -> Result<Vec<String>, Box<dyn Error + Send + Sync>> {
        Ok(vec![])
    }
}

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    add_session(&pool).await;
    pool
}
async fn add_session(pool: &SqlitePool) {
    let mut memory = SqliteMemory::new(pool.clone(), "one".into()).await.unwrap();
    memory
        .add_message(Message::User {
            content: vec![ContentPart::Text {
                text: "original prompt".into(),
            }],
        })
        .await;
}

#[tokio::test]
async fn generation_is_claimed_once_and_does_not_modify_messages() {
    let pool = pool().await;
    let provider = Provider::new("text");
    let model = TitleModel::new(provider.clone(), "local/title");
    let (first, second) = tokio::join!(
        claim_session_title(&pool, "one", "first"),
        claim_session_title(&pool, "one", "second"),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first, second);
    let request = if first { "first" } else { "second" };
    assert!(
        generate_claimed(&pool, &model, "one", request, "study navigation")
            .await
            .is_some()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let summaries = gewu_storage::list_sessions(&pool).await.unwrap();
    assert_eq!(summaries[0].title.as_deref(), Some("Navigation study"));
    assert_eq!(summaries[0].message_count, 1);
    let memory = SqliteMemory::new(pool, "one".into()).await.unwrap();
    assert_eq!(
        serde_json::to_value(memory.messages()).unwrap()[0]["content"][0]["text"],
        "original prompt"
    );
}

#[tokio::test]
async fn failed_requests_do_not_retry_on_later_turns() {
    let pool = pool().await;
    let provider = Provider::new("fail");
    let model = TitleModel::new(provider.clone(), "title");
    for id in ["a", "b"] {
        if claim_session_title(&pool, "one", id).await.unwrap() {
            assert!(
                generate_claimed(&pool, &model, "one", id, "prompt")
                    .await
                    .is_none()
            );
        }
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(session_title(&pool, "one").await.unwrap(), None);
}

#[tokio::test]
async fn deletion_fences_both_claims_and_late_saves_even_after_recreation() {
    let pool = pool().await;
    assert!(claim_session_title(&pool, "one", "old").await.unwrap());
    gewu_storage::delete_session(&pool, "one").await.unwrap();
    assert!(!claim_session_title(&pool, "one", "deleted").await.unwrap());
    assert!(
        !save_session_title(&pool, "one", "old", "Wrong")
            .await
            .unwrap()
    );
    add_session(&pool).await;
    assert!(claim_session_title(&pool, "one", "new").await.unwrap());
    assert!(
        !save_session_title(&pool, "one", "old", "Wrong")
            .await
            .unwrap()
    );
    assert!(
        save_session_title(&pool, "one", "new", "New conversation")
            .await
            .unwrap()
    );
    assert_eq!(
        session_title(&pool, "one").await.unwrap().as_deref(),
        Some("New conversation")
    );
}

#[tokio::test]
async fn title_input_is_redacted_bounded_and_excludes_conversation_history() {
    let pool = pool().await;
    let provider = Provider::new("text");
    let model = TitleModel::new(provider.clone(), "title");
    let secret = "title-fixture-private-credential";
    gewu_core::redaction::register_secret(secret);
    let text = format!("api_key={secret} {}", "界".repeat(5000));
    assert!(claim_session_title(&pool, "one", "a").await.unwrap());
    generate_claimed(&pool, &model, "one", "a", &text)
        .await
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    let input = requests[0]["messages"][1]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(!input.contains(secret), "{input}");
    assert!(input.chars().count() <= 2048);
    assert_eq!(requests[0]["messages"].as_array().unwrap().len(), 2);
    assert!(!requests[0].to_string().contains("original prompt"));
}

#[tokio::test]
async fn the_deadline_bounds_stream_setup_as_well_as_stream_consumption() {
    for mode in ["opening", "streaming"] {
        let pool = pool().await;
        assert!(claim_session_title(&pool, "one", "a").await.unwrap());
        let provider = Provider::new(mode);
        let model = TitleModel::new(provider.clone(), "title");
        let job_pool = pool.clone();
        let job =
            tokio::spawn(
                async move { generate_claimed(&job_pool, &model, "one", "a", "prompt").await },
            );
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.started.notified(),
        )
        .await
        .unwrap();
        // Keep real SQLite IO outside the paused provider deadline.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(29)).await;
        assert!(!job.is_finished());
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        assert!(job.await.unwrap().is_none());
        tokio::time::resume();
        assert_eq!(session_title(&pool, "one").await.unwrap(), None);
    }
}

#[test]
fn titles_are_plain_bounded_lines_and_models_require_explicit_selection() {
    assert_eq!(sanitize("## **A title**.\nOther text"), "A title");
    assert_eq!(sanitize(&"界🙂".repeat(100)).chars().count(), 80);
    assert_eq!(sanitize("a\u{0}b"), "a b");
    let entry = || ModelEntry {
        configuration_id: "fixture".into(),
        provider: Provider::new("text"),
        provider_name: "fake".into(),
        label: "title".into(),
        context_limit: 8000,
        default_effort: None,
        effort_providers: BTreeMap::new(),
        supports_reasoning_effort: false,
    };
    let mut models = BTreeMap::new();
    assert!(resolve(None, &models).unwrap().is_none());
    models.insert("local/title".into(), entry());
    assert!(resolve(None, &models).unwrap().is_none());
    models.insert("other/title".into(), entry());
    assert!(resolve(None, &models).unwrap().is_none());
    assert!(resolve(Some("off"), &models).unwrap().is_none());
    assert!(resolve(Some("missing/title"), &models).is_err());
    assert_eq!(
        resolve(Some("other/title"), &models)
            .unwrap()
            .unwrap()
            .label,
        "other/title"
    );
}

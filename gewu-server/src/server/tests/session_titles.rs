use super::*;
use crate::session_title::TitleModel;
use std::time::Duration;

fn titled_state(
    primary: Arc<dyn gewu_core::traits::LlmProvider>,
    title: &Arc<RecordingLlm>,
) -> Arc<ServerState> {
    let mut state = server_state_with(primary);
    Arc::get_mut(&mut state).unwrap().bootstrap.titles =
        Some(Arc::new(TitleModel::new(title.clone(), "title")));
    state
}

async fn connect(
    state: &Arc<ServerState>,
    session_id: Option<&str>,
) -> (
    String,
    mpsc::Sender<String>,
    mpsc::Receiver<String>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (input, mut output, connection) = spawn_connection(state.clone()).await;
    input
        .send(
            serde_json::json!({"id":0,"op":"subscribe_session","session_id":session_id})
                .to_string(),
        )
        .await
        .unwrap();
    let ready = recv_json(&mut output).await;
    let id = ready["session_id"].as_str().unwrap().to_string();
    assert_eq!(recv_json(&mut output).await["type"], "session_snapshot");
    (id, input, output, connection)
}

async fn until(output: &mut mpsc::Receiver<String>, kind: &str) -> Value {
    loop {
        let frame = recv_json(output).await;
        if frame["type"] == kind || frame["event"]["type"] == kind {
            return frame;
        }
        if kind == "interrupted" && frame["type"] == "error" && frame["error"] == "interrupted" {
            continue;
        }
        assert_ne!(frame["type"], "error", "{frame}");
    }
}

async fn history(state: &ServerState, id: &str) -> Value {
    let rows = gewu_storage::load_session(&state.bootstrap.pool, id)
        .await
        .unwrap();
    serde_json::to_value(
        rows.into_iter()
            .map(|row| {
                serde_json::json!({
                    "id":row.id, "at":row.created_at, "message":row.message,
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

async fn ask(input: &mpsc::Sender<String>, output: &mut mpsc::Receiver<String>, text: &str) {
    input
        .send(serde_json::json!({"id":1,"op":"ask","prompt":text}).to_string())
        .await
        .unwrap();
    until(output, "result").await;
}

#[tokio::test]
async fn a_late_title_follows_the_current_turn_and_replays_without_another_model_call() {
    let title = RecordingLlm::gated();
    let state = titled_state(TestLlm::plain(), &title);
    let (id, input, mut output, connection) = connect(&state, None).await;
    let (_, watch_input, mut watch, watch_connection) = connect(&state, Some(&id)).await;
    ask(&input, &mut output, "first raw prompt").await;
    tokio::time::timeout(Duration::from_secs(30), title.wait_for_first_send())
        .await
        .unwrap();
    assert!(!state.busy_sessions.lock().await.contains(&id));
    ask(&input, &mut output, "a later request").await;
    let before = history(&state, &id).await;
    title.release_first_send();
    let event = until(&mut watch, "session_title").await;
    assert_eq!(event["event"]["session_id"], id);
    assert_eq!(event["event"]["title"], "ok");
    assert_eq!(title.requests(), vec![vec!["first raw prompt".to_string()]]);
    let (_, replay_input, mut replay, replay_connection) = connect(&state, Some(&id)).await;
    assert_eq!(
        until(&mut replay, "session_title").await["event"]["title"],
        "ok"
    );
    assert_eq!(title.requests().len(), 1);
    assert_eq!(history(&state, &id).await, before);
    drop(input);
    drop(watch_input);
    drop(replay_input);
    connection.await.unwrap().unwrap();
    watch_connection.await.unwrap().unwrap();
    replay_connection.await.unwrap().unwrap();
    state.shutdown_turns().await;
}

struct FailedTurn;
#[async_trait::async_trait]
impl gewu_core::traits::LlmProvider for FailedTurn {
    fn build(
        &self,
        _: &[Message],
        _: &[Arc<dyn gewu_core::traits::Tool>],
    ) -> std::result::Result<Value, Box<dyn Error + Send + Sync>> {
        Ok(serde_json::json!({}))
    }
    async fn send<'a>(
        &'a self,
        _: Value,
    ) -> std::result::Result<
        futures::stream::BoxStream<
            'a,
            std::result::Result<gewu_core::types::ProviderEvent, Box<dyn Error + Send + Sync>>,
        >,
        Box<dyn Error + Send + Sync>,
    > {
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            gewu_core::types::ProviderEvent::Error {
                error: "failed turn".into(),
            },
        )])))
    }
    async fn list_models(&self) -> std::result::Result<Vec<String>, Box<dyn Error + Send + Sync>> {
        Ok(vec![])
    }
}

#[tokio::test]
async fn a_terminal_error_is_not_mistaken_for_successful_worker_join() {
    let title = RecordingLlm::gated();
    let state = titled_state(Arc::new(FailedTurn), &title);
    let (_, input, mut output, connection) = connect(&state, None).await;
    input
        .send(r#"{"id":1,"op":"ask","prompt":"fail"}"#.into())
        .await
        .unwrap();
    until(&mut output, "error").await;
    assert!(title.requests().is_empty());
    drop(input);
    connection.await.unwrap().unwrap();
    state.shutdown_turns().await;
}

#[tokio::test]
async fn a_user_stop_does_not_request_a_title() {
    let title = RecordingLlm::gated();
    let primary = RecordingLlm::gated();
    let state = titled_state(primary.clone(), &title);
    let (_, input, mut output, connection) = connect(&state, None).await;
    input
        .send(r#"{"id":1,"op":"ask","prompt":"stop this"}"#.into())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), primary.wait_for_first_send())
        .await
        .unwrap();
    input
        .send(r#"{"id":2,"op":"interrupt"}"#.into())
        .await
        .unwrap();
    until(&mut output, "interrupted").await;
    assert!(title.requests().is_empty());
    drop(input);
    connection.await.unwrap().unwrap();
    state.shutdown_turns().await;
}

#[tokio::test]
async fn inbox_auto_continuation_does_not_request_a_second_title_or_lose_the_pending_one() {
    let title = RecordingLlm::gated();
    let primary = RecordingLlm::gated();
    primary.release_first_send();
    let state = titled_state(primary.clone(), &title);
    let (id, input, mut output, connection) = connect(&state, None).await;
    let (_, watch_input, mut watch, watch_connection) = connect(&state, Some(&id)).await;
    ask(&input, &mut output, "run a workflow").await;
    until(&mut watch, "result").await;
    tokio::time::timeout(Duration::from_secs(30), title.wait_for_first_send())
        .await
        .unwrap();
    let owner = state.sessions.lock().await[&id].clone();
    owner
        .inbox
        .steering
        .notify(gewu_core::agent::BackgroundNotification {
            source: "workflow".into(),
            id: "finished-run".into(),
            status: "completed".into(),
            output: "finished".into(),
        });
    until(&mut watch, "result").await;
    assert_eq!(primary.requests().len(), 2);
    assert_eq!(title.requests().len(), 1);
    title.release_first_send();
    assert_eq!(
        until(&mut watch, "session_title").await["event"]["session_id"],
        id
    );
    assert_eq!(title.requests(), vec![vec!["run a workflow".to_string()]]);
    drop(input);
    drop(watch_input);
    connection.await.unwrap().unwrap();
    watch_connection.await.unwrap().unwrap();
    state.shutdown_turns().await;
}

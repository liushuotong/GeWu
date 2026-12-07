//! Optional, one-shot session labels; never part of the agent's conversation.
use crate::bootstrap::ModelEntry;
use anyhow::{Context, Result};
use futures::StreamExt;
use gewu_core::{
    traits::LlmProvider,
    types::{ContentPart, Message, ProviderEvent},
};
use sqlx::SqlitePool;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub struct TitleModel {
    provider: Arc<dyn LlmProvider>,
    pub label: String,
}
impl TitleModel {
    pub fn new(provider: Arc<dyn LlmProvider>, label: impl Into<String>) -> Self {
        Self {
            provider,
            label: label.into(),
        }
    }
}

pub fn resolve(
    configured: Option<&str>,
    models: &BTreeMap<String, ModelEntry>,
) -> Result<Option<Arc<TitleModel>>> {
    if let Some(selector) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        if selector == "off" {
            return Ok(None);
        }
        let entry = models.get(selector).with_context(|| {
            format!("unknown title model `{selector}`; configure it or set `off`")
        })?;
        return Ok(Some(Arc::new(TitleModel::new(
            entry.provider.clone(),
            selector,
        ))));
    }
    let mut aliases = models
        .iter()
        .filter(|(key, _)| key.rsplit('/').next() == Some("title"));
    let only = aliases.next();
    Ok(only
        .filter(|_| aliases.next().is_none())
        .map(|(key, entry)| Arc::new(TitleModel::new(entry.provider.clone(), key))))
}

pub async fn generate_once(
    pool: &SqlitePool,
    model: &TitleModel,
    session_id: &str,
    request_id: &str,
    first_prompt: &str,
) -> Option<String> {
    let result = async {
        if !gewu_storage::claim_session_title(pool, session_id, request_id).await? {
            return Ok(None);
        }
        let text = gewu_core::redaction::redact_text(first_prompt).chars().take(2048).collect();
        let messages = [
            Message::System { content: "Name this conversation with one short title in the user's language. Reply in plain text, without quotes, markdown, trailing punctuation or explanation.".into() },
            Message::User { content: vec![ContentPart::Text { text }] },
        ];
        // The deadline includes opening the stream, not just consuming it.
        let reply = tokio::time::timeout(Duration::from_secs(30), async {
            let mut stream = model.provider.stream_response(&messages, &[], None).await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            let mut reply = String::new();
            while let Some(event) = stream.next().await {
                match event.map_err(|error| anyhow::anyhow!(error.to_string()))? {
                    ProviderEvent::ContentDelta { delta } => {
                        reply.extend(delta.chars().take(4096 - reply.chars().count()));
                        if reply.chars().count() == 4096 { break; }
                    }
                    ProviderEvent::Error { error } => anyhow::bail!("{error}"),
                    _ => {}
                }
            }
            Ok::<_, anyhow::Error>(reply)
        }).await.context("title request exceeded 30 seconds")??;
        let title = sanitize(&gewu_core::redaction::redact_text(&reply));
        anyhow::ensure!(!title.is_empty(), "empty title");
        Ok::<_, anyhow::Error>(gewu_storage::save_session_title(pool, session_id, request_id, &title)
            .await?.then_some(title))
    }.await;
    match result {
        Ok(title) => title,
        Err(error) => {
            tracing::debug!(
                "Session title unavailable: {}",
                gewu_core::redaction::redact_text(&error.to_string())
            );
            None
        }
    }
}

pub fn sanitize(raw: &str) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let plain = line
        .trim_start_matches(['#', '*', '-', '>', ' ', '"', '\'', '`', '“', '‘'])
        .trim_end_matches([
            '"', '\'', '`', '”', '’', '*', '#', ' ', '.', '。', ',', '，', ':', '：', ';',
        ]);
    plain
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect::<String>()
        .trim_end()
        .to_string()
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Persists small per-session JSON values keyed by tool-chosen keys.
///
/// This is the seam for per-session tool state (todo lists, reminders,
/// scratchpads, ...): tools stay stateless and access their state through
/// [`ToolContext::session_state`](crate::types::ToolContext), while the
/// backing store decides where the values live (in memory, SQLite, ...).
///
/// Values are JSON-encoded strings; the typed accessors on
/// [`SessionState`] handle (de)serialization, so tool state types must
/// implement `serde::Serialize`/`Deserialize`.
#[async_trait]
pub trait SessionStateStore: Send + Sync {
    /// Loads the value stored for `key` in `session_id`, if any.
    async fn load(&self, session_id: &str, key: &str) -> anyhow::Result<Option<String>>;

    /// Stores `value` for `key` in `session_id`, replacing any previous value.
    async fn save(&self, session_id: &str, key: &str, value: String) -> anyhow::Result<()>;
}

/// Typed handle to per-session key/value state shared by tools.
///
/// Tools receive a clone of this handle on every [`ToolContext`](crate::types::ToolContext),
/// keeping the tools themselves stateless. Values are stored as JSON strings under a
/// tool-chosen key (e.g. `"todos"`) scoped to the current session, so state
/// survives process restarts when a persistent store is wired in.
#[derive(Clone)]
pub struct SessionState {
    store: Arc<dyn SessionStateStore>,
}

impl std::fmt::Debug for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionState").finish_non_exhaustive()
    }
}

impl SessionState {
    /// Creates a handle backed by the given store.
    pub fn new(store: Arc<dyn SessionStateStore>) -> Self {
        Self { store }
    }

    /// Creates a handle backed by a fresh in-memory store.
    ///
    /// This is the default for [`ToolContext::new`](crate::types::ToolContext::new);
    /// persistent backends inject themselves via
    /// [`ToolContext::with_session_state`](crate::types::ToolContext::with_session_state).
    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemorySessionStateStore::default()))
    }

    /// Reads and deserializes the value stored for `key`, if any.
    pub async fn read<T: DeserializeOwned>(
        &self,
        session_id: &str,
        key: &str,
    ) -> anyhow::Result<Option<T>> {
        match self.store.load(session_id, key).await? {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    /// Serializes and stores `value` for `key`, replacing any previous value.
    pub async fn write<T: Serialize>(
        &self,
        session_id: &str,
        key: &str,
        value: &T,
    ) -> anyhow::Result<()> {
        let value = serde_json::to_string(value)?;
        self.store.save(session_id, key, value).await
    }
}

/// In-memory [`SessionStateStore`], the default when no persistent backend
/// is wired in. State lives for as long as a clone of the store is held.
#[derive(Default)]
pub struct InMemorySessionStateStore {
    entries: Mutex<HashMap<(String, String), String>>,
}

#[async_trait]
impl SessionStateStore for InMemorySessionStateStore {
    async fn load(&self, session_id: &str, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .entries
            .lock()
            .expect("session state mutex poisoned")
            .get(&(session_id.to_string(), key.to_string()))
            .cloned())
    }

    async fn save(&self, session_id: &str, key: &str, value: String) -> anyhow::Result<()> {
        self.entries
            .lock()
            .expect("session state mutex poisoned")
            .insert((session_id.to_string(), key.to_string()), value);
        Ok(())
    }
}

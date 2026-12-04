#![allow(dead_code)]

use gewu_graph::{
    CompiledGraph, NodeResult, State,
    graph::plan::{BindingRegistry, GraphPlan},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{path::Path, time::Duration};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Data(pub Value);

impl State for Data {
    type Partial = Value;
    fn merge(&self, update: Value) -> Self {
        let mut state = self.0.as_object().cloned().unwrap_or_default();
        state.extend(update.as_object().cloned().unwrap_or_default());
        Self(Value::Object(state))
    }
}

pub async fn pool(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(10));
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

pub fn plan(nodes: &[&str], edges: &[(&str, &str)]) -> GraphPlan {
    serde_json::from_value(json!({
        "schema_version":1,"id":"recovery-fixture","revision":1,
        "state_schema":{"id":"data","version":1},"entry":nodes[0],
        "nodes":nodes.iter().map(|name|json!({"id":name,"handler":{"id":name,"version":1}})).collect::<Vec<_>>(),
        "edges":edges,
        "run_policy":{"capacities":{"worker":2}}
    })).unwrap()
}

pub fn registry(build: &str) -> BindingRegistry<Data> {
    let mut registry = BindingRegistry::new(build).unwrap();
    registry
        .register_state_schema("data", 1, json!({"type":"object"}))
        .unwrap();
    registry
}

pub fn graph() -> CompiledGraph<Data> {
    let mut registry = registry("store-fixture@1");
    registry
        .register_handler("work", 1, |_, _| async {
            NodeResult::Partial(json!({"value":7}))
        })
        .unwrap();
    plan(&["work"], &[]).validate_and_bind(&registry).unwrap()
}

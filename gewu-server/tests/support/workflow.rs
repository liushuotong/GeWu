#![allow(dead_code)]

use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub async fn service(pool: sqlx::SqlitePool, run_root: PathBuf) -> Arc<WorkflowService> {
    let host = WorkflowHost::new(
        pool.clone(),
        ModelCatalog {
            entries: Arc::new(BTreeMap::new()),
            default: "unused".into(),
        },
        vec![],
        Arc::new(BTreeMap::new()),
        Default::default(),
    );
    WorkflowService::new(pool, run_root, Arc::new(host))
        .await
        .unwrap()
}

pub async fn call(service: &Arc<WorkflowService>, root: &Path, args: Value) -> Value {
    let action = serde_json::from_value::<WorkflowAction>(args).expect("valid workflow action");
    service.handle("owner", root, action).await
}

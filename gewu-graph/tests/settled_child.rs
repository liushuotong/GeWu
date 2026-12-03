#![cfg(feature = "sqlite")]
mod support;

use gewu_graph::{
    NodeResult,
    runtime::GraphRuntime,
    store::{GraphStore, sqlite::SqliteStore},
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn isolated_trial_failure_reaches_comparison_and_then_review_without_faking_a_score() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(support::pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let mut registry = support::registry("settled-child@1");
    registry
        .register_handler("start", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    registry
        .register_handler("fail", 1, |_, _| async {
            NodeResult::Fail(gewu_graph::NodeError::new(
                "SCORER_FAILED",
                "fixture",
                false,
            ))
        })
        .unwrap();
    registry
        .register_handler("compare", 1, |_, ctx| async move {
            let outcome = ctx.exports["score"].value.as_ref().unwrap();
            assert_eq!(outcome["status"], "failed");
            assert!(outcome["output"].is_null());
            NodeResult::Partial(json!({"comparison":"failed trial retained"}))
        })
        .unwrap();
    registry
        .register_handler("review", 1, |state, _| async move {
            assert_eq!(state.0["comparison"], "failed trial retained");
            NodeResult::Partial(json!({"reviewed":true}))
        })
        .unwrap();
    let value = json!({"schema_version":1,"id":"root","revision":1,"state_schema":{"id":"data","version":1},"entry":"start","nodes":[
        {"id":"start","handler":{"id":"start","version":1}},
        {"id":"trial","settle_failure":true,"subgraph":{"schema_version":1,"id":"trial","revision":1,"state_schema":{"id":"data","version":1},"entry":"score","nodes":[{"id":"score","handler":{"id":"fail","version":1}}],"exports":{"score":{"node":"score","pointer":"/score"}}}},
        {"id":"compare","handler":{"id":"compare","version":1},"dependencies":[{"slot":"score","source":"trial","port":"score","mode":"settled"}]},
        {"id":"review","handler":{"id":"review","version":1}}
    ],"edges":[["start","trial"],["start","compare"],["compare","review"]]});
    let plan: gewu_graph::graph::plan::GraphPlan = serde_json::from_value(value).unwrap();
    let runtime =
        GraphRuntime::new(plan.validate_and_bind(&registry).unwrap()).with_store(store.clone());
    let result = runtime
        .run("campaign", support::Data(json!({})))
        .await
        .unwrap();
    assert_eq!(result.0["reviewed"], true);
    let parent = store.get("campaign").await.unwrap();
    let trial = parent
        .activations
        .values()
        .find(|a| a.node == "trial")
        .unwrap();
    let child = store
        .get(&trial.child.as_ref().unwrap().child_instance_id)
        .await
        .unwrap();
    assert_eq!(child.status, "failed");
    assert_eq!(child.activations.values().next().unwrap().attempts.len(), 1);
    assert!(
        parent
            .events
            .iter()
            .any(|e| e.data["kind"] == "child_failed_settled")
    );
    assert_eq!(
        runtime.resume("campaign").await.unwrap().0["reviewed"],
        true
    );
}

#[tokio::test]
async fn child_cleanup_failure_cannot_be_downgraded_to_a_settled_trial() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(support::pool(&dir.path().join("cleanup.db")).await)
            .await
            .unwrap(),
    );
    let mut registry = support::registry("settled-cleanup@1");
    registry
        .register_handler("start", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    registry
        .register_handler("fail", 1, |_, _| async {
            NodeResult::Fail(gewu_graph::NodeError::new(
                "SCORER_FAILED",
                "fixture",
                false,
            ))
        })
        .unwrap();
    registry
        .register_handler("compare", 1, |_, _| async {
            NodeResult::Partial(json!({"compared":true}))
        })
        .unwrap();
    registry
        .register_cleanup("cleanup", 1, |_| async {
            Err(gewu_graph::NodeError::new(
                "CLEANUP_FAILED",
                "owned process remains",
                false,
            ))
        })
        .unwrap();
    let value = json!({"schema_version":1,"id":"cleanup","revision":1,"state_schema":{"id":"data","version":1},"entry":"start","nodes":[
        {"id":"start","handler":{"id":"start","version":1}},
        {"id":"trial","settle_failure":true,"subgraph":{"schema_version":1,"id":"trial","revision":1,"state_schema":{"id":"data","version":1},"entry":"score","nodes":[{"id":"score","handler":{"id":"fail","version":1},"cleanup":{"id":"cleanup","version":1}}],"exports":{"score":{"node":"score","pointer":"/score"}}}},
        {"id":"compare","handler":{"id":"compare","version":1},"policy":{"total_timeout_ms":100},"dependencies":[{"slot":"score","source":"trial","port":"score","mode":"settled"}]}
    ],"edges":[["start","trial"],["start","compare"]]});
    let plan: gewu_graph::graph::plan::GraphPlan = serde_json::from_value(value).unwrap();
    let runtime =
        GraphRuntime::new(plan.validate_and_bind(&registry).unwrap()).with_store(store.clone());
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            runtime.run("unsafe", support::Data(json!({})))
        )
        .await
        .unwrap()
        .is_err()
    );
    assert!(
        !store
            .get("unsafe")
            .await
            .unwrap()
            .events
            .iter()
            .any(|e| e.data["kind"] == "child_failed_settled")
    );
}

#[test]
fn failure_isolation_requires_an_explicit_settled_consumer_and_preserves_old_plan_bytes() {
    let mut plan = support::plan(&["work"], &[]);
    let before = serde_json::to_value(&plan).unwrap();
    assert!(before["nodes"][0].get("settle_failure").is_none());
    plan.nodes[0].settle_failure = true;
    assert_eq!(
        plan.validate_and_bind(&support::registry("bad-settlement@1"))
            .unwrap_err()
            .code,
        "INVALID_POLICY"
    );
}

use gewu_graph::graph::plan::{BindingRegistry, GraphPlan};
use gewu_graph::{NodeResult, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
struct Data(Value);
impl State for Data {
    type Partial = Value;
    fn merge(&self, update: Value) -> Self {
        let mut state = self.0.as_object().cloned().unwrap_or_default();
        state.extend(update.as_object().cloned().unwrap_or_default());
        Self(Value::Object(state))
    }
}

fn plan() -> GraphPlan {
    serde_json::from_value(json!({
        "schema_version":1,"id":"counter","revision":1,"state_schema":{"id":"data","version":1},"entry":"work",
        "nodes":[{"id":"work","handler":{"id":"counter","version":1},"config":{"increment":2},"output":{"pointer":"/value","schema":{"type":"integer"}}}],
        "edges":[["work","__end__"]],"exports":{"result":{"node":"work","pointer":"/value","schema":{"type":"integer"}}}
    })).unwrap()
}

fn registry(build: &str) -> BindingRegistry<Data> {
    let mut registry = BindingRegistry::new(build).unwrap();
    registry
        .register_state_schema("data", 1, json!({"type":"object"}))
        .unwrap();
    registry.register_handler("counter",1,|state:Data,ctx|async move {
        NodeResult::Partial(json!({"value":state.0["value"].as_i64().unwrap_or(0)+ctx.config["increment"].as_i64().unwrap()}))
    }).unwrap();
    registry
}

#[test]
fn circular_child_export_dependencies_are_rejected_before_any_execution() {
    let child = plan();
    let root: GraphPlan=serde_json::from_value(json!({"schema_version":1,"id":"cycle","revision":1,"state_schema":{"id":"data","version":1},"entry":"a","nodes":[{"id":"a","subgraph":child,"dependencies":[{"slot":"result","source":"b","port":"result","mode":"accepted"}]},{"id":"b","subgraph":child,"dependencies":[{"slot":"result","source":"a","port":"result","mode":"accepted"}]}]})).unwrap();
    assert!(
        root.validate_and_bind(&registry("cycle@1")).is_err(),
        "a dependency cycle would wait forever before either child exists"
    );
}

#[tokio::test]
async fn a_round_tripped_plan_binds_to_real_handlers_and_output_contracts() {
    let plan = plan();
    let restored: GraphPlan = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
    let registry = registry("build-1");
    let graph = restored.validate_and_bind(&registry).unwrap();
    assert_eq!(
        graph.binding_fingerprint(),
        plan.validate_and_bind(&registry)
            .unwrap()
            .binding_fingerprint()
    );
    assert_eq!(
        graph.ainvoke(Data(json!({}))).await.unwrap().0,
        json!({"value":2})
    );
}

#[test]
fn missing_and_wrong_version_bindings_fail_before_execution() {
    let mut plan = plan();
    let registry = registry("build-1");
    plan.nodes[0].handler.as_mut().unwrap().version = 2;
    let error = plan.validate_and_bind(&registry).unwrap_err();
    assert_eq!(error.code, "MISSING_HANDLER");
    assert!(error.path.contains("work"));
    plan.nodes[0].handler.as_mut().unwrap().version = 1;
    plan.edges[0].1 = "missing".into();
    assert_eq!(
        plan.validate_and_bind(&registry).unwrap_err().code,
        "UNKNOWN_NODE"
    );
}

#[test]
fn fingerprints_bind_build_schema_config_and_contract_content() {
    let plan = plan();
    let first = plan.validate_and_bind(&registry("build-1")).unwrap();
    let different_build = plan.validate_and_bind(&registry("build-2")).unwrap();
    assert_ne!(
        first.binding_fingerprint(),
        different_build.binding_fingerprint()
    );
    let mut changed = plan.clone();
    changed.nodes[0].config["increment"] = json!(3);
    assert_ne!(
        first.binding_fingerprint(),
        changed
            .validate_and_bind(&registry("build-1"))
            .unwrap()
            .binding_fingerprint()
    );
    changed = plan.clone();
    changed.nodes[0].output.as_mut().unwrap().schema = Some(json!({"type":"number"}));
    assert_ne!(
        first.binding_fingerprint(),
        changed
            .validate_and_bind(&registry("build-1"))
            .unwrap()
            .binding_fingerprint()
    );
    let mut schema_registry = BindingRegistry::<Data>::new("build-1").unwrap();
    schema_registry
        .register_state_schema("data", 1, json!({"type":"object","required":["extra"]}))
        .unwrap();
    schema_registry
        .register_handler("counter", 1, |_, _| async {
            NodeResult::Partial(json!({}))
        })
        .unwrap();
    assert_ne!(
        first.binding_fingerprint(),
        plan.validate_and_bind(&schema_registry)
            .unwrap()
            .binding_fingerprint()
    );
}

#[tokio::test]
async fn invalid_initial_state_is_rejected_before_a_handler_is_called() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut registry = BindingRegistry::<Data>::new("build").unwrap();
    registry
        .register_state_schema("data", 1, json!({"type":"object"}))
        .unwrap();
    registry
        .register_handler("counter", 1, move |_, _| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"value":1}))
            }
        })
        .unwrap();
    let graph = plan().validate_and_bind(&registry).unwrap();
    assert!(graph.ainvoke(Data(json!(false))).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn registered_routing_retains_bounded_core_loop_semantics() {
    let mut plan = plan();
    plan.edges.clear();
    plan.nodes[0].config["increment"] = json!(1);
    plan.routes=serde_json::from_value(json!([{"source":"work","router":{"id":"next","version":1},"config":{},"path_map":{"again":"work","done":"__end__"}}])).unwrap();
    let mut registry = registry("build-1");
    registry
        .register_router("next", 1, |state: &Data, _| {
            if state.0["value"].as_u64().unwrap() < 3 {
                "again".into()
            } else {
                "done".into()
            }
        })
        .unwrap();
    let output = plan
        .validate_and_bind(&registry)
        .unwrap()
        .ainvoke(Data(json!({})))
        .await
        .unwrap();
    assert_eq!(output.0, json!({"value":3}));
}

#[tokio::test]
async fn invalid_merged_state_cannot_reach_a_successor() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut registry = BindingRegistry::<Data>::new("build").unwrap();
    registry
        .register_state_schema(
            "data",
            1,
            json!({"type":"object","properties":{"value":{"type":"integer"}}}),
        )
        .unwrap();
    registry
        .register_handler("counter", 1, move |_, _| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"value":"invalid"}))
            }
        })
        .unwrap();
    let mut plan = plan();
    plan.nodes[0].output = None;
    let mut successor = plan.nodes[0].clone();
    successor.id = "next".into();
    plan.nodes.push(successor);
    plan.edges = vec![("work".into(), "next".into())];
    assert!(
        plan.validate_and_bind(&registry)
            .unwrap()
            .ainvoke(Data(json!({"value":1})))
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn host_options_cannot_relax_a_frozen_graph_deadline() {
    use gewu_graph::runtime::{GraphRuntime, RuntimeOptions};
    let mut plan = plan();
    plan.run_policy.timeout_ms = Some(0);
    let store = Arc::new(gewu_graph::store::memory::MemoryStore::default());
    let graph = plan.validate_and_bind(&registry("build")).unwrap();
    let runtime = GraphRuntime::new(graph)
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            timeout_ms: Some(60_000),
            ..Default::default()
        });
    assert!(runtime.run("deadline", Data(json!({}))).await.is_err());
    use gewu_graph::store::GraphStore;
    assert!(
        store
            .get("deadline")
            .await
            .unwrap()
            .activations
            .values()
            .all(|a| a.attempts.is_empty())
    );
}

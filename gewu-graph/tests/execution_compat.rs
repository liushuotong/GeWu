use gewu_graph::{NodeResult, State, StateGraph, graph::execution::ExecutionState};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Log(Vec<String>);

impl State for Log {
    type Partial = Log;

    fn merge(&self, update: Log) -> Self {
        let mut value = self.clone();
        value.0.extend(update.0);
        value
    }
}

#[test]
fn cursor_round_trip_retains_the_initial_activation_identity() {
    let mut graph = StateGraph::<Log>::new();
    graph.add_node("start", |_| async { NodeResult::Partial(Log::default()) });
    graph.set_entry_point("start");
    let cursor = ExecutionState::new(&graph.compile(), Log(vec!["input".into()])).unwrap();
    let json = serde_json::to_value(&cursor).unwrap();
    let restored: ExecutionState<Log> = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(restored).unwrap(), json);
    assert_eq!(cursor.state(), &Log(vec!["input".into()]));
    assert_eq!(json["frontier"][0]["node"], "start");
    assert!(!json["frontier"][0]["id"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn waiting_join_retains_an_arrival_across_uneven_branch_depths() {
    let mut graph = StateGraph::<Log>::new();
    for name in ["start", "short", "long", "last"] {
        graph.add_node(name, move |_| async move {
            NodeResult::Partial(Log(vec![name.into()]))
        });
    }
    graph.add_node("join", |state: Log| async move {
        assert_eq!(state.0, ["start", "long", "short", "last"]);
        NodeResult::Partial(Log(vec!["join".into()]))
    });
    graph.set_entry_point("start");
    graph.add_edge("start", "short");
    graph.add_edge("start", "long");
    graph.add_edge("long", "last");
    graph.add_waiting_edge(["short", "last"], "join");
    let result = graph.compile().ainvoke(Log::default()).await.unwrap();
    assert_eq!(result.0, ["start", "long", "short", "last", "join"]);
}

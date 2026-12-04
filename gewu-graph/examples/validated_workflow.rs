//! Deterministic registered plan; a negative verdict is valid output, not a retry.
use gewu_graph::{
    NodeResult, State,
    graph::plan::{BindingRegistry, GraphPlan},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Report {
    passed: bool,
}
impl State for Report {
    type Partial = Report;
    fn merge(&self, update: Report) -> Self {
        update
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bindings = BindingRegistry::<Report>::new("validated-workflow-example@1")?;
    bindings.register_state_schema(
        "report",
        1,
        json!({"type":"object","required":["passed"],"properties":{"passed":{"type":"boolean"}}}),
    )?;
    bindings.register_handler("check", 1, |_, _| async {
        NodeResult::Partial(Report { passed: false })
    })?;
    let plan: GraphPlan = serde_json::from_value(json!({
        "schema_version":1,"id":"validated-example","revision":1,"state_schema":{"id":"report","version":1},"entry":"check",
        "nodes":[{"id":"check","handler":{"id":"check","version":1},"output":{"schema":{"type":"object","required":["passed"],"properties":{"passed":{"type":"boolean"}}}}}]
    }))?;
    let result = plan
        .validate_and_bind(&bindings)?
        .ainvoke(Report::default())
        .await?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

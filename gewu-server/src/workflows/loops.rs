use super::execution::{AcceptedResult, WorkflowState};
use gewu_graph::{NodeError, NodeResult, graph::plan::BindingRegistry, runtime::NodeContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopState {
    pub round: u32,
    pub max_rounds: u32,
    pub status: String,
    pub decision: String,
    pub history: Vec<LoopRound>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopRound {
    pub round: u32,
    pub candidate: LoopOutputOrigin,
    pub review_origin: LoopOutputOrigin,
    pub review: LoopReview,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopOutputOrigin {
    pub node: String,
    pub port: String,
    pub run_id: String,
    pub activation_id: String,
    pub attempt: u32,
    pub token: String,
}

impl LoopOutputOrigin {
    fn from_result(node: &str, port: &str, result: &AcceptedResult) -> Self {
        Self {
            node: node.into(),
            port: port.into(),
            run_id: result.run_id.clone(),
            activation_id: result.activation_id.clone(),
            attempt: result.attempt,
            token: result.token.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopReview {
    pub decision: LoopVerdict,
    pub feedback: String,
    #[serde(default)]
    pub issues: Vec<LoopIssue>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LoopVerdict {
    Accept,
    Revise,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoopIssue {
    pub id: String,
    pub blocking: bool,
    pub message: String,
}

pub(crate) fn validate_review(value: &Value) -> Result<LoopReview, String> {
    let review: LoopReview = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    if review.feedback.len() > 16 * 1024 || review.issues.len() > 32 {
        return Err("review feedback or issue count exceeds its limit".into());
    }
    let mut ids = BTreeSet::new();
    for issue in &review.issues {
        if issue.id.is_empty()
            || issue.id.len() > 128
            || issue.message.is_empty()
            || issue.message.len() > 4096
            || !ids.insert(&issue.id)
        {
            return Err("review issue IDs/messages must be bounded, nonempty and unique".into());
        }
    }
    let blocking = review.issues.iter().any(|issue| issue.blocking);
    match review.decision {
        LoopVerdict::Accept if blocking => Err("accept cannot contain blocking issues".into()),
        LoopVerdict::Revise if !blocking => {
            Err("revise requires at least one blocking issue".into())
        }
        _ => Ok(review),
    }
}

pub(crate) fn review_contract_schema() -> Value {
    serde_json::json!({
        "type":"object",
        "additionalProperties":false,
        "required":["decision","feedback","issues"],
        "properties":{
            "decision":{"type":"string","enum":["accept","revise"]},
            "feedback":{"type":"string","maxLength":16384},
            "issues":{"type":"array","maxItems":32,"items":{
                "type":"object",
                "additionalProperties":false,
                "required":["id","blocking","message"],
                "properties":{
                    "id":{"type":"string","minLength":1,"maxLength":128},
                    "blocking":{"type":"boolean"},
                    "message":{"type":"string","minLength":1,"maxLength":4096}
                }
            }}
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    kind: String,
    parameters: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoopIdentity {
    loop_id: String,
    max_rounds: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideParameters {
    loop_id: String,
    max_rounds: u32,
    candidate_node: String,
    candidate_port: String,
    review_node: String,
    review_port: String,
}

pub(crate) fn register(
    registry: &mut BindingRegistry<WorkflowState>,
) -> Result<(), gewu_graph::graph::plan::PlanError> {
    registry.register_handler("workflow-loop-control", 1, |state, context| async move {
        control(state, context)
    })?;
    registry.register_router("workflow-loop-router", 1, |state, config| {
        state
            .loops
            .get(config["loop_id"].as_str().unwrap_or_default())
            .map(|loop_state| loop_state.decision.clone())
            .unwrap_or_else(|| "invalid".into())
    })?;
    Ok(())
}

fn control(state: WorkflowState, context: NodeContext) -> NodeResult<WorkflowState> {
    let parsed: Result<Control, _> = serde_json::from_value(context.config["control"].clone());
    let control = match parsed {
        Ok(control) => control,
        Err(error) => return fail("LOOP_CONTROL_CONFIG", error),
    };
    match control.kind.as_str() {
        "enter" => enter(state, control.parameters),
        "decide" => decide(state, control.parameters),
        "exit" => exit(state, control.parameters),
        _ => fail("LOOP_CONTROL_CONFIG", "Unknown control node kind"),
    }
}

fn enter(mut state: WorkflowState, parameters: Value) -> NodeResult<WorkflowState> {
    let identity: LoopIdentity = match serde_json::from_value(parameters) {
        Ok(identity) => identity,
        Err(error) => return fail("LOOP_CONTROL_CONFIG", error),
    };
    match state.loops.get_mut(&identity.loop_id) {
        None => {
            state.loops.insert(
                identity.loop_id,
                LoopState {
                    round: 1,
                    max_rounds: identity.max_rounds,
                    status: "running".into(),
                    decision: "running".into(),
                    history: Vec::new(),
                },
            );
        }
        Some(loop_state)
            if loop_state.max_rounds == identity.max_rounds
                && loop_state.status == "revising"
                && loop_state.round < loop_state.max_rounds =>
        {
            loop_state.round += 1;
            loop_state.status = "running".into();
            loop_state.decision = "running".into();
        }
        Some(_) => return fail("LOOP_STATE_INVALID", "Loop cannot enter another round"),
    }
    NodeResult::Partial(state)
}

fn decide(mut state: WorkflowState, parameters: Value) -> NodeResult<WorkflowState> {
    let config: DecideParameters = match serde_json::from_value(parameters) {
        Ok(config) => config,
        Err(error) => return fail("LOOP_CONTROL_CONFIG", error),
    };
    let Some(candidate) = state.results.get(&config.candidate_node) else {
        return fail(
            "LOOP_CANDIDATE_MISSING",
            "Current-round candidate output is missing",
        );
    };
    let Some(review_result) = state.results.get(&config.review_node) else {
        return fail(
            "LOOP_REVIEW_MISSING",
            "Current-round review output is missing",
        );
    };
    let Some(review_value) = review_result.outputs.get(&config.review_port) else {
        return fail("LOOP_REVIEW_MISSING", "Review output port is missing");
    };
    let review = match validate_review(review_value) {
        Ok(review) => review,
        Err(error) => return fail("LOOP_REVIEW_INVALID", error),
    };
    let Some(candidate_value) = candidate.outputs.get(&config.candidate_port) else {
        return fail("LOOP_CANDIDATE_MISSING", "Candidate output port is missing");
    };
    let Some(loop_state) = state.loops.get_mut(&config.loop_id) else {
        return fail("LOOP_STATE_INVALID", "Loop entry state is missing");
    };
    if loop_state.max_rounds != config.max_rounds || loop_state.status != "running" {
        return fail("LOOP_STATE_INVALID", "Loop round identity is inconsistent");
    }
    let candidate_ref =
        LoopOutputOrigin::from_result(&config.candidate_node, &config.candidate_port, candidate);
    let review_ref =
        LoopOutputOrigin::from_result(&config.review_node, &config.review_port, review_result);
    if candidate_value.is_null() {
        return fail("LOOP_CANDIDATE_MISSING", "Candidate output is null");
    }
    loop_state.history.push(LoopRound {
        round: loop_state.round,
        candidate: candidate_ref,
        review_origin: review_ref,
        review: review.clone(),
    });
    let decision = match review.decision {
        LoopVerdict::Accept => "accept",
        LoopVerdict::Revise if loop_state.round < loop_state.max_rounds => "revise",
        LoopVerdict::Revise => "exhausted",
    };
    loop_state.decision = decision.into();
    loop_state.status = match decision {
        "accept" => "accepted",
        "revise" => "revising",
        _ => "exhausted",
    }
    .into();
    NodeResult::Partial(WorkflowState {
        loops: BTreeMap::from([(config.loop_id, loop_state.clone())]),
        ..Default::default()
    })
}

fn exit(state: WorkflowState, parameters: Value) -> NodeResult<WorkflowState> {
    let identity: LoopIdentity = match serde_json::from_value(parameters) {
        Ok(identity) => identity,
        Err(error) => return fail("LOOP_CONTROL_CONFIG", error),
    };
    match state
        .loops
        .get(&identity.loop_id)
        .map(|state| state.status.as_str())
    {
        Some("accepted") => NodeResult::Partial(WorkflowState::default()),
        Some("exhausted") => fail(
            "LOOP_LIMIT_REACHED",
            format!(
                "Loop {} exhausted {} rounds without acceptance",
                identity.loop_id, identity.max_rounds
            ),
        ),
        _ => fail(
            "LOOP_STATE_INVALID",
            "Loop exit was reached without a terminal decision",
        ),
    }
}

fn fail<T>(code: &str, message: impl ToString) -> NodeResult<T>
where
    T: gewu_graph::State,
{
    NodeResult::Fail(NodeError::new(code, message.to_string(), false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdict_contract_rejects_ambiguous_or_blocking_accepts() {
        for value in [
            json!({"decision":"revise","feedback":"fix","issues":[]}),
            json!({"decision":"accept","feedback":"ok","issues":[{"id":"x","blocking":true,"message":"missing"}]}),
            json!({"decision":"accept","feedback":"ok","issues":[],"extra":true}),
        ] {
            assert!(validate_review(&value).is_err());
        }
        assert!(
            validate_review(&json!({
                "decision":"revise",
                "feedback":"fix",
                "issues":[{"id":"x","blocking":true,"message":"missing"}]
            }))
            .is_ok()
        );
    }
}

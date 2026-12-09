use gewu_protocol::{ClientRequest, Op, ServerMessage, workflow::WorkflowAction};
use serde_json::json;

#[test]
fn workflow_requests_and_structured_replies_round_trip() {
    let request = ClientRequest::workflow(
        7,
        WorkflowAction::Check {
            source: "schema_version: 1".into(),
            base_dir: None,
        },
    )
    .with_workspace("cwd");
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["op"], "workflow");
    assert_eq!(value["workflow"]["action"], "check");
    let parsed = gewu_protocol::parse_request(&value.to_string()).unwrap();
    assert!(matches!(
        parsed.op,
        Op::Workflow(WorkflowAction::Check { .. })
    ));
    let reply = ServerMessage::Workflow {
        id: json!(7),
        result: json!({"schema_version":1,"ok":true,"data":{"run_id":"r"}}),
    };
    let parsed: ServerMessage = serde_json::from_str(&reply.to_line()).unwrap();
    assert_eq!(parsed.kind(), "workflow");
    assert_eq!(parsed.correlation_id(), Some(&json!(7)));
    assert_eq!(parsed.is_ask_terminal(), None);
}

#[test]
fn workflow_actions_reject_unknown_fields_and_mutating_shortcuts() {
    for action in [
        json!({"action":"check","source":"a","execute":true}),
        json!({"action":"resume","run_id":"r","replace_package":true}),
        json!({"action":"submit","source":"a"}),
    ] {
        assert!(serde_json::from_value::<WorkflowAction>(action).is_err());
    }
}

use super::WorkflowService;
use gewu_core::{
    traits::Tool,
    types::{ToolContext, ToolResult},
};
use gewu_protocol::workflow::WorkflowAction;
use std::{path::PathBuf, sync::Arc};

pub struct WorkflowTool {
    pub service: Arc<WorkflowService>,
    pub workspace: PathBuf,
}

#[async_trait::async_trait]
impl Tool for WorkflowTool {
    fn name(&self) -> &str {
        "workflow"
    }
    fn description(&self) -> &str {
        "Create and manage workflows/agent teams from conversation. Start with describe for concise capabilities; request section=example for the graph rules AND a working v2 loop before writing YAML, then request actions|definition|components|models as needed. Write workflows/<id>/workflow.yaml AND required scripts, then apply(workflow_id,source_path,expected_revision=0). Edges schedule work but do NOT pass data: bind each input explicitly to an existing node.output port. File tools only access attempt-local staged inputs, not the host repository. Apply saves a draft, never executes. show(target={kind:definition,workflow_id,revision}) opens Workflow Studio; show(run) returns its captured run status and progress. To edit inspect get_definition/inspect_node, write files and apply with current expected_revision (never overwrite a conflict). check_definition returns readiness and package_digest; run requires that digest plus exact revision and unique run_id. Create/show does not imply run. Inspect public activity with events, saved history with transcript, full prompts with read_node_text; read accepted outputs with read_output. Version 1 is DAG-only. Version 2 supports explicit bounded sequential loops: reviewer JSON must return accept or revise, and the loop limit is a failure, never success. max_attempts retries delivery only; max_rounds controls semantic revisions. Runtime succeeded is not evidence quality. Host scripts are not sandboxed. Legacy check/submit/list/get/cancel/resume remain. Never use workflow_start for saved definitions."
    }
    fn schema(&self) -> schemars::schema::RootSchema {
        schemars::schema_for!(WorkflowAction)
    }
    async fn execute(
        &self,
        args: serde_json::Value,
        context: &ToolContext,
    ) -> Result<ToolResult, Box<dyn std::error::Error + Send + Sync>> {
        let action: WorkflowAction = serde_json::from_value(args)?;
        let root = context.active_working_directory(&self.workspace);
        let owner = root.canonicalize()?;
        let reveal = matches!(&action, WorkflowAction::Show { .. });
        let present = reveal
            || matches!(
                &action,
                WorkflowAction::Apply { .. }
                    | WorkflowAction::Run { .. }
                    | WorkflowAction::Submit { .. }
            );
        let mut result = self
            .service
            .handle_with_invocation(
                &owner.to_string_lossy(),
                &owner,
                action,
                gewu_graph::runtime::InvocationContext {
                    session_id: Some(context.session_id.clone()),
                    message_id: Some(context.message_id.clone()),
                    ..Default::default()
                },
            )
            .await;
        if present && result["ok"] == true {
            let mut data = result["data"].take();
            let target = if reveal {
                serde_json::from_value(data["target"].clone())?
            } else if let Some(id) = data["run_id"].as_str() {
                gewu_protocol::workflow::WorkflowTarget::Run { run_id: id.into() }
            } else {
                gewu_protocol::workflow::WorkflowTarget::Definition {
                    workflow_id: data["workflow_id"].as_str().unwrap_or_default().into(),
                    revision: data["revision"].as_u64().unwrap_or(0) as u32,
                }
            };
            let name = data["name"].clone();
            result["presentation"] = serde_json::json!({"schema_version":1,"target":target,"name":name,"reveal":reveal,"node_id":data["node_id"]});
            if let Some(object) = data.as_object_mut() {
                object.remove("invocation");
            }
            result["data"] = data;
        }
        let mut output = ToolResult::new("workflow", serde_json::to_string(&result)?);
        output.metadata.insert("workflow".into(), result);
        Ok(output)
    }
}

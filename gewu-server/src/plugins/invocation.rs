use super::{
    Instance,
    context::{AppContext, validate_output},
};
use anyhow::Result;
use gewu_protocol::plugin::{CallContext, Event, Object, ToolOutput};
use std::sync::Arc;
use tokio::sync::mpsc;

pub(super) struct InvocationOptions {
    pub(super) agent: bool,
    pub(super) private: bool,
}

pub(super) async fn invoke_adapter(
    app_context: &AppContext,
    instance: &Arc<Instance>,
    tool: &str,
    args: Object,
    context: CallContext,
    progress: Option<mpsc::Sender<Event>>,
    options: InvocationOptions,
) -> Result<ToolOutput> {
    let output = instance
        .invoke(
            tool,
            args,
            context,
            progress,
            options.agent,
            options.private,
        )
        .await?;
    validate_output(app_context, &output)?;
    Ok(output)
}

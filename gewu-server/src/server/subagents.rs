use super::*;
use protocol::Observation;

pub(super) async fn observe(
    state: &ServerState,
    id: Value,
    owner: Option<String>,
    query: Observation,
) -> Result<Handled, RequestError> {
    let owner = owner
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| RequestError::Invalid("session_id is required".into()))?;
    let result=async {
        Ok::<_,anyhow::Error>(match query {
            Observation::Subagents {cursor}=>{
                anyhow::ensure!(cursor.is_none_or(|cursor|cursor>0),"cursor must be positive");
                let (agents,next)=gewu_storage::list_subagents(&state.bootstrap.pool,&owner,cursor,50).await?;
                serde_json::json!({"agents":agents,"next_cursor":next})
            }
            Observation::Subagent {child_session_id,cursor}=>{
                anyhow::ensure!(cursor.is_none_or(|cursor|cursor>0),"cursor must be positive");
                let before=state.traces.snapshot(&child_session_id);
                let mut page=gewu_storage::get_subagent(&state.bootstrap.pool,&owner,&child_session_id,cursor,100).await?;
                let live=state.traces.snapshot(&child_session_id);
                // Completion commits history before dropping the live guard.
                if before["running"]==true && live["running"]!=true {
                    page=gewu_storage::get_subagent(&state.bootstrap.pool,&owner,&child_session_id,cursor,100).await?;
                }
                let (agent,messages,next)=page.ok_or_else(||anyhow::anyhow!("Subagent not found in this session"))?;
                serde_json::json!({"agent":agent,"messages":messages,"next_cursor":next,"live":live})
            }
            Observation::SubagentLive {child_session_id}=>{
                anyhow::ensure!(gewu_storage::is_subagent_of(&state.bootstrap.pool,&owner,&child_session_id).await?,"Subagent not found in this session");
                state.traces.snapshot(&child_session_id)
            }
            Observation::Bash {..}=>unreachable!("Bash has its own handler"),
        })
    }.await.map_err(|error|RequestError::Failed(error.to_string()))?;
    Ok(Handled::Reply(ServerMessage::Observation { id, result }))
}

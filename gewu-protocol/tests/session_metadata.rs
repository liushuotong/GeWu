use gewu_protocol::SessionSummary;
use serde_json::json;

#[test]
fn session_metadata_round_trips_without_requiring_new_fields_from_old_servers() {
    let old = json!({"session_id":"old","message_count":1,"updated_at":"yesterday"});
    let legacy: SessionSummary = serde_json::from_value(old).unwrap();
    assert_eq!(legacy.agent, "build");
    let wire = json!({
        "session_id":"new","agent":"plan","message_count":2,"updated_at":"today",
        "updated_at_ms":123_000,"title":"Saved name"
    });
    let summary: SessionSummary = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(summary).unwrap(), wire);
}

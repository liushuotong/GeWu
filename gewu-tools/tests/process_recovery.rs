#![cfg(target_os = "linux")]

use gewu_tools::process::ProcessScope;
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

#[tokio::test]
async fn a_durable_receipt_stops_only_the_original_process_session() {
    let mut command = Command::new("sleep");
    command.arg("60").stdin(Stdio::null());
    let mut scope = ProcessScope::spawn(command).unwrap();
    let receipt = scope.receipt().unwrap();
    let bytes = serde_json::to_vec(&receipt).unwrap();
    let mut wrong = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap();
    wrong["start"] = serde_json::json!(0);
    let wrong = serde_json::from_value(wrong).unwrap();
    assert!(
        ProcessScope::recover(&wrong, Duration::from_secs(1))
            .await
            .is_err()
    );
    assert!(scope.child_mut().try_wait().unwrap().is_none());
    ProcessScope::recover(&receipt, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(!scope.child_mut().wait().await.unwrap().success());
    scope.stop(Duration::from_secs(1)).await.unwrap();
    ProcessScope::recover(&receipt, Duration::from_secs(1))
        .await
        .unwrap();
}

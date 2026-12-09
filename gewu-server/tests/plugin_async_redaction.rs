#![cfg(unix)]
use gewu_core::types::SessionState;
use gewu_protocol::plugin::HostAction;
use gewu_server::plugins::{PluginHost, package::PluginEntry, stdio::Limits};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

#[tokio::test]
async fn async_results_and_progress_are_redacted_before_public_and_sqlite_sinks() {
    gewu_core::redaction::register_secret("canary-async-secret");
    let package = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = here.join("tests/fixtures/plugin-adapter");
    std::fs::create_dir(package.path().join("web")).unwrap();
    for file in ["plugin.json", "adapter.py", "web/index.html"] {
        std::fs::copy(fixture.join(file), package.path().join(file)).unwrap();
    }
    std::fs::copy(
        here.join("../sdk/python/gewu_plugin.py"),
        package.path().join("gewu_plugin.py"),
    )
    .unwrap();
    let adapter = package.path().join("adapter.py");
    std::fs::write(
        &adapter,
        std::fs::read_to_string(&adapter).unwrap().replace(
            "control.progress(\"Waiting\")",
            "control.progress(\"Waiting canary-async-secret\")",
        ),
    )
    .unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let state = SessionState::new(Arc::new(gewu_storage::SqliteSessionStateStore::new(
        pool.clone(),
    )));
    let host = PluginHost::from_config(
        &BTreeMap::from([(
            "demo".into(),
            PluginEntry {
                package: package.path().into(),
                enabled: true,
                settings: Default::default(),
                workspace_settings: Default::default(),
                service_origins: vec![],
                sources: Default::default(),
            },
        )]),
        None,
        Limits::default(),
    )
    .unwrap()
    .with_store(pool);
    let instance = host
        .open_for_session("demo", "w", workspace.path(), None, Some("s"))
        .await
        .unwrap();
    let call = |tool: &str, args: Value| HostAction::Call {
        instance_id: instance.activation.instance_id.clone(),
        tool: tool.into(),
        args: args.as_object().unwrap().clone(),
        view_id: None,
        context_ref: None,
    };
    let started = host
        .action(
            "w",
            workspace.path(),
            "s",
            call(
                "echo",
                json!({"password":"unregistered-password","note":"canary-async-secret"}),
            ),
        )
        .await
        .unwrap();
    let id = started["callId"].as_str().unwrap();
    let status = host
        .action(
            "w",
            workspace.path(),
            "s",
            HostAction::WaitCall {
                call_id: id.into(),
                timeout_ms: 2000,
            },
        )
        .await
        .unwrap();
    assert_eq!(status["result"]["data"]["password"], "[redacted]");
    assert_eq!(status["result"]["data"]["note"], "[redacted]");
    let persisted = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(value) = state
                .read::<Value>("s", &format!("gewu.plugin.call.{id}"))
                .await
                .unwrap()
            {
                break value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(persisted["result"]["data"]["password"], "[redacted]");
    assert!(!persisted.to_string().contains("canary-async-secret"));
    let slow = host
        .action("w", workspace.path(), "s", call("wait", json!({})))
        .await
        .unwrap();
    let id = slow["callId"].as_str().unwrap();
    let progress = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let status = host
                .action(
                    "w",
                    workspace.path(),
                    "s",
                    HostAction::CallStatus { call_id: id.into() },
                )
                .await
                .unwrap();
            if status["progress"].is_string() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(progress["progress"], "Waiting [redacted]");
    host.action(
        "w",
        workspace.path(),
        "s",
        HostAction::Cancel { call_id: id.into() },
    )
    .await
    .unwrap();
    host.close_all().await.unwrap();
}

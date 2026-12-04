#![cfg(feature = "sqlite")]
mod support;

use gewu_graph::{
    NodeResult,
    runtime::{GraphRuntime, RuntimeOptions},
    store::{GraphStore, sqlite::SqliteStore},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path, process::Stdio, sync::Arc, time::Duration};
use support::{Data, plan, pool, registry};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStdout, Command},
};

fn count(root: &Path, name: &str) -> usize {
    std::fs::read_to_string(root.join(name))
        .unwrap_or_default()
        .lines()
        .count()
}

fn record(root: &Path, name: &str, value: &str) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(name))
        .unwrap();
    writeln!(file, "{value}").unwrap();
    file.sync_all().unwrap();
}

fn spawn(root: &Path, resume: bool, nested: bool) -> (Child, BufReader<ChildStdout>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "process_fixture", "--nocapture"])
        .env("GEWU_GRAPH_PROCESS_ROOT", root)
        .env("GEWU_GRAPH_PROCESS_RESUME", if resume { "1" } else { "0" })
        .env("GEWU_GRAPH_PROCESS_NESTED", if nested { "1" } else { "0" })
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    (child, output)
}

async fn marker(output: &mut BufReader<ChildStdout>, expected: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                output.read_line(&mut line).await.unwrap() > 0,
                "Worker exited before {expected}"
            );
            if line.contains(expected) {
                return;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sigkill_after_score_acceptance_recovers_trace_without_recalling_score() {
    kill_and_resume(false).await;
}

#[tokio::test]
async fn sigkill_of_a_suspended_parent_reattaches_the_original_child_and_reservation() {
    kill_and_resume(true).await;
}

async fn kill_and_resume(nested: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, mut output) = spawn(dir.path(), false, nested);
    marker(&mut output, "SCORE_ACCEPTED_TRACE_WAITING").await;
    child.kill().await.unwrap();
    assert!(!child.wait().await.unwrap().success());
    assert_eq!(count(dir.path(), "score"), 1);
    assert_eq!(count(dir.path(), "trace"), 1);
    assert_eq!(count(dir.path(), "source"), 0);
    let (mut child, mut output) = spawn(dir.path(), true, nested);
    marker(&mut output, "TRACE_RETRY_WAITING").await;
    assert_eq!(count(dir.path(), "score"), 1);
    assert_eq!(count(dir.path(), "source"), 0);
    std::fs::write(dir.path().join("release"), b"release").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_eq!(count(dir.path(), "score"), 1);
    assert_eq!(count(dir.path(), "trace"), 2);
    assert_eq!(count(dir.path(), "source"), 1);
    assert_eq!(count(dir.path(), "recovered_cleanup"), 1);
    let store = SqliteStore::new(pool(&dir.path().join("graph.db")).await)
        .await
        .unwrap();
    let parent = store.get("process").await.unwrap();
    let record = if nested {
        let coordinator = parent.activations.values().next().unwrap();
        assert_eq!(coordinator.attempts.len(), 1);
        let record = store
            .get(&coordinator.child.as_ref().unwrap().child_instance_id)
            .await
            .unwrap();
        assert_eq!(record.reservations["repo:fixture"], record.id);
        record
    } else {
        parent
    };
    let trace = record
        .activations
        .values()
        .find(|a| a.node == "trace")
        .unwrap();
    assert_eq!(trace.attempts.len(), 2);
    assert_eq!(trace.attempts[0].status, "interrupted");
    assert_eq!(trace.attempts[1].status, "accepted");
    assert!(
        record
            .events
            .iter()
            .any(|e| e.data["usage"] == "unknown_after_interruption")
    );
}

#[tokio::test]
#[ignore = "subprocess fixture invoked explicitly by the SIGKILL test"]
async fn process_fixture() {
    let root = std::path::PathBuf::from(
        std::env::var_os("GEWU_GRAPH_PROCESS_ROOT").expect("fixture root"),
    );
    let resume = std::env::var("GEWU_GRAPH_PROCESS_RESUME").unwrap() == "1";
    let nested = std::env::var("GEWU_GRAPH_PROCESS_NESTED").unwrap() == "1";
    let store = Arc::new(
        SqliteStore::new(pool(&root.join("graph.db")).await)
            .await
            .unwrap(),
    );
    let executable = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let mut registry = registry(&format!("sha256:{:x}", Sha256::digest(executable)));
    registry
        .register_handler("start", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    let path = root.clone();
    registry
        .register_handler("score", 1, move |_, _| {
            let path = path.clone();
            async move {
                record(&path, "score", "called");
                NodeResult::Partial(json!({"score":false}))
            }
        })
        .unwrap();
    let path = root.clone();
    registry
        .register_handler("trace", 1, move |_, ctx| {
            let path = path.clone();
            async move {
                record(&path, "trace", &ctx.attempt_token);
                if ctx.attempt == 1 {
                    ctx.observe(
                        "owned".into(),
                        json!({"kind":"owned_resource","receipt":{"token":ctx.attempt_token}}),
                    )
                    .await
                    .unwrap();
                    std::future::pending::<()>().await;
                }
                println!("TRACE_RETRY_WAITING");
                std::io::stdout().flush().unwrap();
                while !path.join("release").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                NodeResult::Partial(json!({"trace":true}))
            }
        })
        .unwrap();
    let path = root.clone();
    registry
        .register_cleanup("owned", 1, move |ctx| {
            let path = path.clone();
            async move {
                if ctx.recovering {
                    assert_eq!(ctx.owned_resources, [json!({"token":ctx.attempt_token})]);
                    record(&path, "recovered_cleanup", &ctx.attempt_token);
                }
                Ok(())
            }
        })
        .unwrap();
    let path = root.clone();
    registry
        .register_handler("source", 1, move |state: Data, _| {
            let path = path.clone();
            async move {
                assert_eq!(state.0, json!({"score":false,"trace":true}));
                record(&path, "source", "called");
                NodeResult::Partial(json!({"source":true}))
            }
        })
        .unwrap();
    let mut plan = plan(
        &["start", "score", "trace", "source"],
        &[("start", "score"), ("start", "trace")],
    );
    plan.nodes[2].policy.max_attempts = 2;
    plan.nodes[2].cleanup =
        Some(serde_json::from_value(json!({"id":"owned","version":1})).unwrap());
    plan.joins =
        serde_json::from_value(json!([{"sources":["score","trace"],"target":"source"}])).unwrap();
    if nested {
        let mut parent = support::plan(&["child"], &[]);
        parent.nodes[0].handler = None;
        parent.nodes[0].subgraph = Some(Box::new(plan));
        parent.nodes[0].policy.reservations = vec!["repo:fixture".into()];
        plan = parent;
    }
    let runtime = GraphRuntime::new(plan.validate_and_bind(&registry).unwrap())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            lease_ms: 2_000,
            workspace_root: Some(root.join("attempts")),
            ..Default::default()
        });
    if !resume {
        runtime.create("process", Data(json!({}))).await.unwrap();
    }
    if !resume {
        let store = store.clone();
        let path = root.clone();
        tokio::spawn(async move {
            let mut changes = store.subscribe();
            loop {
                let parent = store.get("process").await.unwrap();
                let state = if nested {
                    if let Some(child) = parent.activations.values().find_map(|a| a.child.as_ref())
                    {
                        store.get(&child.child_instance_id).await.unwrap()
                    } else {
                        changes.changed().await.unwrap();
                        continue;
                    }
                } else {
                    parent
                };
                if state
                    .events
                    .iter()
                    .any(|e| e.kind == "accepted" && e.node == "score")
                    && count(&path, "trace") == 1
                    // The file precedes observe; SIGKILL must wait for its durable receipt.
                    && state.events.iter().any(|e| e.node == "trace" && e.data["kind"] == "owned_resource")
                {
                    println!("SCORE_ACCEPTED_TRACE_WAITING");
                    std::io::stdout().flush().unwrap();
                    return;
                }
                changes.changed().await.unwrap();
            }
        });
    }
    runtime.resume("process").await.unwrap();
}

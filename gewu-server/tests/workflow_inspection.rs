use base64::{Engine, engine::general_purpose::STANDARD};
#[path = "support/workflow.rs"]
mod support;
use serde_json::json;
use support::call;

// Catches whole-package truncation replacing readable prompts and cross-attempt/session leaks.
#[tokio::test]
async fn inspection_reads_long_prompts_and_run_owned_history_without_private_reasoning() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = support::service(pool.clone(), root.path().join("runs")).await;
    let prompt = "调查输入来源。".repeat(1500);
    let source = format!(
        "schema_version: 1\nname: inspection\nnodes:\n - id: analyst\n   uses: '@basic_agent'\n   with:\n     base: explore\n     prompt: '{prompt}'\n     tools: [read_file]\n   outputs: {{answer: {{type: text}}}}\n"
    );
    std::fs::write(root.path().join("workflow.yaml"), source).unwrap();
    assert_eq!(call(&service,root.path(),json!({"action":"apply","workflow_id":"draft","source_path":"workflow.yaml","expected_revision":0})).await["ok"],true);
    let target = json!({"kind":"definition","workflow_id":"draft","revision":1});
    let detail = call(
        &service,
        root.path(),
        json!({"action":"inspect_node","target":target,"node_id":"analyst"}),
    )
    .await;
    assert_eq!(detail["ok"], true, "{detail}");
    assert_eq!(detail["data"]["settings"]["tools"], json!(["read_file"]));
    assert_eq!(detail["data"]["settings"]["skills"], json!([]));
    let mut bytes = vec![];
    let mut cursor = 0;
    let mut digest = None;
    loop {
        let chunk=call(&service,root.path(),json!({"action":"read_node_text","target":target,"node_id":"analyst","field":"role_prompt","cursor":cursor,"limit":997})).await;
        assert_eq!(chunk["ok"], true, "{chunk}");
        if let Some(hash) = &digest {
            assert_eq!(hash, &chunk["data"]["sha256"]);
        } else {
            digest = Some(chunk["data"]["sha256"].clone());
        }
        bytes.extend(
            STANDARD
                .decode(chunk["data"]["content_base64"].as_str().unwrap())
                .unwrap(),
        );
        match chunk["data"]["next_cursor"].as_u64() {
            Some(next) => cursor = next,
            None => break,
        }
    }
    assert_eq!(String::from_utf8(bytes).unwrap(), prompt);
    std::fs::write(root.path().join("quiet.py"), "print('{}')").unwrap();
    let source = "schema_version: 1\nname: old-run\nnodes:\n - id: prepare\n   uses: '@script'\n   with: {interpreter: python3, script: quiet.py}\n   outputs: {answer: {type: json}}\n";
    service
        .submit("owner", root.path(), "old", source)
        .await
        .unwrap();
    service.wait("owner", "old").await.unwrap();
    let script = call(
        &service,
        root.path(),
        json!({"action":"inspect_node","target":{"kind":"run","run_id":"old"},"node_id":"prepare"}),
    )
    .await;
    assert_eq!(
        script["data"]["settings"]["tools"],
        json!([]),
        "Script nodes do not inherit agent profile tools"
    );
    assert_eq!(script["data"]["platforms"], json!(["linux"]));
    let (activation,): (String,) =
        sqlx::query_as("SELECT id FROM gg_activations WHERE instance_id='old'")
            .fetch_one(&pool)
            .await
            .unwrap();
    gewu_storage::SqliteMemory::new(pool.clone(), "saved".into())
        .await
        .unwrap();
    gewu_storage::record_subagent_session(&pool, "saved", "old", "explore")
        .await
        .unwrap();
    let event = json!({"seq":99,"id":"history-link","kind":"observation","activation_id":activation,"node":"prepare","attempt":1,"at_ms":1,"data":{"kind":"owned_resource","receipt":{"kind":"agent","session_id":"saved"}}});
    sqlx::query("INSERT INTO gg_events VALUES ('old',99,'history-link',?)")
        .bind(event.to_string())
        .execute(&pool)
        .await
        .unwrap();
    for msg in [
        json!({"role":"assistant","content":"Public answer","reasoning":"PRIVATE_REASONING","replay":{"wire":"PRIVATE_WIRE"}}),
        json!({"role":"tool","tool_name":"read_file","tool_call_id":"read","content":"{\"api_key\":\"secret-never-show\",\"text\":\"evidence\"}"}),
    ] {
        sqlx::query("INSERT INTO memory_messages(session_id,content) VALUES ('saved',?)")
            .bind(msg.to_string())
            .execute(&pool)
            .await
            .unwrap();
    }
    let history = call(
        &service,
        root.path(),
        json!({"action":"transcript","run_id":"old","activation_id":activation,"attempt":1}),
    )
    .await;
    assert_eq!(history["ok"], true, "{history}");
    assert_eq!(history["data"]["source"], "saved_transcript");
    let text = history.to_string();
    assert!(text.contains("Public answer"));
    for secret in ["PRIVATE_REASONING", "PRIVATE_WIRE", "secret-never-show"] {
        assert!(!text.contains(secret), "{text}");
    }
    let wrong = call(
        &service,
        root.path(),
        json!({"action":"transcript","run_id":"old","activation_id":activation,"attempt":2}),
    )
    .await;
    assert_eq!(wrong["ok"], false);
    let foreign = service
        .handle(
            "foreign",
            root.path(),
            serde_json::from_value(json!({"action":"events","run_id":"old"})).unwrap(),
        )
        .await;
    assert_eq!(foreign["ok"], false);
    // Status must remain independent of a large historical trace's payloads.
    sqlx::query("WITH RECURSIVE n(x) AS (VALUES(100) UNION ALL SELECT x+1 FROM n WHERE x<10099) INSERT INTO gg_events SELECT 'old',x,'unreadable-'||x,'invalid json' FROM n")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        service.get("owner", "old").await.unwrap().status,
        "succeeded"
    );
}

#[tokio::test]
async fn inspection_reports_effective_default_and_explicit_reviewer_policies() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = support::service(pool, root.path().join("runs")).await;
    std::fs::create_dir(root.path().join("review-loop")).unwrap();
    for (name, source) in [
        (
            "research.py",
            include_str!("../../examples/workflows/review-loop/research.py"),
        ),
        (
            "report.py",
            include_str!("../../examples/workflows/review-loop/report.py"),
        ),
        (
            "review.py",
            include_str!("../../examples/workflows/review-loop/review.py"),
        ),
        (
            "publish.py",
            include_str!("../../examples/workflows/review-loop/publish.py"),
        ),
    ] {
        std::fs::write(root.path().join("review-loop").join(name), source).unwrap();
    }
    for (id, policy, expected) in [
        ("default", "", 3),
        ("explicit", "    policy: {max_attempts: 2}\n", 2),
    ] {
        let source = include_str!("../../examples/workflows/review-loop.yaml").replace(
            "    outputs: {decision:",
            &format!("{policy}    outputs: {{decision:"),
        );
        std::fs::write(root.path().join("flow.yaml"), &source).unwrap();
        let applied = call(&service, root.path(), json!({"action":"apply","workflow_id":id,"source_path":"flow.yaml","expected_revision":0})).await;
        assert_eq!(applied["ok"], true, "{applied}");
        service
            .submit("owner", root.path(), id, &source)
            .await
            .unwrap();
        assert_eq!(service.wait("owner", id).await.unwrap().status, "succeeded");
        for target in [
            json!({"kind":"definition","workflow_id":id,"revision":1}),
            json!({"kind":"run","run_id":id}),
        ] {
            let detail = call(
                &service,
                root.path(),
                json!({"action":"inspect_node","target":target,"node_id":"review"}),
            )
            .await;
            assert_eq!(detail["ok"], true, "{detail}");
            assert_eq!(
                detail["data"]["policy"]["max_attempts"], expected,
                "{detail}"
            );
        }
    }
}

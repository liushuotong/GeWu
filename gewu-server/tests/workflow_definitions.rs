#[path = "support/workflow.rs"]
mod support;
use serde_json::json;
use support::{call, service};
const SOURCE: &str = "schema_version: 1\nname: draft\nnodes:\n - id: score\n   uses: '@script'\n   with: {interpreter: python3, script: score.py}\n   outputs: {result: {type: json}}\n";

#[tokio::test]
async fn revisions_are_immutable_idempotent_and_conflict_checked() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service(pool.clone(), root.path().join("runs")).await;
    std::fs::create_dir(root.path().join("flow")).unwrap();
    std::fs::write(root.path().join("flow/workflow.yaml"), SOURCE).unwrap();
    let args = json!({"action":"apply","workflow_id":"draft","source_path":"flow/workflow.yaml","expected_revision":0});
    let first = call(&service, root.path(), args.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["revision"], 1);
    assert_eq!(
        call(&service, root.path(), args.clone()).await["data"]["revision"],
        1
    );
    std::fs::write(
        root.path().join("flow/workflow.yaml"),
        SOURCE.replace("draft", "changed"),
    )
    .unwrap();
    let stale = call(&service, root.path(), args).await;
    assert_eq!(stale["error"]["code"], "REVISION_CONFLICT", "{stale}");
    let args = json!({"action":"apply","workflow_id":"draft","source_path":"flow/workflow.yaml","expected_revision":1});
    let (a, b) = tokio::join!(
        call(&service, root.path(), args.clone()),
        call(&service, root.path(), args)
    );
    assert_eq!(a["data"]["revision"], 2);
    assert_eq!(b["data"]["revision"], 2);
    let restored = support::service(pool, root.path().join("runs")).await;
    let old = call(
        &restored,
        root.path(),
        json!({"action":"read_definition","workflow_id":"draft","revision":1,"limit":12}),
    )
    .await;
    assert_eq!(old["data"]["bytes"], SOURCE.len());
    assert_eq!(old["data"]["next_cursor"], 12);
    let current = call(
        &restored,
        root.path(),
        json!({"action":"get_definition","workflow_id":"draft"}),
    )
    .await;
    assert_eq!(current["data"]["revision"], 2);
    assert_eq!(current["data"]["base_dir"], "flow");
    let foreign = restored
        .handle(
            "foreign",
            root.path(),
            serde_json::from_value(json!({"action":"get_definition","workflow_id":"draft"}))
                .unwrap(),
        )
        .await;
    assert_eq!(foreign["ok"], false);
    let checked = call(
        &restored,
        root.path(),
        json!({"action":"check_definition","workflow_id":"draft","revision":2}),
    )
    .await;
    assert_eq!(checked["data"]["execution_check"], "blocked", "{checked}");
    assert_eq!(checked["data"]["graph"]["nodes"][0]["id"], "score");
    assert!(!root.path().join("runs").exists());
}

#[tokio::test]
async fn apply_rejects_escape_and_symlink_paths_without_creating_a_definition() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service(pool, root.path().join("runs")).await;
    std::fs::write(root.path().join("real.yaml"), SOURCE).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.path().join("real.yaml"), root.path().join("link.yaml"))
        .unwrap();
    for path in ["../real.yaml", "/real.yaml", "link.yaml"] {
        let result = call(
            &service,
            root.path(),
            json!({"action":"apply","workflow_id":"bad","source_path":path,"expected_revision":0}),
        )
        .await;
        assert_eq!(result["ok"], false, "{result}");
    }
    assert_eq!(
        call(&service, root.path(), json!({"action":"list_definitions"})).await["data"]["definitions"],
        json!([])
    );
}

const PARALLEL: &str = "schema_version: 1\nname: demo\nnodes:\n - id: start\n   uses: '@script'\n   with: {interpreter: python3, script: a.py}\n - id: left\n   uses: '@script'\n   with: {interpreter: python3, script: a.py}\n - id: right\n   uses: '@script'\n   with: {interpreter: python3, script: a.py}\n - id: join\n   uses: '@script'\n   with: {interpreter: python3, script: a.py}\nedges: [[start,left],[start,right],[left,join],[right,join]]\n";

#[tokio::test]
async fn preview_draws_a_missing_resource_without_executing_or_saving() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    let service = service(pool, root.path().join("runs")).await;
    let result = call(
        &service,
        root.path(),
        json!({"action":"preview","source":PARALLEL}),
    )
    .await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        result["data"]["graph"]["nodes"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        result["data"]["graph"]["edges"].as_array().unwrap().len(),
        4
    );
    assert_eq!(result["data"]["execution_check"], "not_checked");
    assert!(!root.path().join("runs").exists());
    assert_eq!(
        call(&service, root.path(), json!({"action":"list"})).await["data"]["runs"],
        json!([])
    );
}

#[tokio::test]
async fn strict_check_names_the_missing_resource_and_field() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    let service = service(pool, root.path().join("runs")).await;
    for (source, field, resource) in [
        (PARALLEL.to_string(), "nodes[0].with.script", "a.py"),
        (
            PARALLEL.replace("python3", "gewu-nonexistent-interpreter"),
            "nodes[0].with.interpreter",
            "gewu-nonexistent-interpreter",
        ),
    ] {
        let result = call(
            &service,
            root.path(),
            json!({"action":"check","source":source}),
        )
        .await;
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"]["path"], field, "{result}");
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains(resource),
            "{result}"
        );
    }
}

#[tokio::test]
async fn preview_rejects_invalid_topology() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    let service = service(pool, root.path().join("runs")).await;
    for source in [
        "invalid: true".to_string(),
        PARALLEL.replace("[right,join]", "[join,start]"),
    ] {
        let result = call(
            &service,
            root.path(),
            json!({"action":"preview","source":source}),
        )
        .await;
        assert_eq!(result["ok"], false, "{result}");
    }
}

#[tokio::test]
async fn running_a_revision_guards_resources_and_retries_the_original_package() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service(pool, root.path().join("runs")).await;
    std::fs::write(root.path().join("workflow.yaml"), SOURCE).unwrap();
    std::fs::write(root.path().join("score.py"), "print('{\"score\":1}')").unwrap();
    assert_eq!(call(&service,root.path(),json!({"action":"apply","workflow_id":"flow","source_path":"workflow.yaml","expected_revision":0})).await["ok"],true);
    let check = call(
        &service,
        root.path(),
        json!({"action":"check_definition","workflow_id":"flow","revision":1}),
    )
    .await;
    assert_eq!(check["data"]["execution_check"], "ready", "{check}");
    let args = json!({"action":"run","workflow_id":"flow","revision":1,"run_id":"first","expected_package_digest":check["data"]["package_digest"]});
    std::fs::write(root.path().join("score.py"), "print('{\"score\":2}')").unwrap();
    let drift = call(&service, root.path(), args).await;
    assert_eq!(drift["error"]["code"], "PACKAGE_CHANGED", "{drift}");
    let check = call(
        &service,
        root.path(),
        json!({"action":"check_definition","workflow_id":"flow","revision":1}),
    )
    .await;
    let args = json!({"action":"run","workflow_id":"flow","revision":1,"run_id":"first","expected_package_digest":check["data"]["package_digest"]});
    let run = call(&service, root.path(), args.clone()).await;
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(
        service.wait("owner", "first").await.unwrap().outputs["score"]["result"]["score"],
        2
    );
    std::fs::remove_file(root.path().join("score.py")).unwrap();
    assert_eq!(
        call(&service, root.path(), args).await["ok"],
        true,
        "idempotent run must not recapture resources"
    );
    let got = call(
        &service,
        root.path(),
        json!({"action":"get","run_id":"first","compact":true}),
    )
    .await;
    assert_eq!(got["data"]["definition"]["workflow_id"], "flow");
    assert_eq!(got["data"]["graph"]["nodes"][0]["id"], "score");
    assert!(got["data"].get("package").is_none());
}

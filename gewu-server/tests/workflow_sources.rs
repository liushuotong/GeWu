#[path = "support/workflow.rs"]
mod support;
use gewu_server::workflows::WorkflowService;
use std::{path::Path, sync::Arc};

async fn service(root: &Path) -> Arc<WorkflowService> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    support::service(pool, root.join("runs")).await
}

fn source() -> &'static str {
    r#"schema_version: 1
name: source-bundle
entry: inspect
nodes:
  - id: inspect
    uses: "@script"
    with: {interpreter: python3, script: inspect.py, sources: [code]}
    outputs: {seen: {type: json}}
sources:
  code:
    files: [src/lib.rs, docs/method.md]
"#
}

#[tokio::test]
async fn selected_source_files_are_frozen_staged_and_hash_locked() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::create_dir_all(root.path().join("docs")).unwrap();
    std::fs::create_dir_all(root.path().join("plans")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "pub fn lift() {}\n").unwrap();
    std::fs::write(root.path().join("docs/method.md"), "# Method\nATAC\n").unwrap();
    std::fs::write(
        root.path().join("plans/prior.md"),
        "self audit must stay out\n",
    )
    .unwrap();
    std::fs::write(root.path().join("inspect.py"), "import json\nprint('{}')\n").unwrap();
    let service = service(root.path()).await;
    let check = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(serde_json::json!({
                "action":"check",
                "source":source(),
                "base_dir":"."
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(check["ok"], true, "{check}");
    let manifest = &check["data"]["package"]["sources"]["code"];
    assert_eq!(manifest["files"].as_array().unwrap().len(), 2);
    assert_eq!(
        manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["bytes"].as_u64().unwrap())
            .sum::<u64>(),
        31
    );
    assert!(
        !serde_json::to_string(manifest)
            .unwrap()
            .contains("self audit")
    );

    service
        .submit("owner", root.path(), "frozen", source())
        .await
        .unwrap();
    let first = service.wait("owner", "frozen").await.unwrap();
    assert_eq!(first.status, "succeeded");

    std::fs::write(root.path().join("src/lib.rs"), "pub fn changed() {}\n").unwrap();
    let changed = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(serde_json::json!({
                "action":"check",
                "source":source(),
                "base_dir":"."
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(changed["ok"], true, "{changed}");
    assert_ne!(
        changed["data"]["package"]["digest"],
        check["data"]["package"]["digest"]
    );
}

#[tokio::test]
async fn source_bundles_allow_selected_text_but_reject_escapes_binaries_and_unknown_names() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("plans")).unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("plans/old.md"), "self audit").unwrap();
    std::fs::write(root.path().join("src/raw.bin"), [0u8, 159, 146, 150]).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "ok").unwrap();
    std::fs::write(root.path().join("inspect.py"), "print('{}')").unwrap();
    let service = service(root.path()).await;
    let check = |source: String| {
        let service = service.clone();
        let root = root.path().to_path_buf();
        async move {
            service
                .handle(
                    "owner",
                    &root,
                    serde_json::from_value(serde_json::json!({
                        "action":"check",
                        "source":source,
                        "base_dir":"."
                    }))
                    .unwrap(),
                )
                .await
        }
    };
    let plans =
        check(source().replace("[src/lib.rs, docs/method.md]", "[src/lib.rs, plans/old.md]")).await;
    assert_eq!(plans["ok"], true, "{plans}");
    let escape = check(source().replace(
        "[src/lib.rs, docs/method.md]",
        "[src/lib.rs, ../outside.md]",
    ))
    .await;
    assert_eq!(escape["error"]["code"], "INVALID_SOURCE", "{escape}");
    let binary = check(source().replace("[src/lib.rs, docs/method.md]", "[src/raw.bin]")).await;
    assert_eq!(binary["error"]["code"], "RESOURCE_UNAVAILABLE", "{binary}");
    let unused = check(format!(
        "{}\n  extra:\n    files: [src/lib.rs]\n",
        source().trim_end()
    ))
    .await;
    assert_eq!(unused["error"]["code"], "INVALID_SOURCE", "{unused}");
    let missing = check(source().replace("src/lib.rs", "src/missing.rs")).await;
    assert_eq!(
        missing["error"]["code"], "RESOURCE_UNAVAILABLE",
        "{missing}"
    );
}

#[tokio::test]
async fn copied_sources_reach_a_confined_reader_and_delivery_ties_evidence_to_bytes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "fn reads() {}\n").unwrap();
    std::fs::write(
        root.path().join("inspect.py"),
        "import json,sys\nfrom pathlib import Path\nrequest=json.load(sys.stdin)\nroot=Path(request['inputs']['sources']['path'])\nseen=sorted(str(p.relative_to(root)) for p in root.rglob('*') if p.is_file())\nassert (root/'code/src/lib.rs').read_text()=='fn reads() {}\\n'\nprint(json.dumps({'seen':seen}))",
    )
    .unwrap();
    std::fs::write(
        root.path().join("validate.py"),
        "import json,sys\nfrom pathlib import Path\nrequest=json.load(sys.stdin)\nreport=Path(request['work_dir'])/'report.md'\nreport.write_text('published')\nprint(json.dumps({'valid':True,'violations':[]}))",
    )
    .unwrap();
    let source = r#"schema_version: 1
name: source-consume
entry: inspect
nodes:
  - id: inspect
    uses: "@script"
    with: {interpreter: python3, script: inspect.py, sources: [code]}
    outputs: {seen: {type: json}}
  - id: publish
    uses: "@script"
    with: {interpreter: python3, script: publish.py, sources: [code]}
    outputs: {report: {type: file, path: report.md}}
    validation: {interpreter: python3, script: validate.py}
sources:
  code:
    files: [src/lib.rs]
"#;
    std::fs::write(
        root.path().join("publish.py"),
        "import json,sys\nfrom pathlib import Path\nrequest=json.load(sys.stdin)\nassert request['inputs']['sources']['path']\nassert Path(request['inputs']['sources']['path'],'code/src/lib.rs').read_text()=='fn reads() {}\\n'\nPath('report.md').write_text('published')\nprint('{}')",
    )
    .unwrap();
    let service = service(root.path()).await;
    let checked = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(
                serde_json::json!({"action":"check","source":source,"base_dir":"."}),
            )
            .unwrap(),
        )
        .await;
    assert_eq!(checked["ok"], true, "{checked}");
    service
        .submit("owner", root.path(), "source-run", source)
        .await
        .unwrap();
    let view = service.wait("owner", "source-run").await.unwrap();
    assert_eq!(view.status, "succeeded");
    assert_eq!(
        view.outputs["inspect"]["seen"],
        serde_json::json!({"seen":["code/src/lib.rs"]})
    );
    assert_eq!(view.outputs["publish"]["report"]["file"], "report.md");
}

#[tokio::test]
async fn source_bundle_manifest_is_readable_from_inspection_without_host_paths() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.path().join("inspect.py"), "print('{}')\n").unwrap();
    let source = r#"schema_version: 1
name: source-manifest
nodes:
 - id: inspect
   uses: "@script"
   with: {interpreter: python3, script: inspect.py, sources: [code]}
sources:
  code:
    files: [src/lib.rs]
"#;
    let service = service(root.path()).await;
    service
        .submit("owner", root.path(), "manifest-run", source)
        .await
        .unwrap();
    service.wait("owner", "manifest-run").await.unwrap();
    let got = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(serde_json::json!({
                "action":"inspect_node",
                "target":{"kind":"run","run_id":"manifest-run"},
                "node_id":"inspect"
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(got["ok"], true, "{got}");
    let sources = &got["data"]["sources"];
    assert_eq!(sources["code"]["files"][0]["path"], "src/lib.rs");
    assert_eq!(
        sources["code"]["files"][0]["sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert!(
        !serde_json::to_string(&got["data"]["sources"])
            .unwrap()
            .contains(root.path().to_str().unwrap())
    );
}

#[tokio::test]
async fn source_metadata_cannot_overwrite_a_declared_input() {
    let root = tempfile::tempdir().unwrap();
    let service = service(root.path()).await;
    let source = "schema_version: 1\nname: collision\nnodes:\n - id: produce\n   uses: '@script'\n   with: {interpreter: python3, script: s.py}\n   outputs: {value: {type: json}}\n - id: consume\n   uses: '@script'\n   with: {interpreter: python3, script: s.py}\n   inputs: {sources: {from: produce.value}}\n";
    std::fs::write(root.path().join("s.py"), "print('{}')").unwrap();
    let reply = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(serde_json::json!({"action":"check","source":source})).unwrap(),
        )
        .await;
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["code"], "INVALID_INPUT");
    assert_eq!(reply["error"]["path"], "nodes[1].inputs.sources");
}

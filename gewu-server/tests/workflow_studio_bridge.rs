use gewu_protocol::plugin::HostAction;
use gewu_server::plugins::{PluginHost, stdio::Limits};
use serde_json::json;

#[tokio::test]
async fn studio_is_bundled_and_view_bound_workflow_actions_are_typed() {
    let host = PluginHost::from_config(&Default::default(), None, Limits::default()).unwrap();
    assert!(
        host.catalog()
            .iter()
            .any(|p| p["id"] == "gewu-workflow-studio" && p["builtin"] == true),
        "Studio must be bundled"
    );
    let action = serde_json::from_value::<HostAction>(
        json!({"action":"workflow","viewId":"v","viewEpoch":1,"workflow":{"action":"list_definitions"}}),
    );
    assert!(action.is_ok(), "{action:?}");
    let root = tempfile::tempdir().unwrap();
    let instance = host
        .action(
            "w",
            root.path(),
            "s",
            serde_json::from_value(json!({"action":"open","pluginId":"gewu-workflow-studio"}))
                .unwrap(),
        )
        .await
        .unwrap();
    let attached = host
        .action(
            "w",
            root.path(),
            "s",
            serde_json::from_value(
                json!({"action":"attach","instanceId":instance["id"],"viewType":"studio"}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let id = attached["viewId"].as_str().unwrap();
    let epoch = attached["viewEpoch"].as_u64().unwrap();
    let action = || {
        serde_json::from_value::<HostAction>(json!({"action":"workflow","viewId":id,"viewEpoch":epoch,"workflow":{"action":"list_definitions"}})).unwrap()
    };
    assert!(
        host.workflow_action("w", root.path(), "s", action(), |_, _, _, _| async {
            panic!("unready view invoked service")
        })
        .await
        .is_err()
    );
    host.action(
        "w",
        root.path(),
        "s",
        HostAction::ViewReady { view_id: id.into() },
    )
    .await
    .unwrap();
    let result = host
        .workflow_action(
            "w",
            root.path(),
            "s",
            action(),
            |owner, base, _, invocation| async move {
                assert_eq!(std::path::Path::new(&owner), base);
                assert_eq!(invocation.session_id.as_deref(), Some("s"));
                json!({"ok":true,"data":{"definitions":[]}})
            },
        )
        .await
        .unwrap();
    assert_eq!(result["ok"], true);
    for (workspace, session, epoch) in [
        ("other", "s", epoch),
        ("w", "other", epoch),
        ("w", "s", epoch + 1),
    ] {
        let action=serde_json::from_value(json!({"action":"workflow","viewId":id,"viewEpoch":epoch,"workflow":{"action":"list_definitions"}})).unwrap();
        assert!(
            host.workflow_action(
                workspace,
                root.path(),
                session,
                action,
                |_, _, _, _| async { panic!("foreign view invoked service") }
            )
            .await
            .is_err()
        );
    }
    let denied=serde_json::from_value(json!({"action":"workflow","viewId":id,"viewEpoch":epoch,"workflow":{"action":"apply","workflow_id":"x","source_path":"x.yaml","expected_revision":0}})).unwrap();
    assert!(
        host.workflow_action("w", root.path(), "s", denied, |_, _, _, _| async {
            panic!("view applied arbitrary source")
        })
        .await
        .is_err()
    );
    let select=serde_json::from_value(json!({"action":"select_workflow","viewId":id,"viewEpoch":epoch,"target":{"kind":"definition","workflow_id":"x","revision":1},"nodeId":"missing"})).unwrap();
    assert!(
        host.workflow_action("w", root.path(), "s", select, |_, _, _, _| async {
            json!({"ok":true,"data":{"graph":{"nodes":[{"id":"real"}]}}})
        })
        .await
        .is_err()
    );
    host.action(
        "w",
        root.path(),
        "s",
        HostAction::Detach { view_id: id.into() },
    )
    .await
    .unwrap();
    assert!(
        host.workflow_action("w", root.path(), "s", action(), |_, _, _, _| async {
            panic!("detached view invoked service")
        })
        .await
        .is_err()
    );
    host.action(
        "w",
        root.path(),
        "s",
        HostAction::Close {
            instance_id: instance["id"].as_str().unwrap().into(),
        },
    )
    .await
    .unwrap();
}

#![cfg(unix)]
use gewu_protocol::plugin::HostAction;
use gewu_server::plugins::{
    PluginHost,
    state::{GenerationState, StateStore},
    stdio::Limits,
};
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt};

#[tokio::test]
async fn damaged_generations_are_blocked_without_blocking_healthy_plugins_or_uninstall() {
    let home = tempfile::tempdir().unwrap();
    let store = StateStore::new(home.path().join(".gewu"));
    for id in ["healthy", "missing", "invalid", "runtime", "disabled"] {
        let generation = GenerationState {
            release_id: format!("{id}-1.0.0"),
            package_path: format!("plugins/{id}/generations/{id}-1.0.0/package"),
            runtime_path: matches!(id, "runtime" | "disabled")
                .then(|| format!("plugins/{id}/generations/{id}-1.0.0/runtime")),
            package_sha256: "local-directory".into(),
            runtime_sha256: None,
            installed_at: "local".into(),
            runtime: None,
        };
        store.stage_generation(id, &generation, |root| {
            fs::create_dir(root.join("package"))?;
            fs::write(root.join("package/adapter"), "#!/bin/sh\nexit 0\n")?;
            fs::set_permissions(root.join("package/adapter"), fs::Permissions::from_mode(0o755))?;
            fs::write(root.join("package/plugin.json"), format!(r#"{{"apiVersion":"gewu.plugin/v1","id":"{id}","title":"Demo","version":"1.0.0","scope":"workspace","backend":{{"connector":"gewu-stdio","config":{{"entry":"adapter"}}}}}}"#))?;
            Ok(())
        }).unwrap();
        store.commit_active(id, generation, "stable").unwrap();
    }
    fs::remove_dir_all(store.generation_root("missing", "missing-1.0.0").unwrap()).unwrap();
    let invalid = store
        .generation_root("invalid", "invalid-1.0.0")
        .unwrap()
        .join("package");
    fs::write(invalid.join("plugin.json"), "not-json").unwrap();
    store.set_enabled("disabled", false).unwrap();
    // SAFETY: this binary has one test and no subprocess has started yet.
    unsafe { std::env::set_var("HOME", home.path()) };
    let config = home.path().join("config.json");
    fs::write(&config, "{}").unwrap();
    let entries = BTreeMap::from([
        (
            "runtime".into(),
            serde_json::from_value(serde_json::json!({"enabled":true})).unwrap(),
        ),
        (
            "invalid".into(),
            serde_json::from_value(serde_json::json!({"package":invalid,"enabled":true})).unwrap(),
        ),
    ]);
    let host = PluginHost::from_config(&entries, Some(&config), Limits::default()).unwrap();
    assert!(
        host.catalog()
            .iter()
            .any(|row| row["id"] == "healthy" && row["enabled"] == true)
    );
    for id in ["missing", "invalid", "runtime", "disabled"] {
        let rows: Vec<_> = host
            .catalog()
            .into_iter()
            .filter(|row| row["id"] == id)
            .collect();
        assert_eq!(rows.len(), 1, "{id}: {rows:?}");
        assert_eq!(rows[0]["blocked"], true, "{id}: {:?}", rows[0]);
        assert_eq!(rows[0]["available"], false);
        assert_eq!(rows[0]["enabled"], false);
        assert!(!rows[0]["error"].as_str().unwrap().is_empty());
        assert!(host.open(id, "workspace", home.path(), None).await.is_err());
        assert!(
            host.action(
                "workspace",
                home.path(),
                "session",
                HostAction::SetEnabled {
                    plugin_id: id.into(),
                    enabled: true
                }
            )
            .await
            .is_err()
        );
        if id == "runtime" {
            let mut saved = store.load().unwrap();
            saved
                .plugins
                .get_mut(id)
                .unwrap()
                .generations
                .get_mut("runtime-1.0.0")
                .unwrap()
                .runtime_path = None;
            store.save(&saved).unwrap();
            assert!(
                host.catalog().iter().any(|row| row["id"] == id
                    && row["available"] == true
                    && row["blocked"] == false)
            );
        }
        store.uninstall(id).unwrap();
        assert!(
            !host.catalog().iter().any(|row| row["id"] == id),
            "stale blocked row: {id}"
        );
    }
    fs::write(store.state_path(), "not-json").unwrap();
    assert!(PluginHost::from_config(&BTreeMap::new(), Some(&config), Limits::default()).is_err());
    assert_eq!(fs::read_to_string(store.state_path()).unwrap(), "not-json");
}

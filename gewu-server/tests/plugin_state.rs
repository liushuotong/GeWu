use gewu_server::plugins::state::{GenerationState, StateStore};
use std::collections::BTreeMap;

fn generation(id: &str) -> GenerationState {
    GenerationState {
        release_id: id.into(),
        package_path: format!("plugins/paper/generations/{id}/package"),
        runtime_path: None,
        package_sha256: "a".repeat(64),
        runtime_sha256: None,
        installed_at: "2026-11-19T00:00:00Z".into(),
        runtime: None,
    }
}

fn stage(store: &StateStore, value: &GenerationState) {
    store.stage_generation("paper", value, |root| {
        let package = root.join("package");
        std::fs::create_dir(&package)?;
        std::fs::write(package.join("plugin.json"), r#"{"apiVersion":"gewu.plugin/v1","id":"paper","title":"Paper","version":"1.0.0","scope":"workspace","backend":{"connector":"gewu-stdio","config":{"entry":"adapter"}}}"#)?;
        std::fs::write(package.join("adapter"), "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(package.join("adapter"), std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }).unwrap();
}

#[test]
fn concurrent_commits_preserve_both_plugins() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path());
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for plugin in ["paper", "manimble"] {
            let (store, barrier) = (&store, &barrier);
            scope.spawn(move || {
                barrier.wait();
                store
                    .commit_active(plugin, generation(&format!("{plugin}-1.0.0")), "stable")
                    .unwrap();
            });
        }
    });
    assert_eq!(store.load().unwrap().plugins.len(), 2);
}

#[test]
fn uninstall_preserves_another_plugins_update_while_waiting_for_state_lock() {
    use std::{
        fs::OpenOptions,
        time::{Duration, Instant},
    };
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path());
    let paper = generation("paper-1.0.0");
    stage(&store, &paper);
    store.commit_active("paper", paper, "stable").unwrap();
    store
        .commit_active("manimble", generation("manimble-1.0.0"), "stable")
        .unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp.path().join("plugins/state.lock"))
        .unwrap();
    lock.lock().unwrap();
    let worker_store = store.clone();
    let worker = std::thread::spawn(move || worker_store.uninstall("paper"));
    let lease = temp.path().join("leases/paper/paper-1.0.0");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(file) = OpenOptions::new().read(true).write(true).open(&lease)
            && file.try_lock().is_err()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "uninstall did not acquire its generation lease"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // This writer owns the state lock while uninstall is waiting for it.
    let mut state = store.load().unwrap();
    state.plugins.get_mut("manimble").unwrap().enabled = false;
    store.save(&state).unwrap();
    lock.unlock().unwrap();
    worker.join().unwrap().unwrap();
    let state = store.load().unwrap();
    assert!(!state.plugins.contains_key("paper"));
    assert!(
        !state.plugins["manimble"].enabled,
        "uninstall replaced another plugin's newer state"
    );
}

#[test]
fn active_pointer_is_atomic_and_rollback_keeps_user_data_outside_plugin_root() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("keep.txt"), "keep").unwrap();
    let store = StateStore::new(temp.path().join(".gewu"));
    let first = generation("paper-0.1.0");
    let second = generation("paper-0.2.0");
    stage(&store, &first);
    store.commit_active("paper", first, "stable").unwrap();
    stage(&store, &second);
    store.commit_active("paper", second, "stable").unwrap();
    assert_eq!(store.rollback("paper").unwrap(), "paper-0.1.0");
    let state = store.load().unwrap();
    let paper = state.plugins.get("paper").unwrap();
    assert_eq!(paper.active_generation.as_deref(), Some("paper-0.1.0"));
    assert_eq!(
        paper.generations,
        BTreeMap::from([
            ("paper-0.1.0".into(), generation("paper-0.1.0")),
            ("paper-0.2.0".into(), generation("paper-0.2.0")),
        ])
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("keep.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn failed_staging_does_not_create_a_generation_or_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path().join(".gewu"));
    assert!(
        store
            .stage_generation("paper", &generation("paper-0.2.0"), |_root| anyhow::bail!(
                "probe failed"
            ))
            .is_err()
    );
    assert!(
        !store
            .root()
            .join("plugins/paper/generations/paper-0.2.0")
            .exists()
    );
    assert!(store.load().unwrap().plugins.is_empty());
}

#[test]
fn removing_one_generation_preserves_the_other_generation_and_rollback_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path().join(".gewu"));
    let first = generation("paper-0.1.0");
    let second = generation("paper-0.2.0");
    stage(&store, &first);
    store.commit_active("paper", first, "stable").unwrap();
    stage(&store, &second);
    store.commit_active("paper", second, "stable").unwrap();

    store.remove_generation("paper", "paper-0.1.0").unwrap();
    let state = store.load().unwrap();
    let paper = state.plugins.get("paper").unwrap();
    assert_eq!(paper.active_generation.as_deref(), Some("paper-0.2.0"));
    assert_eq!(paper.previous_generation, None);
    assert!(
        !store
            .generation_root("paper", "paper-0.1.0")
            .unwrap()
            .exists()
    );
    assert!(
        store
            .generation_root("paper", "paper-0.2.0")
            .unwrap()
            .exists()
    );
}

#[test]
fn removing_the_active_generation_rolls_back_to_the_previous_generation() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path().join(".gewu"));
    let first = generation("paper-0.1.0");
    let second = generation("paper-0.2.0");
    for value in [first, second] {
        stage(&store, &value);
        store.commit_active("paper", value, "stable").unwrap();
    }

    store.remove_generation("paper", "paper-0.2.0").unwrap();
    let state = store.load().unwrap();
    let paper = state.plugins.get("paper").unwrap();
    assert_eq!(paper.active_generation.as_deref(), Some("paper-0.1.0"));
    assert_eq!(paper.previous_generation, None);
}

#[test]
fn missing_retired_generation_can_be_removed_without_losing_active_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path());
    for id in ["paper-0.1.0", "paper-0.2.0"] {
        let value = generation(id);
        stage(&store, &value);
        store.commit_active("paper", value, "stable").unwrap();
    }
    std::fs::remove_dir_all(store.generation_root("paper", "paper-0.1.0").unwrap()).unwrap();
    store.remove_generation("paper", "paper-0.1.0").unwrap();
    let state = store.load().unwrap();
    assert_eq!(
        state.plugins["paper"].active_generation.as_deref(),
        Some("paper-0.2.0")
    );
    assert_eq!(state.plugins["paper"].previous_generation, None);
    assert_eq!(state.plugins["paper"].generations.len(), 1);
}

#[test]
fn missing_rollback_or_replacement_is_rejected_without_mutating_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path());
    for id in ["paper-0.1.0", "paper-0.2.0"] {
        let value = generation(id);
        stage(&store, &value);
        store.commit_active("paper", value, "stable").unwrap();
    }
    std::fs::remove_dir_all(store.generation_root("paper", "paper-0.1.0").unwrap()).unwrap();
    let before = std::fs::read(store.state_path()).unwrap();
    assert!(store.rollback("paper").is_err());
    assert_eq!(std::fs::read(store.state_path()).unwrap(), before);
    let error = store
        .remove_generation("paper", "paper-0.2.0")
        .unwrap_err()
        .to_string();
    assert!(error.contains("uninstall"), "{error}");
    assert_eq!(std::fs::read(store.state_path()).unwrap(), before);
    store.uninstall("paper").unwrap();
    assert!(store.load().unwrap().plugins.is_empty());
}

#[test]
fn removing_a_generation_does_not_roll_back_when_the_derived_pointer_fails() {
    let temp = tempfile::tempdir().unwrap();
    let store = StateStore::new(temp.path());
    for id in ["paper-0.1.0", "paper-0.2.0"] {
        let value = generation(id);
        stage(&store, &value);
        store.commit_active("paper", value, "stable").unwrap();
    }
    let pointer = store.root().join("plugins/paper/active.json");
    std::fs::remove_file(&pointer).unwrap();
    std::fs::create_dir(&pointer).unwrap();
    store.remove_generation("paper", "paper-0.2.0").unwrap();
    assert_eq!(
        store.load().unwrap().plugins["paper"]
            .active_generation
            .as_deref(),
        Some("paper-0.1.0")
    );
    assert!(
        !store
            .generation_root("paper", "paper-0.2.0")
            .unwrap()
            .exists()
    );
}

#[test]
fn invalid_package_or_runtime_cannot_become_a_rollback_or_removal_target() {
    for runtime in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let store = StateStore::new(temp.path());
        for id in ["paper-0.1.0", "paper-0.2.0"] {
            let mut value = generation(id);
            stage(&store, &value);
            if id == "paper-0.1.0" {
                if runtime {
                    let path = format!("plugins/paper/generations/{id}/runtime");
                    std::fs::create_dir(store.root().join(&path)).unwrap();
                    value.runtime_path = Some(path);
                } else {
                    std::fs::write(
                        store.root().join(&value.package_path).join("plugin.json"),
                        "not-json",
                    )
                    .unwrap();
                }
            }
            store.commit_active("paper", value, "stable").unwrap();
        }
        let before = std::fs::read(store.state_path()).unwrap();
        assert!(store.rollback("paper").is_err());
        assert!(store.remove_generation("paper", "paper-0.2.0").is_err());
        assert_eq!(std::fs::read(store.state_path()).unwrap(), before);
    }
}

use gewu_protocol::release::*;
use jsonschema::validator_for;
use serde_json::Value;

fn formal_release() -> Value {
    serde_json::json!({
        "schemaVersion":"gewu.release/v1", "releaseId":"demo-1.0.0", "plugin":"demo", "version":"1.0.0",
        "channel":"stable", "gewu":{"api":"gewu.plugin/v1", "host":">=0.1.7"},
        "package":{"url":"https://example.invalid/package.zip", "sha256":"a".repeat(64), "bytes":100},
        "runtimePlan":{"schemaVersion":"gewu.runtime-plan/v1", "policies":["external","managed","bundled"], "providers":[
            {"kind":"external", "id":"host-python", "target":{"os":"linux","arch":"x86_64","libc":"glibc"},
             "executable":{"commands":["python3"]}, "probe":{"args":["--version"]}},
            {"kind":"managed", "id":"managed-python", "target":{"os":"linux","arch":"x86_64","libc":"glibc"},
             "manager":"micromamba", "packages":["python=3.11"], "probe":{"args":["--version"]}},
            {"kind":"bundled", "id":"demo-runtime", "version":"1.0.0", "target":{"os":"linux","arch":"x86_64","libc":"glibc"},
             "artifact":{"url":"https://example.invalid/runtime.zip", "sha256":"b".repeat(64), "bytes":200},
             "manifest":{"url":"https://example.invalid/runtime.json", "sha256":"c".repeat(64), "bytes":300},
             "profile":"core", "requirements":{"minimumGlibc":"2.28"}, "unpackedBytes":500,"installedBytesUpperBound":1000}
        ]},
        "requiredFeatures":["offline-pixi-pack","webapp-origin"], "capabilities":[],"permissions":[],
        "provenance":{"builder":"test","source":"https://example.invalid/demo","sourceCommit":"a".repeat(40),
                      "buildInputs":[],"createdAt":"2026-12-03T00:00:00Z"}
    })
}

#[test]
fn formal_v1_release_uses_one_plan_for_all_acquisition_kinds() {
    let schema = validator_for(&serde_json::from_str(RELEASE_SCHEMA).unwrap()).unwrap();
    let release = formal_release();
    schema.validate(&release).unwrap();
    let parsed: Release = serde_json::from_value(release.clone()).unwrap();
    schema
        .validate(&serde_json::to_value(&parsed).unwrap())
        .unwrap();
    let target = Target {
        os: "linux".into(),
        arch: "x86_64".into(),
        libc: Some("glibc".into()),
    };
    let index = MarketplaceIndex {
        schema_version: "gewu.marketplace/v1".into(),
        repository: "test".into(),
        key_id: "test".into(),
        generated_at: "2026-12-03T00:00:00Z".into(),
        expires_at: "2099-01-01T00:00:00Z".into(),
        releases: vec![parsed],
    };
    assert_eq!(
        index
            .select("demo", "stable", &target, "2026-12-03T00:00:00Z")
            .unwrap()
            .1
            .id,
        "demo-runtime"
    );
    for kind in ["external", "managed", "bundled"] {
        let mut single = release.clone();
        single["runtimePlan"]["policies"] = serde_json::json!([kind]);
        single["runtimePlan"]["providers"]
            .as_array_mut()
            .unwrap()
            .retain(|p| p["kind"] == kind);
        schema.validate(&single).unwrap();
    }
    for (pointer, value) in [
        (
            "/runtimePlan/providers/0/manager",
            serde_json::json!("micromamba"),
        ),
        ("/runtimePlan/providers/1/packages", serde_json::json!([])),
        (
            "/runtimePlan/providers/2/requirements",
            serde_json::json!({"minimumOsVersion":"14.0"}),
        ),
        (
            "/runtimePlan/providers/2/profile",
            serde_json::json!("unknown"),
        ),
        (
            "/runtimePlan/providers/2/unpackedBytes",
            serde_json::json!(0),
        ),
    ] {
        let mut bad = release.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        bad.pointer_mut(parent).unwrap()[field] = value;
        assert!(!schema.is_valid(&bad), "accepted invalid {pointer}");
    }
    for field in [
        "profile",
        "requirements",
        "unpackedBytes",
        "installedBytesUpperBound",
    ] {
        let mut bad = release.clone();
        bad["runtimePlan"]["providers"][2]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(!schema.is_valid(&bad), "accepted missing bundled {field}");
    }
    let mut parallel = release.clone();
    parallel["runtimes"] = serde_json::json!([]);
    assert!(!schema.is_valid(&parallel));
    for version in ["gewu.release/v2", "gewu.release/v3"] {
        let mut bad = release.clone();
        bad["schemaVersion"] = version.into();
        assert!(!schema.is_valid(&bad));
    }
}

#[test]
fn formal_v1_runtime_requires_an_explicit_installation_kind() {
    let schema = validator_for(&serde_json::from_str(RUNTIME_SCHEMA).unwrap()).unwrap();
    let mut runtime: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/runtime.json")).unwrap();
    runtime["target"]["libc"] = "glibc".into();
    for installation in [
        serde_json::json!({"kind":"ready"}),
        serde_json::json!({"kind":"pixi-pack","archive":"payload/environment.tar","unpacker":"tools/pixi-unpack","environmentName":"env"}),
    ] {
        runtime["installation"] = installation;
        schema.validate(&runtime).unwrap();
        serde_json::from_value::<RuntimeManifest>(runtime.clone()).unwrap();
    }
    runtime["installation"]
        .as_object_mut()
        .unwrap()
        .remove("archive");
    assert!(!schema.is_valid(&runtime));
    runtime["installation"] =
        serde_json::json!({"kind":"ready","archive":"payload/environment.tar"});
    assert!(!schema.is_valid(&runtime));
    runtime.as_object_mut().unwrap().remove("installation");
    assert!(!schema.is_valid(&runtime));
}

fn valid() -> Value {
    serde_json::from_str(include_str!("fixtures/release-v1/valid.json")).unwrap()
}

fn distribution_schema(source: &str) -> jsonschema::Validator {
    let registry = jsonschema::Registry::new()
        .add(
            "urn:gewu:release:v1",
            serde_json::from_str::<Value>(RELEASE_SCHEMA).unwrap(),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::from_str(source).unwrap())
        .unwrap()
}

fn bundled_mut(release: &mut Release) -> &mut RuntimeRef {
    let RuntimeProvider::Bundled(runtime) = &mut release.runtime_plan.providers[0] else {
        panic!("expected bundled fixture")
    };
    runtime
}

#[test]
fn catalog_order_does_not_pick_older_or_revoked_releases() {
    let mut index: SignedMarketplaceIndex =
        serde_json::from_str(include_str!("fixtures/release-v1/marketplace.json")).unwrap();
    let base: Release = serde_json::from_value(valid()).unwrap();
    index.index.releases = ["0.9.0", "0.10.0", "1.0.0"]
        .into_iter()
        .map(|version| {
            let mut release = base.clone();
            release.version = version.into();
            if version == "1.0.0" {
                release.revocation = Some(Revocation {
                    reason: "withdrawn".into(),
                    revoked_at: "2026-11-19T00:00:00Z".into(),
                });
            }
            release
        })
        .collect();
    let now = "2026-11-19T00:00:00Z";
    assert_eq!(
        index
            .index
            .select_release_version("paper", None, "stable", now)
            .unwrap()
            .version,
        "0.10.0"
    );
    assert_eq!(
        index
            .index
            .select_release_version("paper", Some("1.0.0"), "stable", now)
            .unwrap_err(),
        ReleaseSelectionError::Revoked
    );
}

#[test]
fn bundle_selection_falls_back_to_the_latest_release_for_this_target() {
    let mut index: SignedMarketplaceIndex =
        serde_json::from_str(include_str!("fixtures/release-v1/marketplace.json")).unwrap();
    let base: Release = serde_json::from_value(valid()).unwrap();
    let target = base.bundled_runtimes().next().unwrap().target.clone();
    let mut newest = base.clone();
    newest.version = "99.0.0".into();
    bundled_mut(&mut newest).target.arch = "aarch64".into();
    index.index.releases = vec![newest, base.clone()];
    assert_eq!(
        index
            .index
            .select("paper", "stable", &target, "2026-11-19T00:00:00Z")
            .unwrap()
            .0
            .version,
        base.version
    );
}

#[test]
fn release_runtime_and_marketplace_fixtures_match_their_schemas() {
    let release: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/valid.json")).unwrap();
    let runtime: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/runtime.json")).unwrap();
    let marketplace: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/marketplace.json")).unwrap();
    assert!(
        validator_for(&serde_json::from_str(RELEASE_SCHEMA).unwrap())
            .unwrap()
            .is_valid(&release)
    );
    assert!(
        validator_for(&serde_json::from_str(RUNTIME_SCHEMA).unwrap())
            .unwrap()
            .is_valid(&runtime)
    );
    assert!(distribution_schema(MARKETPLACE_SCHEMA).is_valid(&marketplace));
    serde_json::from_value::<Release>(release).unwrap();
    serde_json::from_value::<RuntimeManifest>(runtime).unwrap();
    serde_json::from_value::<SignedMarketplaceIndex>(marketplace).unwrap();
}

#[test]
fn invalid_release_fields_are_rejected_deterministically() {
    let schema = validator_for(&serde_json::from_str(RELEASE_SCHEMA).unwrap()).unwrap();
    for (pointer, bad_value) in [
        ("/schemaVersion", serde_json::json!("gewu.release/v0")),
        ("/package/sha256", serde_json::json!("not-a-digest")),
        ("/gewu/api", serde_json::json!("gewu.plugin/v99")),
        ("/runtimePlan/providers", serde_json::json!([])),
    ] {
        let mut value = valid();
        *value.pointer_mut(pointer).unwrap() = bad_value;
        assert!(
            !schema.is_valid(&value),
            "invalid {pointer} unexpectedly matches schema"
        );
    }
}

#[test]
fn provider_release_and_plan_match_schemas() {
    let release: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/providers.json")).unwrap();
    let plan: Value =
        serde_json::from_str(include_str!("fixtures/release-v1/runtime-plan.json")).unwrap();
    assert!(
        validator_for(&serde_json::from_str(RELEASE_SCHEMA).unwrap())
            .unwrap()
            .is_valid(&release)
    );
    assert!(distribution_schema(RUNTIME_PLAN_SCHEMA).is_valid(&plan));
    let release: Release = serde_json::from_value(release).unwrap();
    assert!(release.bundled_runtimes().next().is_none());
    assert_eq!(release.runtime_plan.providers.len(), 2);
    let plan: RuntimePlan = serde_json::from_value(plan).unwrap();
    let linux = Target {
        os: "linux".into(),
        arch: "x86_64".into(),
        libc: Some("glibc".into()),
    };
    let macos = Target {
        os: "macos".into(),
        arch: "aarch64".into(),
        libc: None,
    };
    assert_eq!(plan.select("auto", &linux).unwrap().kind(), "external");
    assert_eq!(plan.select("managed", &linux).unwrap().kind(), "managed");
    assert_eq!(plan.select("bundled", &linux).unwrap().kind(), "bundled");
    assert!(plan.select("managed", &macos).is_none());
}

#[test]
fn provider_release_selects_without_a_bundled_runtime() {
    let release: Release =
        serde_json::from_str(include_str!("fixtures/release-v1/providers.json")).unwrap();
    let index = MarketplaceIndex {
        schema_version: "gewu.marketplace/v1".into(),
        repository: "official".into(),
        generated_at: "2026-11-19T00:00:00Z".into(),
        expires_at: "2026-12-19T00:00:00Z".into(),
        key_id: "official-v1".into(),
        releases: vec![release],
    };
    let target = Target {
        os: "linux".into(),
        arch: "x86_64".into(),
        libc: Some("glibc".into()),
    };
    let release = index
        .select_release_version("manimble", None, "stable", "2026-11-19T00:00:00Z")
        .unwrap();
    assert_eq!(release.runtime_plan.providers.len(), 2);
    assert_eq!(
        index
            .select_version("manimble", None, "stable", &target, "2026-11-19T00:00:00Z")
            .err(),
        Some(ReleaseSelectionError::RuntimeUnavailable)
    );
}

#[test]
fn selection_reports_expiry_revocation_and_runtime_mismatch() {
    let release: Release = serde_json::from_value(valid()).unwrap();
    let index = MarketplaceIndex {
        schema_version: "gewu.marketplace/v1".into(),
        repository: "official".into(),
        generated_at: "2026-11-19T00:00:00Z".into(),
        expires_at: "2026-12-19T00:00:00Z".into(),
        key_id: "official-v1".into(),
        releases: vec![release],
    };
    let target = Target {
        os: "linux".into(),
        arch: "x86_64".into(),
        libc: Some("glibc".into()),
    };
    assert!(matches!(
        index.select("paper", "stable", &target, "2026-11-19T00:00:00Z"),
        Ok(_)
    ));
    assert_eq!(
        index.select("paper", "stable", &target, "2027-01-01T00:00:00Z"),
        Err(ReleaseSelectionError::Expired)
    );
    let wrong = Target {
        os: "macos".into(),
        arch: "aarch64".into(),
        libc: None,
    };
    assert_eq!(
        index.select("paper", "stable", &wrong, "2026-11-19T00:00:00Z"),
        Err(ReleaseSelectionError::RuntimeUnavailable)
    );
}

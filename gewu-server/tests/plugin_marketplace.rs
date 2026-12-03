use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use futures::stream;
use gewu_protocol::release::Artifact;
use gewu_server::plugins::artifacts::{ArtifactStore, sha256_bytes};
use gewu_server::plugins::diagnostics::{self, Attempt};
use gewu_server::plugins::marketplace::{
    MarketplaceClient, MarketplaceError, MarketplaceRepository,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(Clone)]
struct SlowStream {
    bytes: Arc<Vec<u8>>,
    resume: Arc<tokio::sync::Notify>,
}

async fn slow_stream(State(state): State<SlowStream>, headers: HeaderMap) -> Response {
    let range = headers
        .get("range")
        .and_then(|value| value.to_str().ok())
        .unwrap();
    let (start, end) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let start: usize = start.parse().unwrap();
    let end = end.parse::<usize>().unwrap().min(state.bytes.len() - 1);
    let body = state.bytes[start..=end].to_vec();
    let total = state.bytes.len();
    let stream = stream::unfold(
        (body, 0usize, state.resume),
        move |(body, at, resume)| async move {
            if at >= body.len() {
                return None;
            }
            if start == 0 && at == 4 * 1024 * 1024 {
                resume.notified().await;
            }
            let next = (at + 4 * 1024 * 1024).min(body.len());
            Some((
                Ok::<_, std::io::Error>(body[at..next].to_vec()),
                (body, next, resume),
            ))
        },
    );
    (
        StatusCode::PARTIAL_CONTENT,
        [("content-range", format!("bytes {start}-{end}/{total}"))],
        Body::from_stream(stream),
    )
        .into_response()
}

#[tokio::test]
async fn a_slow_download_reports_bytes_before_the_first_range_finishes() {
    let bytes = vec![7u8; 40 * 1024 * 1024];
    let resume = Arc::new(tokio::sync::Notify::new());
    let state = SlowStream {
        bytes: Arc::new(bytes.clone()),
        resume: resume.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let artifact = Artifact {
        url: format!("http://{}/artifact", listener.local_addr().unwrap()),
        sha256: sha256_bytes(&bytes),
        bytes: bytes.len() as u64,
    };
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/artifact", get(slow_stream))
                .with_state(state),
        )
        .into_future(),
    );
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let store = ArtifactStore::new(temp.path().join("store"));
    let client = MarketplaceClient::new(repository().0, temp.path());
    let mut report = Attempt::start(
        &root,
        None,
        serde_json::json!({"plugin":"demo"}),
        None,
        &root,
    )
    .unwrap();
    let attempt = report.id().to_string();
    report.stage("runtime_download");
    let total = artifact.bytes;
    let download = tokio::spawn(async move {
        let path = client
            .download_artifact(&artifact, &store, Some(&mut report))
            .await
            .unwrap();
        std::fs::read(path).unwrap().len() as u64
    });
    let partial = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let reading = diagnostics::read(&root, &attempt, None).unwrap();
            let completed = reading["report"]["progress"]["completedBytes"]
                .as_u64()
                .unwrap_or(0);
            if completed > 0 {
                break completed;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    resume.notify_one();
    assert_eq!(download.await.unwrap(), total);
    server.abort();
    let partial = partial.expect("no byte progress before the first range completed");
    assert!(partial <= 4 * 1024 * 1024);
}

fn repository() -> (MarketplaceRepository, Vec<u8>, Vec<u8>) {
    let seed = [7u8; 32];
    let keypair = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    let index = br#"{"schemaVersion":"gewu.marketplace/v1","repository":"official","generatedAt":"2026-11-19T00:00:00Z","expiresAt":"2026-12-19T00:00:00Z","keyId":"official-v1","releases":[]}"#;
    let signature = BASE64.encode(keypair.sign(index).as_ref()).into_bytes();
    let repository = MarketplaceRepository {
        id: "official".into(),
        index_url: "http://127.0.0.1:9/index.v1.json".into(),
        signature_url: "http://127.0.0.1:9/index.v1.json.sig".into(),
        public_key: keypair.public_key().as_ref().to_vec(),
        key_id: "official-v1".into(),
    };
    (repository, index.to_vec(), signature)
}

#[test]
fn signed_development_catalog_versions_are_rejected() {
    let (repository, index, _) = repository();
    let signing = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    for version in ["gewu.marketplace/v2", "gewu.marketplace/v3"] {
        let mut value: serde_json::Value = serde_json::from_slice(&index).unwrap();
        value["schemaVersion"] = version.into();
        let bytes = serde_json::to_vec(&value).unwrap();
        let signature = BASE64.encode(signing.sign(&bytes).as_ref());
        assert!(
            matches!(
                MarketplaceClient::verify(&bytes, signature.as_bytes(), &repository),
                Err(MarketplaceError::InvalidIndex(_))
            ),
            "accepted {version}"
        );
    }
}

#[test]
fn formal_v1_cache_rejects_an_older_signed_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let (repository, index, signature) = repository();
    let signing = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let client = MarketplaceClient::new(repository, temp.path());
    client.cache(&index, &signature).unwrap();
    let mut old: serde_json::Value = serde_json::from_slice(&index).unwrap();
    old["generatedAt"] = "2026-11-18T00:00:00Z".into();
    let old = serde_json::to_vec(&old).unwrap();
    let signature = BASE64.encode(signing.sign(&old).as_ref());
    assert!(matches!(
        client.cache(&old, signature.as_bytes()),
        Err(MarketplaceError::InvalidIndex(_))
    ));
    assert_eq!(
        client.load_cached().unwrap().generated_at,
        "2026-11-19T00:00:00Z"
    );
}

#[test]
fn formal_v1_signed_bundles_keep_size_profile_and_schema_checks() {
    let (repository, index, _) = repository();
    let signing = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let mut index: serde_json::Value = serde_json::from_slice(&index).unwrap();
    let release: serde_json::Value = serde_json::from_str(include_str!(
        "../../gewu-protocol/tests/fixtures/release-v1/valid.json"
    ))
    .unwrap();
    index["releases"] = serde_json::json!([release]);
    let verify = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        let signature = BASE64.encode(signing.sign(&bytes).as_ref());
        MarketplaceClient::verify(&bytes, signature.as_bytes(), &repository)
    };
    assert_eq!(
        verify(&index).unwrap().releases[0]
            .bundled_runtimes()
            .next()
            .unwrap()
            .profile,
        "core"
    );
    for invalid in [
        "size",
        "duplicate",
        "release-version",
        "plan-version",
        "version-feature",
    ] {
        let mut bad = index.clone();
        match invalid {
            "size" => {
                bad["releases"][0]["runtimePlan"]["providers"][0]["installedBytesUpperBound"] =
                    499.into()
            }
            "duplicate" => {
                let providers = bad["releases"][0]["runtimePlan"]["providers"]
                    .as_array_mut()
                    .unwrap();
                providers.push(providers[0].clone());
            }
            "release-version" => bad["releases"][0]["schemaVersion"] = "gewu.release/v2".into(),
            "plan-version" => {
                bad["releases"][0]["runtimePlan"]["schemaVersion"] = "gewu.runtime-plan/v2".into()
            }
            _ => bad["releases"][0]["requiredFeatures"] = serde_json::json!(["runtime-v2"]),
        }
        assert!(
            matches!(verify(&bad), Err(MarketplaceError::InvalidIndex(_))),
            "accepted {invalid}"
        );
    }
}

#[test]
fn valid_signed_cache_is_available_offline_and_tampering_is_rejected() {
    let (repository, index, signature) = repository();
    let temp = tempfile::tempdir().unwrap();
    let client = MarketplaceClient::new(repository, temp.path());
    assert_eq!(
        client.cache(&index, &signature).unwrap().repository,
        "official"
    );
    assert_eq!(client.load_cached().unwrap().releases.len(), 0);
    let mut tampered = index.clone();
    tampered[10] ^= 1;
    assert!(client.cache(&tampered, &signature).is_err());
}

#[test]
fn oversized_cache_and_wrong_key_are_blocked() {
    let (mut repository, index, signature) = repository();
    repository.public_key[0] ^= 1;
    let client = MarketplaceClient::new(repository, tempfile::tempdir().unwrap().path())
        .with_max_bytes(index.len() - 1);
    assert!(client.cache(&index, &signature).is_err());
    let _ = sha256_bytes(&index);
}

#[test]
fn a_valid_signature_does_not_bypass_marketplace_schema_validation() {
    let (repository, _, _) = repository();
    let invalid = br#"{"schemaVersion":"gewu.marketplace/v1","repository":"official","generatedAt":"2026-11-19T00:00:00Z","expiresAt":"","keyId":"official-v1","releases":[]}"#;
    let keypair = Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap();
    let signature = BASE64.encode(keypair.sign(invalid).as_ref()).into_bytes();
    let client = MarketplaceClient::new(repository, tempfile::tempdir().unwrap().path());
    assert!(client.cache(invalid, &signature).is_err());
}

#[test]
fn artifact_origin_rewrite_changes_only_scheme_host_and_port() {
    let rewritten = gewu_server::plugins::marketplace::rewrite_origin(
        "http://172.16.211.53:3000/gilbert/gewu-marketplace/releases/download/a/b.zip",
        "http://127.0.0.1:19080",
    )
    .unwrap();
    assert_eq!(
        rewritten,
        "http://127.0.0.1:19080/gilbert/gewu-marketplace/releases/download/a/b.zip"
    );
}

#[derive(Clone)]
struct RangeState {
    bytes: Arc<Vec<u8>>,
    first_request: Arc<AtomicUsize>,
    fail_tail: Arc<std::sync::atomic::AtomicBool>,
}

async fn ranged_artifact(State(state): State<RangeState>, headers: HeaderMap) -> impl IntoResponse {
    let Some(range) = headers.get("range").and_then(|value| value.to_str().ok()) else {
        return (
            StatusCode::OK,
            [("content-range", String::new())],
            state.bytes.as_ref().clone(),
        );
    };
    let (start, end) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let start: usize = start.parse().unwrap();
    if start != 0 && state.fail_tail.load(Ordering::SeqCst) {
        return (
            StatusCode::FORBIDDEN,
            [("content-range", String::new())],
            vec![],
        );
    }
    let requested_end: usize = end.parse().unwrap();
    let end = requested_end.min(state.bytes.len() - 1);
    let mut body_end = end;
    if start == 0 && state.first_request.fetch_add(1, Ordering::SeqCst) == 0 {
        body_end = start + 127;
    }
    let body = state.bytes[start..=body_end].to_vec();
    let headers = [(
        "content-range",
        format!("bytes {start}-{body_end}/{}", state.bytes.len()),
    )];
    (StatusCode::PARTIAL_CONTENT, headers, body)
}

#[tokio::test]
async fn large_artifacts_retry_short_ranges_and_verify_the_complete_digest() {
    let bytes: Vec<u8> = (0..(32 * 1024 * 1024 + 17))
        .map(|index| (index % 251) as u8)
        .collect();
    let state = RangeState {
        bytes: Arc::new(bytes.clone()),
        first_request: Arc::new(AtomicUsize::new(0)),
        fail_tail: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/artifact", get(ranged_artifact))
                .with_state(state),
        )
        .into_future(),
    );
    let temp = tempfile::tempdir().unwrap();
    let repository = MarketplaceRepository {
        id: "official".into(),
        index_url: "http://127.0.0.1:9/index".into(),
        signature_url: "http://127.0.0.1:9/signature".into(),
        public_key: vec![0; 32],
        key_id: "official-v1".into(),
    };
    let client = MarketplaceClient::new(repository, temp.path());
    let store = ArtifactStore::new(temp.path().join("store"));
    let artifact = Artifact {
        url: format!("http://{address}/artifact"),
        sha256: sha256_bytes(&bytes),
        bytes: bytes.len() as u64,
    };
    let mut report = Attempt::start(
        temp.path(),
        None,
        serde_json::json!({"plugin":"demo"}),
        None,
        temp.path(),
    )
    .unwrap();
    let attempt = report.id().to_string();
    report.stage("runtime_download");
    let path = client
        .download_artifact(&artifact, &store, Some(&mut report))
        .await
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(store.root().join("sha256").exists());
    let persisted = diagnostics::read(temp.path(), &attempt, None).unwrap();
    assert_eq!(
        persisted["report"]["progress"]["totalBytes"],
        bytes.len() as u64
    );
    assert_eq!(
        persisted["report"]["progress"]["completedBytes"],
        bytes.len() as u64
    );
    server.abort();
    let cached = client
        .download_artifact(&artifact, &store, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(cached).unwrap(), bytes);
}

#[tokio::test]
async fn a_new_client_resumes_after_the_last_complete_range() {
    let bytes = vec![42; 32 * 1024 * 1024 + 1];
    let state = RangeState {
        bytes: Arc::new(bytes.clone()),
        first_request: Arc::new(AtomicUsize::new(1)),
        fail_tail: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let artifact = Artifact {
        url: format!("http://{}/artifact", listener.local_addr().unwrap()),
        sha256: sha256_bytes(&bytes),
        bytes: bytes.len() as u64,
    };
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/artifact", get(ranged_artifact))
                .with_state(state.clone()),
        )
        .into_future(),
    );
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path().join("store"));
    let client = || MarketplaceClient::new(repository().0, temp.path());
    assert!(
        client()
            .download_artifact(&artifact, &store, None)
            .await
            .is_err()
    );
    state.fail_tail.store(false, Ordering::SeqCst);
    let path = client()
        .download_artifact(&artifact, &store, None)
        .await
        .unwrap();
    assert_eq!(state.first_request.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    server.abort();
}

#[derive(Clone)]
struct FallbackState {
    bytes: Arc<Vec<u8>>,
    starts: Arc<Mutex<Vec<usize>>>,
    trick: Arc<AtomicUsize>,
}

async fn ignore_one_range(State(state): State<FallbackState>, headers: HeaderMap) -> Response {
    let range = headers
        .get("range")
        .and_then(|value| value.to_str().ok())
        .unwrap();
    let (start, end) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let start: usize = start.parse().unwrap();
    state.starts.lock().unwrap().push(start);
    if start > 0 && state.trick.fetch_add(1, Ordering::SeqCst) == 0 {
        // A proxy that ignores Range must not poison a later resume: this
        // complete but short 200 body is shorter than the advertised artifact.
        return (StatusCode::OK, Body::from(vec![state.bytes[0]])).into_response();
    }
    let end = end.parse::<usize>().unwrap().min(state.bytes.len() - 1);
    let body = state.bytes[start..=end].to_vec();
    (
        StatusCode::PARTIAL_CONTENT,
        [(
            "content-range",
            format!("bytes {start}-{end}/{}", state.bytes.len()),
        )],
        Body::from_stream(stream::once(async move { Ok::<_, std::io::Error>(body) })),
    )
        .into_response()
}

#[tokio::test]
async fn a_range_ignored_by_the_server_restarts_cleanly_after_a_short_body() {
    let bytes: Vec<u8> = (0..(32 * 1024 * 1024 + 1))
        .map(|index| (index % 251) as u8)
        .collect();
    let state = FallbackState {
        bytes: Arc::new(bytes.clone()),
        starts: Default::default(),
        trick: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/artifact", get(ignore_one_range))
                .with_state(state.clone()),
        )
        .into_future(),
    );
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path().join("store"));
    let client = MarketplaceClient::new(repository().0, temp.path());
    let artifact = Artifact {
        url: format!("http://{address}/artifact"),
        sha256: sha256_bytes(&bytes),
        bytes: bytes.len() as u64,
    };
    let path = client
        .download_artifact(&artifact, &store, None)
        .await
        .expect("a truncated 200 response must restart from zero");
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    let starts = state.starts.lock().unwrap().clone();
    assert_eq!(starts[0], 0);
    assert!(starts.iter().skip(1).any(|start| *start == 0), "{starts:?}");
    server.abort();
}

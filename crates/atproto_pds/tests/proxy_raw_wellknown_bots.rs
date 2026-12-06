//! Integration tests for Service Proxy (`pipethrough`), SSRF guard, 16 `PROTECTED_METHODS`,
//! Read-After-Write overlay (`Atproto-Repo-Rev`), well-known endpoints, `/tls-check`,
//! 20-minute throttled `CrawlNotifier`, and programmatic AI Bot / User account APIs.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::com_atproto::sync::RequestCrawlInput;
use atproto_core::syntax::{Datetime, Did, DidDocument, Nsid, RecordKey, Tid};
use atproto_pds::{
    CRAWL_NOTIFY_INTERVAL, PROTECTED_METHODS, PdsConfig, PdsService, validate_outbound_url,
    verify_service_auth_jwt,
};

async fn spawn_pds(mut config: PdsConfig) -> (String, PdsService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    config.public_url = format!("http://{addr}");
    let pds = PdsService::new(config).expect("init pds");
    let app = pds.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), pds, handle)
}

#[derive(Clone, Default)]
struct MockAppViewState {
    captured_auth: Arc<Mutex<Option<String>>>,
    captured_labelers: Arc<Mutex<Option<String>>>,
    stale_rev: Arc<Mutex<String>>,
    target_did: Arc<Mutex<String>>,
    target_handle: Arc<Mutex<String>>,
}

async fn mock_get_profile(
    State(state): State<MockAppViewState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    *state.captured_auth.lock().unwrap() = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    *state.captured_labelers.lock().unwrap() = headers
        .get("atproto-accept-labelers")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let rev = state.stale_rev.lock().unwrap().clone();
    let did = state.target_did.lock().unwrap().clone();
    let handle = state.target_handle.lock().unwrap().clone();
    let mut resp = Json(json!({
        "did": did,
        "handle": handle,
        "displayName": "Stale AppView Name",
        "description": "Stale AppView Bio"
    }))
    .into_response();
    resp.headers_mut().insert(
        "atproto-repo-rev",
        HeaderValue::from_str(&rev).unwrap(),
    );
    resp.headers_mut().insert(
        "atproto-content-labelers",
        HeaderValue::from_static("did:plc:labeler0000000000000000"),
    );
    resp
}

async fn mock_get_timeline(
    State(state): State<MockAppViewState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    *state.captured_auth.lock().unwrap() = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let rev = state.stale_rev.lock().unwrap().clone();
    let mut resp = Json(json!({
        "feed": [
            {
                "post": {
                    "uri": "at://did:plc:other00000000000000000000/app.bsky.feed.post/3k00000000001",
                    "cid": "bafyreie5737gdxlw5i64vzichcalba3z2v5n6icifvx5xytvske7mr3hpm",
                    "author": { "did": "did:plc:other00000000000000000000", "handle": "other.test" },
                    "record": { "$type": "app.bsky.feed.post", "text": "Older feed item" },
                    "likeCount": 0,
                    "viewer": {}
                }
            }
        ]
    }))
    .into_response();
    resp.headers_mut().insert(
        "atproto-repo-rev",
        HeaderValue::from_str(&rev).unwrap(),
    );
    resp
}

#[test]
fn test_ssrf_guard_blocks_non_unicast_and_http_in_prod() {
    // Production mode (`allow_dev_http = false`)
    assert!(validate_outbound_url("https://public.api.bsky.app", false).is_ok());
    assert!(validate_outbound_url("http://public.api.bsky.app", false).is_err());
    assert!(validate_outbound_url("http://127.0.0.1:3000", false).is_err());
    assert!(validate_outbound_url("https://127.0.0.1", false).is_err());
    assert!(validate_outbound_url("https://169.254.169.254/latest/meta-data", false).is_err());
    assert!(validate_outbound_url("https://10.0.0.1/xrpc", false).is_err());
    assert!(validate_outbound_url("https://192.168.1.5", false).is_err());
    assert!(validate_outbound_url("https://172.16.0.1", false).is_err());
    assert!(validate_outbound_url("https://[::1]:8080", false).is_err());
    assert!(validate_outbound_url("https://localhost/xrpc", false).is_err());
    assert!(validate_outbound_url("https://svc.internal", false).is_err());

    // Dev mode allows local HTTP
    assert!(validate_outbound_url("http://127.0.0.1:3000", true).is_ok());
}

#[tokio::test]
async fn test_proxy_protected_methods_raw_well_known_crawlers_and_bots() {
    // 1. Start Mock AppView & Mock Relay Crawler
    let mock_state = MockAppViewState::default();
    let crawl_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let crawl_hits_clone = crawl_hits.clone();

    let mock_app = Router::new()
        .route("/xrpc/app.bsky.actor.getProfile", get(mock_get_profile))
        .route("/xrpc/app.bsky.feed.getTimeline", get(mock_get_timeline))
        .with_state(mock_state.clone())
        .route(
            "/xrpc/com.atproto.sync.requestCrawl",
            post(move |Json(input): Json<RequestCrawlInput>| {
                let hits = crawl_hits_clone.clone();
                async move {
                    hits.lock().unwrap().push(input.hostname);
                    StatusCode::OK
                }
            }),
        );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_url = format!("http://{mock_addr}");
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    // 2. Start PDS wired to Mock AppView & Mock Relay Crawler
    let tmp = TempDir::new().expect("tempdir");
    let mut cfg = PdsConfig::for_testing(tmp.path(), "community.test");
    cfg.bsky_app_view_did = Some(Did::parse("did:web:appview.test").unwrap());
    cfg.bsky_app_view_url = Some(mock_url.clone());
    cfg.crawlers = vec![mock_url.clone()];
    let (base, pds, pds_handle) = spawn_pds(cfg).await;
    let client = Client::new();

    // 3. Create account and verify CrawlNotifier triggers requestCrawl (and throttles 20m window!)
    let alice: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "alice.community.test", "password": "pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_did_str = alice["did"].as_str().unwrap().to_owned();
    let alice_did = Did::parse(&alice_did_str).unwrap();
    let alice_jwt = alice["accessJwt"].as_str().unwrap().to_owned();
    let did_doc: DidDocument = serde_json::from_value(alice["didDoc"].clone()).unwrap();
    let alice_vk =
        VerifyingKey::from_verification_method(did_doc.atproto_signing_key().unwrap()).unwrap();

    // Wait briefly for async spawn of requestCrawl
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        crawl_hits.lock().unwrap().as_slice(),
        &["community.test".to_owned()]
    );

    // Verify 20-minute throttle window deterministically
    let t0 = Instant::now();
    let crawler_key = "https://relay-throttle-unit.example";
    assert!(pds.crawlers().should_notify_at(crawler_key, t0));
    assert!(!pds
        .crawlers()
        .should_notify_at(crawler_key, t0 + CRAWL_NOTIFY_INTERVAL - Duration::from_secs(1)));
    assert!(pds
        .crawlers()
        .should_notify_at(crawler_key, t0 + CRAWL_NOTIFY_INTERVAL + Duration::from_secs(1)));

    // 4. Verify ALL 16 PROTECTED_METHODS are rejected when proxied!
    assert_eq!(PROTECTED_METHODS.len(), 16);
    for method in PROTECTED_METHODS {
        let resp = client
            .post(format!("{base}/xrpc/{method}"))
            .bearer_auth(&alice_jwt)
            .header("atproto-proxy", "did:web:appview.test#bsky_appview")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            401,
            "protected method '{method}' MUST be rejected when proxied"
        );
    }

    // 5. Commit local profile & local post + like AFTER a stale rev, then verify Proxy + Service Auth + RAW Overlay!
    let stale_rev = Tid::zero().as_str().to_owned();
    *mock_state.stale_rev.lock().unwrap() = stale_rev;
    *mock_state.target_did.lock().unwrap() = alice_did_str.clone();
    *mock_state.target_handle.lock().unwrap() = "alice.community.test".to_owned();

    // Update profile locally
    client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {
                "$type": "app.bsky.actor.profile",
                "displayName": "Fresh Local Alice",
                "description": "Updated just now on PDS"
            }
        }))
        .send()
        .await
        .unwrap();

    // Create a local post and a local like on the mock feed post
    client
        .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "collection": "app.bsky.feed.post",
            "rkey": "freshpost1",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Fresh local post via RAW!",
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();
    client
        .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "collection": "app.bsky.feed.like",
            "record": {
                "$type": "app.bsky.feed.like",
                "subject": {
                    "uri": "at://did:plc:other00000000000000000000/app.bsky.feed.post/3k00000000001",
                    "cid": "bafyreie5737gdxlw5i64vzichcalba3z2v5n6icifvx5xytvske7mr3hpm"
                },
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();

    // Proxy getProfile -> check minted ES256K JWT + forwarded labelers + RAW profile overlay
    let prof_resp = client
        .get(format!(
            "{base}/xrpc/app.bsky.actor.getProfile?actor={alice_did_str}"
        ))
        .bearer_auth(&alice_jwt)
        .header("atproto-accept-labelers", "did:plc:labeler0000000000000000;redact")
        .send()
        .await
        .unwrap();
    assert_eq!(prof_resp.status(), 200);
    let prof_json: Value = prof_resp.json().await.unwrap();
    assert_eq!(prof_json["displayName"], "Fresh Local Alice");
    assert_eq!(prof_json["description"], "Updated just now on PDS");

    let forwarded_labelers = mock_state.captured_labelers.lock().unwrap().clone().unwrap();
    assert_eq!(forwarded_labelers, "did:plc:labeler0000000000000000;redact");
    let raw_auth = mock_state.captured_auth.lock().unwrap().clone().unwrap();
    let minted_jwt = raw_auth.strip_prefix("Bearer ").unwrap();
    let claims = verify_service_auth_jwt(
        minted_jwt,
        Some("did:web:appview.test"),
        Some("app.bsky.actor.getProfile"),
        &alice_vk,
    )
    .expect("valid minted ES256K service JWT forwarded to AppView");
    assert_eq!(claims.iss, alice_did_str);

    // Proxy getTimeline -> RAW prepends local post and overlays local like onto upstream post!
    let tl_json: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let feed = tl_json["feed"].as_array().unwrap();
    assert_eq!(feed.len(), 2);
    assert_eq!(feed[0]["post"]["record"]["text"], "Fresh local post via RAW!");
    assert_eq!(feed[1]["post"]["likeCount"], 1);
    assert!(feed[1]["post"]["viewer"]["like"].as_str().is_some());

    // 6. Operational, Well-Known & /tls-check endpoints
    let health: Value = client
        .get(format!("{base}/xrpc/_health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(health["version"].as_str().is_some());

    let wk_did = client
        .get(format!("{base}/.well-known/atproto-did"))
        .header("host", "alice.community.test:3000")
        .send()
        .await
        .unwrap();
    assert_eq!(wk_did.status(), 200);
    assert_eq!(wk_did.text().await.unwrap(), alice_did_str);

    let wk_miss = client
        .get(format!("{base}/.well-known/atproto-did"))
        .header("host", "nobody.community.test")
        .send()
        .await
        .unwrap();
    assert_eq!(wk_miss.status(), 404);

    let svc_did_doc: DidDocument = client
        .get(format!("{base}/.well-known/did.json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(svc_did_doc.id.as_str(), "did:web:community.test");

    let oauth_pr = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap();
    assert_eq!(oauth_pr.status(), 200);
    assert_eq!(
        oauth_pr
            .headers()
            .get("access-control-allow-origin")
            .unwrap()
            .to_str()
            .unwrap(),
        "*"
    );

    let tls_host = client
        .get(format!("{base}/tls-check?domain=community.test"))
        .send()
        .await
        .unwrap();
    assert_eq!(tls_host.status(), 200);
    assert_eq!(tls_host.json::<Value>().await.unwrap()["success"], true);

    let tls_user = client
        .get(format!("{base}/tls-check?domain=alice.community.test"))
        .send()
        .await
        .unwrap();
    assert_eq!(tls_user.status(), 200);

    let tls_unknown = client
        .get(format!("{base}/tls-check?domain=evil.example"))
        .send()
        .await
        .unwrap();
    assert_eq!(tls_unknown.status(), 404);

    let tls_missing = client
        .get(format!("{base}/tls-check"))
        .send()
        .await
        .unwrap();
    assert_eq!(tls_missing.status(), 400);

    let robots = client.get(format!("{base}/robots.txt")).send().await.unwrap();
    assert_eq!(robots.status(), 200);

    // 7. Programmatic First-Class AI Bot Account API & live subscribe_events()
    let mut rx = pds.subscribe_events();
    let bot1 = pds
        .ensure_account_for_bot("bot-writer-1", &alice_did, "writer-bot.community.test")
        .expect("ensure bot account");
    let bot1_again = pds
        .ensure_account_for_bot("bot-writer-1", &alice_did, "writer-bot.community.test")
        .expect("idempotent bot account");
    assert_eq!(bot1.did, bot1_again.did);
    assert!(bot1.did.is_valid_plc());

    let decl_col = Nsid::parse("app.fabushi.bot.declaration").unwrap();
    let decl_rkey = RecordKey::parse("self").unwrap();
    let bot_decl_out = pds
        .put_record_internal(
            &bot1.did,
            &decl_col,
            decl_rkey,
            json!({
                "$type": "app.fabushi.bot.declaration",
                "actorKind": "bot",
                "ownerDid": alice_did_str,
                "botBadge": "Official AI Author",
                "autonomyMode": "mention_only",
                "capabilities": ["post", "create_book"],
                "maxLoopHops": 5,
                "cooldownMs": 30000,
                "creationEndpoints": [],
                "createdAt": Datetime::now().as_str()
            }),
            Some(true),
        )
        .expect("publish bot declaration");
    assert_eq!(bot_decl_out.validation_status.as_deref(), Some("valid"));

    // Receive live sequenced events (#identity, #account, init #commit, declaration #commit)
    let mut received_types = Vec::new();
    for _ in 0..4 {
        let evt = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evt.did, bot1.did);
        assert!(evt.did_doc.is_some());
        assert!(!evt.frame_bytes.is_empty());
        received_types.push(evt.event_type);
    }
    assert_eq!(
        received_types,
        vec!["#identity", "#account", "#commit", "#commit"]
    );

    pds_handle.abort();
    mock_handle.abort();
}

#[test]
fn test_config_from_env_and_raw_overlay_variants() {
    use std::collections::HashMap;
    use atproto_core::cid::CidV1;
    use atproto_core::syntax::Handle;
    use atproto_pds::{LocalRepoRecord, apply_read_after_write_overlay};

    let mut env_map = HashMap::new();
    env_map.insert("PDS_HOSTNAME", "pds.example.com");
    env_map.insert("PDS_PORT", "3010");
    env_map.insert("PDS_JWT_SECRET", "s3cr3t");
    env_map.insert("PDS_ADMIN_PASSWORD", "adm1n");
    env_map.insert("PDS_BLOB_UPLOAD_LIMIT", "1048576");
    env_map.insert("PDS_CRAWLERS", "https://bsky.network,https://relay.example.com");
    env_map.insert("PDS_INVITE_REQUIRED", "true");
    env_map.insert("PDS_BSKY_APP_VIEW_URL", "https://api.bsky.app");
    env_map.insert("PDS_BSKY_APP_VIEW_DID", "did:web:api.bsky.app");

    let cfg = PdsConfig::from_lookup(|k| env_map.get(k).map(|v| (*v).to_owned())).unwrap();
    assert_eq!(cfg.hostname, "pds.example.com");
    assert_eq!(cfg.port, 3010);
    assert_eq!(cfg.service_did.as_str(), "did:web:pds.example.com");
    assert_eq!(cfg.public_url, "https://pds.example.com");
    assert_eq!(cfg.blob_upload_limit, 1_048_576);
    assert!(cfg.invite_required);
    assert_eq!(cfg.crawlers.len(), 2);

    // Reject bare IP PDS_HOSTNAME in production mode
    let mut bad_ip = env_map.clone();
    bad_ip.insert("PDS_HOSTNAME", "192.0.2.10");
    assert!(PdsConfig::from_lookup(|k| bad_ip.get(k).map(|v| (*v).to_owned())).is_err());

    // Direct RAW overlay check on getPostThread & getProfiles
    let viewer_did = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    let viewer_handle = Handle::parse("alice.example.com").unwrap();
    let root_uri = "at://did:plc:other00000000000000000000/app.bsky.feed.post/3k00000000001";
    let reply_rec = LocalRepoRecord {
        uri: format!("at://{viewer_did}/app.bsky.feed.post/reply1"),
        collection: Nsid::parse("app.bsky.feed.post").unwrap(),
        rkey: RecordKey::parse("reply1").unwrap(),
        cid: CidV1::cid_for_dag_cbor(b"reply-cbor"),
        value: json!({
            "$type": "app.bsky.feed.post",
            "text": "Local reply!",
            "reply": {
                "root": { "uri": root_uri, "cid": CidV1::cid_for_dag_cbor(b"root").to_string() },
                "parent": { "uri": root_uri, "cid": CidV1::cid_for_dag_cbor(b"root").to_string() }
            }
        }),
        indexed_at: Datetime::now().as_str().to_owned(),
    };
    let mut thread_body = json!({
        "thread": {
            "post": { "uri": root_uri, "likeCount": 0, "viewer": {} },
            "replies": []
        }
    });
    assert!(apply_read_after_write_overlay(
        "app.bsky.feed.getPostThread",
        &viewer_did,
        &viewer_handle,
        Some(&json!({ "displayName": "Alice" })),
        &[reply_rec],
        &mut thread_body,
    ));
    assert_eq!(
        thread_body["thread"]["replies"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn t5_p0_1_redirect_ssrf_not_followed_and_p1_5_prod_foreign_handle_rejected() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::any;
    use atproto_core::lexicon::com_atproto::server::CreateAccountInput;
    use atproto_core::syntax::Handle;
    use atproto_pds::PdsError;
    use atproto_pds::proxy::validate_outbound_url;

    // 1. Trailing-dot localhost & internal SSRF targets rejected in prod mode.
    for blocked in [
        "https://localhost./x",
        "https://sub.localhost./x",
        "https://metadata.google.internal./x",
        "https://evil.onion./x",
    ] {
        assert!(
            validate_outbound_url(blocked, false).is_err(),
            "Expected trailing-dot SSRF rejection for {blocked}"
        );
    }

    // 2. Real HTTP 301/302/307/308 redirects -> internal loopback target MUST NOT be followed (0 hits).
    let internal_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&internal_hits);
    let internal_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal_addr = internal_listener.local_addr().unwrap();
    let internal_app = Router::new().fallback(any(move || {
        let c = Arc::clone(&hits_clone);
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, "INTERNAL_SECRET")
        }
    }));
    let internal_handle = tokio::spawn(async move {
        let _ = axum::serve(internal_listener, internal_app).await;
    });

    let redirect_target = format!("http://{internal_addr}/secret");
    let redirector_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirector_addr = redirector_listener.local_addr().unwrap();
    let redirector_app = Router::new().fallback(any(move |req: axum::extract::Request| {
        let loc = redirect_target.clone();
        async move {
            let code = req
                .uri()
                .query()
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("code=")))
                .and_then(|c| c.parse::<u16>().ok())
                .and_then(|c| StatusCode::from_u16(c).ok())
                .unwrap_or(StatusCode::FOUND);
            (
                code,
                [(header::LOCATION, HeaderValue::from_str(&loc).unwrap())],
            )
                .into_response()
        }
    }));
    let redirector_handle = tokio::spawn(async move {
        let _ = axum::serve(redirector_listener, redirector_app).await;
    });

    let dir = TempDir::new().unwrap();
    let mut cfg = PdsConfig::for_testing(dir.path(), "redir.test");
    cfg.local_service_endpoints.insert(
        "did:web:evil-redir.test#bsky_appview".to_owned(),
        format!("http://{redirector_addr}"),
    );
    let pds = PdsService::new(cfg).unwrap();
    let pds_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pds_addr = pds_listener.local_addr().unwrap();
    let pds_router = pds.router();
    let pds_handle = tokio::spawn(async move {
        let _ = axum::serve(pds_listener, pds_router).await;
    });

    let client = Client::new();
    for code in [301u16, 302, 307, 308] {
        let resp = client
            .get(format!(
                "http://{pds_addr}/xrpc/app.bsky.actor.getProfile?actor=alice.redir.test&code={code}"
            ))
            .header("atproto-proxy", "did:web:evil-redir.test#bsky_appview")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            502,
            "HTTP {code} redirect upstream must be rejected 502"
        );
    }
    assert_eq!(
        internal_hits.load(Ordering::SeqCst),
        0,
        "Internal SSRF target MUST receive 0 requests on upstream 301/302/307/308 redirects"
    );

    pds_handle.abort();
    redirector_handle.abort();
    internal_handle.abort();

    // 3. P1-5: In prod mode (dev_mode = false), foreign domains & root host squatting rejected on createAccount and updateHandle.
    let prod_dir = TempDir::new().unwrap();
    let mut prod_cfg = PdsConfig::for_testing(prod_dir.path(), "pds.example.com");
    prod_cfg.dev_mode = false;
    prod_cfg.public_url = "https://pds.example.com".to_owned();
    prod_cfg.available_user_domains = vec![".pds.example.com".to_owned()];
    let prod_pds = PdsService::new(prod_cfg).unwrap();

    for bad_handle in ["victim-bank.example.com", "pds.example.com"] {
        let res = prod_pds.create_account(CreateAccountInput {
            handle: Handle::parse(bad_handle).unwrap(),
            email: Some("attacker@example.invalid".to_owned()),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("Password123!".to_owned()),
            recovery_key: None,
            plc_op: None,
        });
        assert!(
            matches!(res, Err(PdsError::InvalidHandle(_))),
            "Expected InvalidHandle for {bad_handle}, got {res:?}"
        );
    }

    let ok_acct = prod_pds
        .create_account(CreateAccountInput {
            handle: Handle::parse("alice.pds.example.com").unwrap(),
            email: Some("alice@pds.example.com".to_owned()),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("Password123!".to_owned()),
            recovery_key: None,
            plc_op: None,
        })
        .expect("owned subdomain signup must succeed");
    let auth = prod_pds
        .authenticate_access_token(&ok_acct.access_jwt)
        .unwrap();
    let bad_upd = prod_pds.update_handle(&auth, Handle::parse("victim-bank.example.com").unwrap());
    assert!(matches!(bad_upd, Err(PdsError::InvalidHandle(_))));
}

#[tokio::test]
async fn t5_r2_service_auth_wildcard_takedown_and_mixed_case_nsid_blocked() {
    use atproto_core::lexicon::com_atproto::admin::{
        AdminSubject, StatusAttr, UpdateSubjectStatusInput,
    };
    use atproto_core::lexicon::com_atproto::server::{
        CreateAccountInput, CreateAppPasswordInput, CreateSessionInput,
    };
    use atproto_core::syntax::Handle;
    use atproto_pds::PdsError;
    use atproto_pds::jwt::verify_service_auth_jwt;

    let dir = TempDir::new().unwrap();
    let cfg = PdsConfig::for_testing(dir.path(), "r2sec.test");
    let pds = PdsService::new(cfg).unwrap();
    let pds_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pds_addr = pds_listener.local_addr().unwrap();
    let pds_router = pds.router();
    let pds_handle = tokio::spawn(async move {
        let _ = axum::serve(pds_listener, pds_router).await;
    });

    let created = pds
        .create_account(CreateAccountInput {
            handle: Handle::parse("alice.r2sec.test").unwrap(),
            email: Some("alice@r2sec.test".to_owned()),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("Password123!".to_owned()),
            recovery_key: None,
            plc_op: None,
        })
        .unwrap();
    let full_auth = pds.authenticate_access_token(&created.access_jwt).unwrap();

    // Create both non-privileged and privileged app passwords.
    let ap_nonpriv = pds
        .create_app_password(
            &full_auth,
            CreateAppPasswordInput {
                name: "nonpriv".to_owned(),
                privileged: Some(false),
            },
        )
        .unwrap();
    let ap_priv = pds
        .create_app_password(
            &full_auth,
            CreateAppPasswordInput {
                name: "priv".to_owned(),
                privileged: Some(true),
            },
        )
        .unwrap();
    let nonpriv_sess = pds
        .create_session(CreateSessionInput {
            identifier: "alice.r2sec.test".to_owned(),
            password: ap_nonpriv.password.unwrap(),
            auth_factor_token: None,
            allow_takendown: None,
        })
        .unwrap();
    let priv_sess = pds
        .create_session(CreateSessionInput {
            identifier: "alice.r2sec.test".to_owned(),
            password: ap_priv.password.unwrap(),
            auth_factor_token: None,
            allow_takendown: None,
        })
        .unwrap();
    let nonpriv_auth = pds.authenticate_access_token(&nonpriv_sess.access_jwt).unwrap();
    let priv_auth = pds.authenticate_access_token(&priv_sess.access_jwt).unwrap();

    // P0-NEW-1: Both non-privileged and privileged app passwords MUST be rejected on wildcard lxm=None!
    assert!(matches!(
        pds.get_service_auth(&nonpriv_auth, "did:web:ozone.test", None, None),
        Err(PdsError::Forbidden(_))
    ));
    assert!(matches!(
        pds.get_service_auth(&priv_auth, "did:web:ozone.test", None, None),
        Err(PdsError::Forbidden(_))
    ));

    // P1-NEW-3: Mixed-case NSID authority rejected across getServiceAuth and atproto-proxy.
    assert!(matches!(
        pds.get_service_auth(
            &full_auth,
            "did:web:pds.test",
            None,
            Some("Com.Atproto.Server.createAppPassword")
        ),
        Err(PdsError::InvalidRequest(_))
    ));
    assert!(matches!(
        pds.get_service_auth(
            &nonpriv_auth,
            "did:web:ozone.test",
            None,
            Some("Tools.Ozone.Team.addMember")
        ),
        Err(PdsError::Forbidden(_))
    ));
    assert!(matches!(
        pds.get_service_auth(
            &priv_auth,
            "did:web:ozone.test",
            None,
            Some("Tools.Ozone.Team.addMember")
        ),
        Err(PdsError::Forbidden(_))
    ));
    assert!(matches!(
        pds.get_service_auth(
            &nonpriv_auth,
            "did:web:chat.test",
            None,
            Some("Chat.Bsky.Convo.sendMessage")
        ),
        Err(PdsError::Forbidden(_))
    ));

    // Valid mixed-case non-protected NSID is canonicalized in the signed JWT lxm claim.
    let canonical_out = pds
        .get_service_auth(
            &nonpriv_auth,
            "did:web:appview.test",
            None,
            Some("App.Bsky.Feed.getTimeline"),
        )
        .unwrap();
    let vk = pds.get_account_verifying_key(&created.did).unwrap();
    let verified = verify_service_auth_jwt(
        &canonical_out.token,
        Some("did:web:appview.test"),
        Some("app.bsky.feed.getTimeline"),
        &vk,
    )
    .expect("mixed-case valid lxm should be signed as normalized lowercase authority");
    assert_eq!(verified.lxm.as_deref(), Some("app.bsky.feed.getTimeline"));

    // Mixed-case protected method via atproto-proxy returns 401 InvalidToken.
    let http = Client::new();
    let proxy_resp = http
        .post(format!(
            "http://{pds_addr}/xrpc/Com.Atproto.Server.createAppPassword"
        ))
        .header("atproto-proxy", "did:web:other.test#bsky_appview")
        .send()
        .await
        .unwrap();
    assert_eq!(proxy_resp.status(), 401);

    // P0-NEW-2: Deactivated account keeps checkAccountStatus/activateAccount, but blocks getServiceAuth & uploadBlob.
    pds.deactivate_account(&full_auth).unwrap();
    assert!(!pds.check_account_status(&full_auth).unwrap().activated);
    assert!(matches!(
        pds.get_service_auth(&full_auth, "did:web:appview.test", None, Some("app.bsky.feed.getTimeline")),
        Err(PdsError::RepoDeactivated(_))
    ));
    assert!(matches!(
        pds.upload_blob(&full_auth, "text/plain", b"hello"),
        Err(PdsError::RepoDeactivated(_))
    ));
    pds.activate_account(&full_auth).unwrap();
    assert!(pds.check_account_status(&full_auth).unwrap().activated);

    // P0-NEW-2: Admin takedown immediately blocks authenticate_access_token (getSession/uploadBlob/getServiceAuth).
    pds.admin_update_subject_status(UpdateSubjectStatusInput {
        subject: AdminSubject::RepoRef {
            did: created.did.clone(),
        },
        takedown: Some(StatusAttr {
            applied: true,
            reference: Some("r2-takedown".to_owned()),
        }),
        deactivated: None,
    })
    .unwrap();
    assert!(matches!(
        pds.authenticate_access_token(&created.access_jwt),
        Err(PdsError::AccountTakedown(_))
    ));
    assert!(matches!(
        pds.get_service_auth(&full_auth, "did:web:appview.test", None, Some("app.bsky.feed.getTimeline")),
        Err(PdsError::RepoTakendown(_))
    ));
    assert!(matches!(
        pds.upload_blob(&full_auth, "text/plain", b"hello"),
        Err(PdsError::RepoTakendown(_))
    ));

    pds_handle.abort();
}


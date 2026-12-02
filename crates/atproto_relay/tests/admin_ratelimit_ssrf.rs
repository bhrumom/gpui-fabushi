//! Integration tests for Admin Basic auth (`/admin/*`), sliding-window rate limits (baseline vs trusted),
//! domain bans, repo takedown/reverseTakedown, host block/unblock, `/admin/consumers/list`, and SSRF guard.

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;

use atproto_core::lexicon::com_atproto::sync::JetstreamEventKind;
use atproto_core::syntax::Did;
use atproto_relay::{
    HostRateLimits, RateLimitWindow, RelayConfig, RelayService, SlidingWindowLimiter,
    validate_outbound_url, validate_pds_host,
};

async fn spawn_relay(cfg: RelayConfig) -> (SocketAddr, RelayService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let relay = RelayService::new(cfg).expect("init relay");
    let app = relay.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, relay, handle)
}

fn basic_auth(user: &str, pass: &str) -> String {
    format!("Basic {}", BASE64_STD.encode(format!("{user}:{pass}")))
}

#[tokio::test]
async fn test_admin_endpoints_domain_bans_takedown_and_consumers_list() {
    let tmp = TempDir::new().unwrap();
    let cfg = RelayConfig::for_testing(tmp.path().join("admin.sqlite"));
    let admin_pw = cfg.admin_password.clone();
    let (addr, relay, handle) = spawn_relay(cfg).await;
    let base = format!("http://{addr}");
    let ws_base = format!("ws://{addr}");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Admin auth enforcement (missing / wrong pass / wrong user -> 401 + WWW-Authenticate)
    let no_auth = client.get(format!("{base}/admin/pds/list")).send().await.unwrap();
    assert_eq!(no_auth.status(), 401);
    assert!(no_auth.headers().contains_key("www-authenticate"));

    let bad_pw = client
        .get(format!("{base}/admin/pds/list"))
        .header("Authorization", basic_auth("admin", "wrong-pw"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pw.status(), 401);

    let bad_user = client
        .get(format!("{base}/admin/pds/list"))
        .header("Authorization", basic_auth("root", &admin_pw))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_user.status(), 401);

    let auth = basic_auth("admin", &admin_pw);

    // 2. Domain ban blocks exact and subdomain requestCrawl with 403 HostBanned
    let ban_resp = client
        .post(format!("{base}/admin/subs/banDomain"))
        .header("Authorization", &auth)
        .json(&json!({ "domain": "spam.example", "reason": "abuse" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ban_resp.status(), 200);

    let bans: Value = client
        .get(format!("{base}/admin/subs/listDomainBans"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bans["domains"].as_array().unwrap().len(), 1);
    assert_eq!(bans["domains"][0]["domain"], "spam.example");

    let crawl_banned = client
        .post(format!("{base}/xrpc/com.atproto.sync.requestCrawl"))
        .json(&json!({ "hostname": "sub.spam.example" }))
        .send()
        .await
        .unwrap();
    assert_eq!(crawl_banned.status(), 403);
    assert_eq!(crawl_banned.json::<Value>().await.unwrap()["error"], "HostBanned");

    // Unban domain via /admin/subs/unblockDomain -> crawl allowed again
    let unban = client
        .post(format!("{base}/admin/subs/unblockDomain"))
        .header("Authorization", &auth)
        .json(&json!({ "domain": "spam.example" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unban.status(), 200);

    // 3. Admin requestCrawl, list, block, unblock
    let adm_crawl = client
        .post(format!("{base}/admin/pds/requestCrawl"))
        .header("Authorization", &auth)
        .json(&json!({ "hostname": "pds1.example" }))
        .send()
        .await
        .unwrap();
    assert_eq!(adm_crawl.status(), 200);

    let block_resp: Value = client
        .post(format!("{base}/admin/pds/block"))
        .header("Authorization", &auth)
        .json(&json!({ "hostname": "pds1.example" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(block_resp["host"]["status"], "banned");
    assert!(!relay.slurper().active_upstreams().contains(&"pds1.example".to_owned()));

    // Blocked host rejects public requestCrawl
    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.sync.requestCrawl"))
            .json(&json!({ "hostname": "pds1.example" }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    let unblock_resp: Value = client
        .post(format!("{base}/admin/pds/unblock"))
        .header("Authorization", &auth)
        .json(&json!({ "hostname": "pds1.example" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unblock_resp["host"]["status"], "active");

    let pds_list: Value = client
        .get(format!("{base}/admin/pds/list"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pds_list["hosts"].as_array().unwrap().len(), 1);

    // 4. Repo takeDown & reverseTakedown emit global #account events and affect getRepo
    let target_did = Did::parse("did:plc:takedowntargetaaaaaaaaaa").unwrap();
    let mut js_rx = relay.subscribe_jetstream();
    let td: Value = client
        .post(format!("{base}/admin/repo/takeDown"))
        .header("Authorization", &auth)
        .json(&json!({ "did": target_did.as_str() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(td["repo"]["active"], false);
    assert_eq!(td["repo"]["status"], "takendown");

    let evt_td = js_rx.try_recv().unwrap();
    assert_eq!(evt_td.kind, JetstreamEventKind::Account);
    assert!(!evt_td.account.as_ref().unwrap().active);

    let get_repo_td = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getRepo?did={}",
            target_did
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(get_repo_td.status(), 400);
    assert_eq!(get_repo_td.json::<Value>().await.unwrap()["error"], "RepoTakendown");

    let rev_td: Value = client
        .post(format!("{base}/admin/repo/reverseTakedown"))
        .header("Authorization", &auth)
        .json(&json!({ "did": target_did.as_str() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_td["repo"]["active"], true);
    let evt_rev = js_rx.try_recv().unwrap();
    assert!(evt_rev.account.as_ref().unwrap().active);

    let get_repo_ok = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getRepo?did={}",
            target_did
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(get_repo_ok.status(), 302);

    // 5. /admin/consumers/list tracks live firehose + Jetstream consumers accurately
    let (ws_fh, _) = connect_async(format!("{ws_base}/xrpc/com.atproto.sync.subscribeRepos"))
        .await
        .unwrap();
    let (ws_js, _) = connect_async(format!("{ws_base}/subscribe")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let consumers: Value = client
        .get(format!("{base}/admin/consumers/list"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(consumers["consumers"].as_array().unwrap().len(), 2);

    drop(ws_fh);
    drop(ws_js);
    relay.shutdown();
    handle.abort();
}

#[test]
fn test_sliding_window_rate_limiter_ssrf_and_config_env() {
    let limiter = SlidingWindowLimiter::new();
    let baseline = HostRateLimits::baseline();
    let trusted = HostRateLimits::trusted();
    assert_eq!((baseline.per_sec, baseline.per_hour, baseline.per_day), (50, 2_500, 20_000));
    assert_eq!((trusted.per_sec, trusted.per_hour, trusted.per_day), (5_000, 50_000_000, 500_000_000));

    // Per-second limit (50/s)
    for _ in 0..50 {
        assert!(limiter.check_and_record_at("pds.a", baseline, 10_000).is_ok());
    }
    assert_eq!(
        limiter.check_and_record_at("pds.a", baseline, 10_500),
        Err(RateLimitWindow::PerSecond)
    );
    // After 1 second slides past, allowed again
    assert!(limiter.check_and_record_at("pds.a", baseline, 11_001).is_ok());

    // Per-hour & per-day enforcement with small custom window
    let tight = HostRateLimits {
        per_sec: 100,
        per_hour: 5,
        per_day: 7,
    };
    for i in 0..5 {
        assert!(limiter.check_and_record_at("pds.b", tight, 1_000_000 + i * 2_000).is_ok());
    }
    assert_eq!(
        limiter.check_and_record_at("pds.b", tight, 1_020_000),
        Err(RateLimitWindow::PerHour)
    );
    // Advance > 1 hour (3,600,000 ms): hour resets, day counter still has 5
    assert!(limiter.check_and_record_at("pds.b", tight, 4_700_000).is_ok());
    assert!(limiter.check_and_record_at("pds.b", tight, 4_702_000).is_ok());
    assert_eq!(
        limiter.check_and_record_at("pds.b", tight, 4_704_000),
        Err(RateLimitWindow::PerDay)
    );
    // Trusted host easily sustains > 50/s
    for _ in 0..200 {
        assert!(limiter.check_and_record_at("pds.trusted", trusted, 50_000).is_ok());
    }

    // Production SSRF guard (`dev_mode = false`)
    for blocked in [
        "127.0.0.1",
        "10.0.0.1",
        "192.168.1.5",
        "169.254.169.254",
        "[::1]",
        "[fc00::1]",
        "localhost",
        "evil.local",
        "secret.internal",
    ] {
        assert!(
            validate_pds_host(blocked, false).is_err(),
            "SSRF guard MUST reject host '{blocked}' in production"
        );
    }
    assert_eq!(validate_pds_host("PDS.Example.COM", false).unwrap(), "pds.example.com");
    assert!(validate_outbound_url("http://pds.example.com", false).is_err());
    assert!(validate_outbound_url("ws://pds.example.com", false).is_err());
    assert!(validate_outbound_url("https://127.0.0.1/x", false).is_err());
    assert!(validate_outbound_url("https://pds.example.com/x", false).is_ok());
    assert!(validate_outbound_url("wss://pds.example.com/x", false).is_ok());

    // RelayConfig::from_lookup
    let cfg = RelayConfig::from_lookup(|k| match k {
        "RELAY_HOSTNAME" => Some("relay.example.com".to_owned()),
        "RELAY_PORT" => Some("2471".to_owned()),
        "RELAY_ADMIN_PASSWORD" => Some("pw123".to_owned()),
        _ => None,
    })
    .unwrap();
    assert_eq!(cfg.hostname, "relay.example.com");
    assert_eq!(cfg.port, 2471);
    assert!(!cfg.dev_mode);
}

#[tokio::test]
async fn t5_p1_8_crawl_rate_limit_and_p2_4_zstd_16mib_decompression_cap() {
    use atproto_relay::error::RelayError;
    use atproto_relay::jetstream::{
        MAX_JETSTREAM_DECOMPRESSED_BYTES, compress_jetstream_payload, decompress_jetstream_payload,
    };

    // P2-4: 17 MiB zero-filled zstd bomb MUST be rejected cleanly by the 16 MiB bound.
    let bomb_raw = vec![0u8; MAX_JETSTREAM_DECOMPRESSED_BYTES + 1024 * 1024];
    let bomb_compressed = compress_jetstream_payload(&bomb_raw, None).unwrap();
    assert!(
        bomb_compressed.len() < 16 * 1024,
        "zstd bomb should compress to a tiny frame"
    );
    let res = decompress_jetstream_payload(&bomb_compressed, None);
    assert!(
        matches!(res, Err(RelayError::InvalidRequest(_))),
        "Expected 16 MiB cap InvalidRequest on zstd bomb, got {res:?}"
    );

    // Valid small payload round-trips cleanly.
    let ok_payload = br#"{"did":"did:plc:abc","time_us":1,"kind":"commit"}"#;
    let ok_comp = compress_jetstream_payload(ok_payload, None).unwrap();
    assert_eq!(
        decompress_jetstream_payload(&ok_comp, None).unwrap(),
        ok_payload
    );

    // P1-8: Burst of unauthenticated requestCrawl calls hits RateLimitExceeded.
    let dir = TempDir::new().unwrap();
    let cfg = RelayConfig::for_testing(dir.path().join("relay_burst.sqlite"));
    let relay = RelayService::new(cfg).unwrap();
    let mut saw_rate_limited = false;
    for i in 0..12 {
        match relay.request_crawl(&format!("burst-{i}.invalid.test")) {
            Ok(_) => {}
            Err(RelayError::RateLimitExceeded(_)) => {
                saw_rate_limited = true;
                break;
            }
            Err(other) => panic!("unexpected error on request_crawl: {other}"),
        }
    }
    assert!(
        saw_rate_limited,
        "Expected RelayError::RateLimitExceeded during requestCrawl host burst"
    );
    relay.shutdown();

    // P2-NEW-2: In prod mode (dev_mode = false), NXDOMAIN burst MUST hit RateLimitExceeded BEFORE DNS!
    let mut prod_cfg = RelayConfig::for_testing(dir.path().join("relay_prod_burst.sqlite"));
    prod_cfg.dev_mode = false;
    let prod_relay = RelayService::new(prod_cfg).unwrap();
    let mut saw_prod_rate_limit = false;
    for i in 0..12 {
        match prod_relay
            .request_crawl_public(&format!("nxdomain-flood-{i}.nonexistent.invalid"))
            .await
        {
            Err(RelayError::RateLimitExceeded(_)) => {
                saw_prod_rate_limit = true;
                break;
            }
            Err(_) => {}
            Ok(_) => panic!("NXDOMAIN host should never succeed in prod mode"),
        }
    }
    assert!(
        saw_prod_rate_limit,
        "Expected RateLimitExceeded before DNS lookup during prod NXDOMAIN requestCrawl flood"
    );
    prod_relay.shutdown();
}


//! Shared integration test harness for `bsky_appview`.

use std::net::SocketAddr;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use chrono::Utc;
use hmac::{Hmac, Mac};
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use sha2::Sha256;
use tokio::net::TcpListener;

use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::lexicon::com_atproto::sync::{
    JetstreamAccount, JetstreamCommit, JetstreamEvent, JetstreamEventKind, JetstreamIdentity,
};
use atproto_core::syntax::{Datetime, Did, Handle, Nsid, RecordKey, Tid, TidGenerator};
use atproto_pds::jwt::issue_service_auth_jwt;
use bsky_appview::{AppViewConfig, AppViewService};

type HmacSha256 = Hmac<Sha256>;

/// Spawns an `axum::Router` on an ephemeral `127.0.0.1:0` port and returns its base URL.
pub async fn spawn_router(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (base_url, handle)
}

/// Boots a real `AppViewService` bound to an ephemeral TCP port with its own public `service_url`.
pub async fn spawn_appview(
    dir: &std::path::Path,
    service_did: &str,
    jwt_secret: Option<Vec<u8>>,
) -> (AppViewService, String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");
    let mut cfg = AppViewConfig::for_testing(dir, service_did, &base_url).expect("cfg");
    cfg.jwt_secret = jwt_secret;
    let svc = AppViewService::new(cfg).expect("new appview");
    let router = svc.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (svc, base_url, handle)
}

pub struct TestActor {
    pub did: Did,
    pub handle: Handle,
    pub key: SigningKey,
}

impl TestActor {
    pub fn new(did_str: &str, handle_str: &str) -> Self {
        Self {
            did: Did::parse(did_str).expect("did"),
            handle: Handle::parse(handle_str).expect("handle"),
            key: SigningKey::generate(KeyCurve::K256).expect("key"),
        }
    }

    pub fn service_jwt(&self, aud: &str, lxm: Option<&str>) -> String {
        let exp = Utc::now().timestamp() + 120;
        issue_service_auth_jwt(&self.did, aud, lxm, Some(exp), &self.key).expect("service jwt")
    }

    pub fn hs256_jwt(&self, secret: &[u8]) -> String {
        let header = B64_URL.encode(br#"{"alg":"HS256","typ":"at+jwt"}"#);
        let exp = Utc::now().timestamp() + 300;
        let claims = B64_URL.encode(
            serde_json::json!({
                "sub": self.did.as_str(),
                "exp": exp,
                "scope": "com.atproto.access"
            })
            .to_string(),
        );
        let signing_input = format!("{header}.{claims}");
        let mut mac = HmacSha256::new_from_slice(secret).expect("hmac");
        mac.update(signing_input.as_bytes());
        let sig = B64_URL.encode(mac.finalize().into_bytes());
        format!("{signing_input}.{sig}")
    }
}

pub fn register_actor(svc: &AppViewService, actor: &TestActor) {
    svc.register_verifying_key(actor.did.clone(), actor.key.verifying_key());
    let ev = JetstreamEvent {
        did: actor.did.clone(),
        time_us: Utc::now().timestamp_micros(),
        kind: JetstreamEventKind::Identity,
        commit: None,
        identity: Some(JetstreamIdentity {
            did: actor.did.clone(),
            handle: Some(actor.handle.clone()),
            seq: 1,
            time: Datetime::now(),
        }),
        account: None,
    };
    svc.ingest_jetstream_event(&ev).expect("ingest identity");
}

pub fn ingest_commit(
    svc: &AppViewService,
    tid_gen: &TidGenerator,
    did: &Did,
    collection: &str,
    rkey: &str,
    record: serde_json::Value,
) -> (String, CidV1, Tid) {
    let rev = tid_gen.next_tid();
    let bytes = serde_json::to_vec(&record).expect("json");
    let cid = CidV1::cid_for_raw(&bytes);
    let ev = JetstreamEvent {
        did: did.clone(),
        time_us: Utc::now().timestamp_micros(),
        kind: JetstreamEventKind::Commit,
        commit: Some(JetstreamCommit {
            rev: rev.clone(),
            operation: "create".to_owned(),
            collection: Nsid::parse(collection).expect("nsid"),
            rkey: RecordKey::parse(rkey).expect("rkey"),
            record: Some(record),
            cid: Some(cid.clone()),
        }),
        identity: None,
        account: None,
    };
    svc.ingest_jetstream_event(&ev).expect("ingest commit");
    (format!("at://{did}/{collection}/{rkey}"), cid, rev)
}

pub fn ingest_delete(
    svc: &AppViewService,
    tid_gen: &TidGenerator,
    did: &Did,
    collection: &str,
    rkey: &str,
) -> Tid {
    let rev = tid_gen.next_tid();
    let ev = JetstreamEvent {
        did: did.clone(),
        time_us: Utc::now().timestamp_micros(),
        kind: JetstreamEventKind::Commit,
        commit: Some(JetstreamCommit {
            rev: rev.clone(),
            operation: "delete".to_owned(),
            collection: Nsid::parse(collection).expect("nsid"),
            rkey: RecordKey::parse(rkey).expect("rkey"),
            record: None,
            cid: None,
        }),
        identity: None,
        account: None,
    };
    svc.ingest_jetstream_event(&ev).expect("ingest delete");
    rev
}

pub fn ingest_account(svc: &AppViewService, did: &Did, active: bool) {
    let ev = JetstreamEvent {
        did: did.clone(),
        time_us: Utc::now().timestamp_micros(),
        kind: JetstreamEventKind::Account,
        commit: None,
        identity: None,
        account: Some(JetstreamAccount {
            active,
            did: did.clone(),
            seq: 2,
            time: Datetime::now(),
            status: None,
        }),
    };
    svc.ingest_jetstream_event(&ev).expect("ingest account");
}

/// Builds a genuine transparent RGBA8 PNG of `(width, height)`.
pub fn make_rgba8_png(width: u32, height: u32) -> Vec<u8> {
    let mut raw = vec![0u8; (width * height * 4) as usize];
    for px in raw.chunks_exact_mut(4) {
        px[0] = 30;
        px[1] = 144;
        px[2] = 255;
        px[3] = if width == 1 && height == 1 { 0 } else { 200 };
    }
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&raw, width, height, image::ExtendedColorType::Rgba8)
        .expect("png encode");
    out
}

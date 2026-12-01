//! Integration tests for BSKY-F06: accounts, HS256 JWT domain separation, single-use refresh
//! rotation, scoped app passwords, ES256K service auth, invites, moderation reports, and admin APIs.

use std::net::SocketAddr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::Utc;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use atproto_core::crypto::VerifyingKey;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::{PdsConfig, PdsService, verify_service_auth_jwt};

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

fn basic_admin_header(password: &str) -> String {
    format!("Basic {}", BASE64_STD.encode(format!("admin:{password}")))
}

#[tokio::test]
async fn test_auth_sessions_app_passwords_service_auth_and_lifecycle() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = PdsConfig::for_testing(tmp.path(), "pds.test");
    let (base, _pds, server_handle) = spawn_pds(cfg).await;
    let client = Client::new();

    // 1. describeServer
    let desc: Value = client
        .get(format!("{base}/xrpc/com.atproto.server.describeServer"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desc["did"], "did:web:pds.test");
    assert_eq!(desc["inviteCodeRequired"], false);
    assert_eq!(desc["availableUserDomains"][0], ".pds.test");

    // 2. createAccount
    let created_resp = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({
            "handle": "Alice.pds.test",
            "email": "alice@pds.test",
            "password": "super-secret-password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created_resp.status(), 200);
    let created: Value = created_resp.json().await.unwrap();
    let did_str = created["did"].as_str().unwrap().to_owned();
    let did = Did::parse(&did_str).unwrap();
    assert!(did.is_valid_plc(), "expected valid did:plc, got {did}");
    assert_eq!(created["handle"], "alice.pds.test");
    let access_jwt = created["accessJwt"].as_str().unwrap().to_owned();
    let refresh_jwt = created["refreshJwt"].as_str().unwrap().to_owned();
    let did_doc: DidDocument = serde_json::from_value(created["didDoc"].clone()).unwrap();
    let atproto_vm = did_doc.atproto_signing_key().expect("#atproto key");
    let verifying_key = VerifyingKey::from_verification_method(atproto_vm).unwrap();

    // Duplicate handle rejected with 400 HandleNotAvailable
    let dup = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({
            "handle": "alice.pds.test",
            "password": "another-password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 400);
    let dup_body: Value = dup.json().await.unwrap();
    assert_eq!(dup_body["error"], "HandleNotAvailable");

    // 3. Strict JWT domain separation: refresh rejected on getSession, access rejected on refreshSession
    let bad_get = client
        .get(format!("{base}/xrpc/com.atproto.server.getSession"))
        .bearer_auth(&refresh_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_get.status(), 401);

    let bad_refresh = client
        .post(format!("{base}/xrpc/com.atproto.server.refreshSession"))
        .bearer_auth(&access_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_refresh.status(), 401);

    // Valid getSession
    let sess: Value = client
        .get(format!("{base}/xrpc/com.atproto.server.getSession"))
        .bearer_auth(&access_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sess["did"], did_str);
    assert_eq!(sess["email"], "alice@pds.test");

    // 4. Single-use refreshSession rotation & replay rejection
    let refreshed_resp = client
        .post(format!("{base}/xrpc/com.atproto.server.refreshSession"))
        .bearer_auth(&refresh_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(refreshed_resp.status(), 200);
    let refreshed: Value = refreshed_resp.json().await.unwrap();
    let new_access = refreshed["accessJwt"].as_str().unwrap().to_owned();
    let new_refresh = refreshed["refreshJwt"].as_str().unwrap().to_owned();
    assert_ne!(new_refresh, refresh_jwt);

    let replay = client
        .post(format!("{base}/xrpc/com.atproto.server.refreshSession"))
        .bearer_auth(&refresh_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 401);
    let replay_body: Value = replay.json().await.unwrap();
    assert_eq!(replay_body["error"], "ExpiredToken");

    // 5. deleteSession revokes refresh token
    let del_sess = client
        .post(format!("{base}/xrpc/com.atproto.server.deleteSession"))
        .bearer_auth(&new_refresh)
        .send()
        .await
        .unwrap();
    assert_eq!(del_sess.status(), 200);
    let after_del = client
        .post(format!("{base}/xrpc/com.atproto.server.refreshSession"))
        .bearer_auth(&new_refresh)
        .send()
        .await
        .unwrap();
    assert_eq!(after_del.status(), 401);

    // 6. createSession by email
    let login: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createSession"))
        .json(&json!({
            "identifier": "alice@pds.test",
            "password": "super-secret-password"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let main_access = login["accessJwt"].as_str().unwrap().to_owned();
    assert_eq!(login["did"], did_str);

    // 7. App Passwords (standard vs privileged)
    let ap_std: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAppPassword"))
        .bearer_auth(&main_access)
        .json(&json!({ "name": "mobile", "privileged": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let std_secret = ap_std["password"].as_str().unwrap().to_owned();
    assert_eq!(std_secret.len(), 19, "expected xxxx-xxxx-xxxx-xxxx format");
    assert_eq!(std_secret.matches('-').count(), 3);
    assert_eq!(ap_std["privileged"], false);

    let ap_priv: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAppPassword"))
        .bearer_auth(&main_access)
        .json(&json!({ "name": "dm-client", "privileged": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let priv_secret = ap_priv["password"].as_str().unwrap().to_owned();
    assert_eq!(ap_priv["privileged"], true);

    // listAppPasswords omits secrets
    let ap_list: Value = client
        .get(format!("{base}/xrpc/com.atproto.server.listAppPasswords"))
        .bearer_auth(&main_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ap_list["passwords"].as_array().unwrap().len(), 2);
    assert!(ap_list["passwords"][0].get("password").is_none());

    // Login with standard app password -> restricted from privileged methods
    let std_sess: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createSession"))
        .json(&json!({ "identifier": "alice.pds.test", "password": std_secret }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let std_access = std_sess["accessJwt"].as_str().unwrap().to_owned();

    let forbidden_create = client
        .post(format!("{base}/xrpc/com.atproto.server.createAppPassword"))
        .bearer_auth(&std_access)
        .json(&json!({ "name": "nested" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_create.status(), 403);

    let forbidden_chat_lxm = client
        .get(format!(
            "{base}/xrpc/com.atproto.server.getServiceAuth?aud=did:web:chat.test&lxm=chat.bsky.convo.listConvos"
        ))
        .bearer_auth(&std_access)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_chat_lxm.status(), 403);

    // Login with privileged app password -> allowed for chat.bsky.* service auth
    let priv_sess: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createSession"))
        .json(&json!({ "identifier": "alice.pds.test", "password": priv_secret }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let priv_access = priv_sess["accessJwt"].as_str().unwrap().to_owned();
    let ok_chat_lxm = client
        .get(format!(
            "{base}/xrpc/com.atproto.server.getServiceAuth?aud=did:web:chat.test&lxm=chat.bsky.convo.listConvos"
        ))
        .bearer_auth(&priv_access)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_chat_lxm.status(), 200);

    // Revoke standard app password -> existing session immediately rejected
    let rev = client
        .post(format!("{base}/xrpc/com.atproto.server.revokeAppPassword"))
        .bearer_auth(&main_access)
        .json(&json!({ "name": "mobile" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), 200);
    let revoked_call = client
        .get(format!("{base}/xrpc/com.atproto.server.getSession"))
        .bearer_auth(&std_access)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_call.status(), 401);

    // 8. getServiceAuth ES256K signature verification + BadExpiration checks
    let now = Utc::now().timestamp();
    let svc_ok: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.server.getServiceAuth?aud=did:web:appview.test&lxm=app.bsky.feed.getTimeline&exp={}",
            now + 600
        ))
        .bearer_auth(&main_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let svc_token = svc_ok["token"].as_str().unwrap();
    let verified_claims = verify_service_auth_jwt(
        svc_token,
        Some("did:web:appview.test"),
        Some("app.bsky.feed.getTimeline"),
        &verifying_key,
    )
    .expect("valid ES256K service auth JWT");
    assert_eq!(verified_claims.iss, did_str);

    // exp > now + 3600 with lxm -> 400 BadExpiration
    let bad_exp1 = client
        .get(format!(
            "{base}/xrpc/com.atproto.server.getServiceAuth?aud=did:web:appview.test&lxm=app.bsky.feed.getTimeline&exp={}",
            now + 7200
        ))
        .bearer_auth(&main_access)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_exp1.status(), 400);
    assert_eq!(bad_exp1.json::<Value>().await.unwrap()["error"], "BadExpiration");

    // exp > now + 60 without lxm -> 400 BadExpiration
    let bad_exp2 = client
        .get(format!(
            "{base}/xrpc/com.atproto.server.getServiceAuth?aud=did:web:appview.test&exp={}",
            now + 120
        ))
        .bearer_auth(&main_access)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_exp2.status(), 400);
    assert_eq!(bad_exp2.json::<Value>().await.unwrap()["error"], "BadExpiration");

    // 9. checkAccountStatus, deactivateAccount, activateAccount, reserveSigningKey, createReport, deleteAccount
    let status_out: Value = client
        .get(format!("{base}/xrpc/com.atproto.server.checkAccountStatus"))
        .bearer_auth(&main_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_out["activated"], true);
    assert_eq!(status_out["validDid"], true);

    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.server.deactivateAccount"))
            .bearer_auth(&main_access)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let repo_status: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getRepoStatus?did={did_str}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repo_status["active"], false);
    assert_eq!(repo_status["status"], "deactivated");

    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.server.activateAccount"))
            .bearer_auth(&main_access)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let reserved: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.reserveSigningKey"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let did_key = reserved["signingKey"].as_str().unwrap();
    assert!(did_key.starts_with("did:key:z"));
    VerifyingKey::from_did_key(did_key).expect("valid did:key");

    let report: Value = client
        .post(format!("{base}/xrpc/com.atproto.moderation.createReport"))
        .bearer_auth(&main_access)
        .json(&json!({
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": "test report",
            "subject": {
                "$type": "com.atproto.admin.defs#repoRef",
                "did": did_str
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(report["id"].as_i64().unwrap() >= 1);
    assert_eq!(report["reportedBy"], did_str);

    // deleteAccount rejects wrong password, succeeds with right password
    let bad_del = client
        .post(format!("{base}/xrpc/com.atproto.server.deleteAccount"))
        .json(&json!({ "did": did_str, "password": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_del.status(), 401);

    let ok_del = client
        .post(format!("{base}/xrpc/com.atproto.server.deleteAccount"))
        .json(&json!({ "did": did_str, "password": "super-secret-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_del.status(), 200);

    let post_del_sess = client
        .get(format!("{base}/xrpc/com.atproto.server.getSession"))
        .bearer_auth(&new_access)
        .send()
        .await
        .unwrap();
    assert_eq!(post_del_sess.status(), 401);

    server_handle.abort();
}

#[tokio::test]
async fn test_invites_and_admin_endpoints() {
    let tmp = TempDir::new().expect("tempdir");
    let mut cfg = PdsConfig::for_testing(tmp.path(), "invite.test");
    cfg.invite_required = true;
    let admin_pw = cfg.admin_password.clone();
    let (base, _pds, server_handle) = spawn_pds(cfg).await;
    let client = Client::new();
    let admin_auth = basic_admin_header(&admin_pw);

    // Without invite code -> 400 InvalidInviteCode
    let no_inv = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "bob.invite.test", "password": "pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_inv.status(), 400);
    assert_eq!(no_inv.json::<Value>().await.unwrap()["error"], "InvalidInviteCode");

    // createInviteCode without admin auth -> 401
    let unauth_inv = client
        .post(format!("{base}/xrpc/com.atproto.server.createInviteCode"))
        .json(&json!({ "useCount": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_inv.status(), 401);

    // Admin creates 1-use invite code
    let inv_out: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createInviteCode"))
        .header("authorization", &admin_auth)
        .json(&json!({ "useCount": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code = inv_out["code"].as_str().unwrap().to_owned();

    // Create account with valid invite code
    let bob: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({
            "handle": "bob.invite.test",
            "password": "bob-password",
            "inviteCode": code
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_did = bob["did"].as_str().unwrap().to_owned();
    let bob_access = bob["accessJwt"].as_str().unwrap().to_owned();

    // Reusing exhausted 1-use invite fails
    let reuse = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({
            "handle": "carol.invite.test",
            "password": "pw",
            "inviteCode": code
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reuse.status(), 400);

    // Admin creates batch invite codes assigned to Bob
    let batch: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createInviteCodes"))
        .header("authorization", &admin_auth)
        .json(&json!({ "codeCount": 2, "useCount": 1, "forAccounts": [bob_did] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(batch["codes"][0]["codes"].as_array().unwrap().len(), 2);

    // Bob reads his invite codes
    let bob_codes: Value = client
        .get(format!("{base}/xrpc/com.atproto.server.getAccountInviteCodes"))
        .bearer_auth(&bob_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_codes["codes"].as_array().unwrap().len(), 2);

    // Admin getAccountInfo
    let info: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.admin.getAccountInfo?did={bob_did}"
        ))
        .header("authorization", &admin_auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["did"], bob_did);
    assert_eq!(info["invitedBy"]["code"], code);

    // Admin takedown -> normal login fails with AccountTakedown; allowTakendown succeeds
    let td = client
        .post(format!("{base}/xrpc/com.atproto.admin.updateSubjectStatus"))
        .header("authorization", &admin_auth)
        .json(&json!({
            "subject": { "$type": "com.atproto.admin.defs#repoRef", "did": bob_did },
            "takedown": { "applied": true, "ref": "mod-case-1" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(td.status(), 200);

    let blocked_login = client
        .post(format!("{base}/xrpc/com.atproto.server.createSession"))
        .json(&json!({ "identifier": "bob.invite.test", "password": "bob-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_login.status(), 400);
    assert_eq!(
        blocked_login.json::<Value>().await.unwrap()["error"],
        "AccountTakedown"
    );

    let allowed_login = client
        .post(format!("{base}/xrpc/com.atproto.server.createSession"))
        .json(&json!({
            "identifier": "bob.invite.test",
            "password": "bob-password",
            "allowTakendown": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_login.status(), 200);

    // Reverse takedown & disableAccountInvites & admin.deleteAccount
    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.admin.updateSubjectStatus"))
            .header("authorization", &admin_auth)
            .json(&json!({
                "subject": { "$type": "com.atproto.admin.defs#repoRef", "did": bob_did },
                "takedown": { "applied": false }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.admin.disableAccountInvites"))
            .header("authorization", &admin_auth)
            .json(&json!({ "account": bob_did }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.admin.deleteAccount"))
            .header("authorization", &admin_auth)
            .json(&json!({ "did": bob_did }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    server_handle.abort();
}

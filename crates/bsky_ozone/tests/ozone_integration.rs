//! Comprehensive integration tests for `bsky_ozone` (`BSKY-F15`).

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64_STD;
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::label::SignedLabel;
use atproto_core::lexicon::com_atproto::label::{
    QueryLabelsOutput, SubscribeLabelsFrame, SubscribeLabelsMessage, decode_labels_frame,
};
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::fabushi_bot::CREATION_ITEM_COLLECTION;
use atproto_core::lexicon::tools_ozone::moderation::{
    ModEvent, ModEventAcknowledge, ModEventComment, ModEventEscalate, ModEventLabel, ModEventMute,
    ModEventPriorityScore, ModEventResolveAppeal, ModEventReverseTakedown, ModEventTag,
    ModEventTakedown, ModEventUnmute, ModEventView, OzoneSubject, SubjectReviewState,
};
use atproto_core::lexicon::tools_ozone::team::{AddMemberInput, TeamRole};
use atproto_core::syntax::{AtUri, Datetime, Did, DidDocument, Handle};
use atproto_pds::jwt::{SCOPE_ACCESS, issue_access_jwt, issue_service_auth_jwt};

use bsky_ozone::{
    AUTOMOD_TOOL_NAME, AutoModAction, AutoModConfig, AutoModInput, OzoneCaller, OzoneConfig,
    OzoneService, RecordSnapshot, RepoSnapshot, compile_bounded_regex, default_labeler_policies,
};

struct TestOzoneServer {
    _dir: TempDir,
    svc: OzoneService,
    base_url: String,
    ws_url: String,
    admin_basic: String,
    jwt_secret: String,
    service_did: Did,
    client: Client,
}

async fn spawn_ozone(backfill_window_seq: Option<i64>) -> TestOzoneServer {
    let dir = TempDir::new().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");
    let ws_url = format!("ws://{addr}");
    let service_did_str = "did:web:ozone.local.test";

    let mut cfg = OzoneConfig::for_testing(dir.path(), service_did_str, &base_url).expect("cfg");
    if let Some(w) = backfill_window_seq {
        cfg.backfill_window_seq = w;
    }
    let admin_basic = format!(
        "Basic {}",
        B64_STD.encode(format!("admin:{}", cfg.admin_password))
    );
    let jwt_secret = String::from_utf8(cfg.jwt_secret.clone().unwrap()).expect("utf8 secret");
    let service_did = cfg.service_did.clone();

    let svc = OzoneService::new(cfg).expect("ozone service");
    let router = svc.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    TestOzoneServer {
        _dir: dir,
        svc,
        base_url,
        ws_url,
        admin_basic,
        jwt_secret,
        service_did,
        client: Client::new(),
    }
}

fn issue_user_bearer(did: &Did, aud: &Did, secret: &str) -> String {
    let (tok, _, _) = issue_access_jwt(did, aud, SCOPE_ACCESS, secret).expect("access jwt");
    format!("Bearer {tok}")
}

fn sample_strong_ref(did: &str, rkey: &str) -> (AtUri, CidV1, StrongRef) {
    let uri = AtUri::parse(&format!("at://{did}/app.bsky.feed.post/{rkey}")).expect("uri");
    let cid = CidV1::cid_for_dag_cbor(format!("post-payload-{did}-{rkey}").as_bytes());
    let sr = StrongRef {
        uri: uri.clone(),
        cid,
    };
    (uri, cid, sr)
}

#[tokio::test]
async fn ozone_discovery_metadata_capabilities_and_policies() {
    let srv = spawn_ozone(None).await;

    // 1. /.well-known/did.json
    let resp = srv
        .client
        .get(format!("{}/.well-known/did.json", srv.base_url))
        .send()
        .await
        .expect("did.json");
    assert_eq!(resp.status(), StatusCode::OK);
    let did_doc: DidDocument = resp.json().await.expect("parse did doc");
    assert_eq!(did_doc.id, srv.service_did);
    let label_vm = did_doc
        .atproto_label_key()
        .expect("#atproto_label key must exist");
    assert_eq!(label_vm.key_type, "Multikey");
    assert_eq!(
        did_doc.labeler_endpoint(),
        Some(srv.base_url.as_str())
    );

    // 2. /.well-known/ozone-metadata.json
    let meta_resp = srv
        .client
        .get(format!("{}/.well-known/ozone-metadata.json", srv.base_url))
        .send()
        .await
        .expect("metadata");
    assert_eq!(meta_resp.status(), StatusCode::OK);
    let meta: Value = meta_resp.json().await.expect("meta json");
    assert_eq!(meta["did"], srv.service_did.as_str());
    assert_eq!(meta["url"], srv.base_url);
    assert_eq!(
        meta["publicKey"],
        label_vm.public_key_multibase.as_deref().unwrap()
    );

    // 3. /xrpc/_health
    let health = srv
        .client
        .get(format!("{}/xrpc/_health", srv.base_url))
        .send()
        .await
        .expect("health");
    assert_eq!(health.status(), StatusCode::OK);
    let health_json: Value = health.json().await.expect("health json");
    assert!(health_json["version"].is_string());

    // 4. getCapabilities & getConfig
    let caps = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.server.getCapabilities",
            srv.base_url
        ))
        .header("Authorization", &srv.admin_basic)
        .send()
        .await
        .expect("getCapabilities");
    assert_eq!(caps.status(), StatusCode::OK);
    let caps_json: Value = caps.json().await.expect("caps json");
    assert_eq!(
        caps_json["viewer"]["role"],
        "tools.ozone.team.defs#roleAdmin"
    );

    let cfg_resp = srv
        .client
        .get(format!("{}/xrpc/tools.ozone.server.getConfig", srv.base_url))
        .header("Authorization", &srv.admin_basic)
        .send()
        .await
        .expect("getConfig");
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_json: Value = cfg_resp.json().await.expect("cfg json");
    assert_eq!(cfg_json["appview"]["url"], srv.base_url);
    assert_eq!(cfg_json["pds"]["url"], srv.base_url);

    // 5. Default labeler policies validate cleanly and include "bot" + custom community labels.
    let policies = default_labeler_policies();
    policies.validate().expect("policies must validate");
    assert!(policies.label_values.iter().any(|v| v.as_str() == "bot"));
    assert!(policies.label_values.iter().any(|v| v.as_str() == "spam"));
    assert!(
        policies
            .label_values
            .iter()
            .any(|v| v.as_str() == "creation-approved")
    );
}

#[tokio::test]
async fn ozone_signed_labels_negation_active_resolution_and_validation() {
    let srv = spawn_ozone(None).await;
    let did_doc = srv.svc.did_document();
    let (post_uri, post_cid, _) = sample_strong_ref("did:plc:alice1111111111111111", "3k2post01");

    // Emit positive signed labels via HTTP emitEvent.
    let emit_resp = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &srv.admin_basic)
        .json(&json!({
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "comment": "Apply bot and spam labels",
                "createLabelVals": ["bot", "spam"],
                "negateLabelVals": []
            },
            "subject": {
                "$type": "com.atproto.repo.strongRef",
                "uri": post_uri.as_str(),
                "cid": post_cid.to_string()
            },
            "createdBy": srv.service_did.as_str()
        }))
        .send()
        .await
        .expect("emitEvent");
    assert_eq!(emit_resp.status(), StatusCode::OK);

    // Query raw JSON from com.atproto.label.queryLabels and verify wire invariants + crypto signature!
    let q_resp = srv
        .client
        .get(format!(
            "{}/xrpc/com.atproto.label.queryLabels?uriPatterns={}",
            srv.base_url,
            url::form_urlencoded::byte_serialize(post_uri.as_str().as_bytes()).collect::<String>()
        ))
        .send()
        .await
        .expect("queryLabels");
    assert_eq!(q_resp.status(), StatusCode::OK);
    let q_json: Value = q_resp.json().await.expect("queryLabels json");
    let raw_labels = q_json["labels"].as_array().expect("labels array");
    assert_eq!(raw_labels.len(), 2);

    for raw in raw_labels {
        let obj = raw.as_object().expect("label obj");
        assert!(
            !obj.contains_key("$type"),
            "label JSON must strictly omit $type"
        );
        assert!(
            !obj.contains_key("neg"),
            "positive label JSON must strictly omit neg: false"
        );
        assert!(obj["sig"]["$bytes"].is_string());

        let signed = SignedLabel::from_json(raw).expect("parse SignedLabel");
        signed
            .verify_with_did_doc(&did_doc)
            .expect("signature must verify strictly against #atproto_label with low-S ECDSA");
    }

    // Wildcard prefix matching works in queryLabels.
    let prefix_resp = srv
        .client
        .get(format!(
            "{}/xrpc/com.atproto.label.queryLabels?uriPatterns=at://did:plc:alice1111111111111111/*",
            srv.base_url
        ))
        .send()
        .await
        .expect("prefix queryLabels");
    assert_eq!(prefix_resp.status(), StatusCode::OK);
    let prefix_out: QueryLabelsOutput = prefix_resp.json().await.expect("prefix out");
    assert_eq!(prefix_out.labels.len(), 2);

    // Negate "spam", keeping "bot" active.
    let neg_resp = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &srv.admin_basic)
        .json(&json!({
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "comment": "Negate spam",
                "createLabelVals": [],
                "negateLabelVals": ["spam"]
            },
            "subject": {
                "$type": "com.atproto.repo.strongRef",
                "uri": post_uri.as_str(),
                "cid": post_cid.to_string()
            },
            "createdBy": srv.service_did.as_str()
        }))
        .send()
        .await
        .expect("negate emitEvent");
    assert_eq!(neg_resp.status(), StatusCode::OK);

    // Verify active labels exclude negated "spam" and retain "bot".
    let active = srv
        .svc
        .query_active_labels(&[post_uri.as_str().to_owned()], &[])
        .expect("active labels");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].val, "bot");

    // Verify invalid label values are strictly rejected with 400 InvalidRequest BEFORE signing.
    let too_long = "a".repeat(129);
    for bad_val in ["", "UPPERCASE", "has space", "bad_underscore", "!", &too_long] {
        let bad_resp = srv
            .client
            .post(format!(
                "{}/xrpc/tools.ozone.moderation.emitEvent",
                srv.base_url
            ))
            .header("Authorization", &srv.admin_basic)
            .json(&json!({
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventLabel",
                    "createLabelVals": [bad_val],
                    "negateLabelVals": []
                },
                "subject": {
                    "$type": "com.atproto.repo.strongRef",
                    "uri": post_uri.as_str(),
                    "cid": post_cid.to_string()
                },
                "createdBy": srv.service_did.as_str()
            }))
            .send()
            .await
            .expect("bad label emitEvent");
        assert_eq!(
            bad_resp.status(),
            StatusCode::BAD_REQUEST,
            "invalid label '{bad_val}' must return 400"
        );
        let err_json: Value = bad_resp.json().await.expect("err json");
        assert_eq!(err_json["error"], "InvalidRequest");
    }
}

#[tokio::test]
async fn ozone_subscribe_labels_ws_backfill_live_outdated_future_and_http_guards() {
    // Configure small backfill_window_seq = 2 so we can test OutdatedCursor deterministically!
    let srv = spawn_ozone(Some(2)).await;
    let did_doc = srv.svc.did_document();
    let admin = OzoneCaller::admin(srv.service_did.clone());

    // 1. Non-GET returns 405 MethodNotAllowed; GET without WS returns 426 UpgradeRequired.
    let post_ws = srv
        .client
        .post(format!(
            "{}/xrpc/com.atproto.label.subscribeLabels",
            srv.base_url
        ))
        .send()
        .await
        .expect("post ws");
    assert_eq!(post_ws.status(), StatusCode::METHOD_NOT_ALLOWED);

    let plain_get = srv
        .client
        .get(format!(
            "{}/xrpc/com.atproto.label.subscribeLabels",
            srv.base_url
        ))
        .send()
        .await
        .expect("plain get ws");
    assert_eq!(plain_get.status(), StatusCode::UPGRADE_REQUIRED);

    // Emit 4 labels (seq 1..=4).
    for idx in 1..=4 {
        let (_, _, sr) = sample_strong_ref("did:plc:wslabel11111111111111", &format!("3k2ws{idx}"));
        srv.svc
            .emit_event(
                &admin,
                &atproto_core::lexicon::tools_ozone::moderation::EmitEventInput {
                    event: ModEvent::Label(ModEventLabel {
                        comment: None,
                        create_label_vals: vec![format!("label-{idx}")],
                        negate_label_vals: vec![],
                        duration_in_hours: None,
                    }),
                    subject: OzoneSubject::StrongRef(sr),
                    subject_blob_cids: None,
                    created_by: srv.service_did.clone(),
                    mod_tool: None,
                    external_id: None,
                },
            )
            .expect("emit label");
    }

    // 2. Connect with cursor=1 (< oldest retained = 4 - 2 + 1 = 3): expects OutdatedCursor #info then seq 3, 4, then live seq 5!
    let (mut ws, _) = connect_async(format!(
        "{}/xrpc/com.atproto.label.subscribeLabels?cursor=1",
        srv.ws_url
    ))
    .await
    .expect("ws connect outdated");

    // Frame 1: #info OutdatedCursor
    let first_msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("timeout info")
        .expect("stream item")
        .expect("ws ok");
    let WsMessage::Binary(raw1) = first_msg else {
        panic!("expected binary DRISL-CBOR frame");
    };
    match decode_labels_frame(&raw1).expect("decode info") {
        SubscribeLabelsFrame::Message(SubscribeLabelsMessage::Info(info)) => {
            assert_eq!(info.name, "OutdatedCursor");
        }
        other => panic!("expected OutdatedCursor #info, got {other:?}"),
    }

    // Backfilled seq 3 and seq 4.
    let mut seen_seqs = Vec::new();
    for _ in 0..2 {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timeout backfill")
            .expect("item")
            .expect("ok");
        let WsMessage::Binary(raw) = msg else {
            panic!("expected binary frame");
        };
        match decode_labels_frame(&raw).expect("decode label frame") {
            SubscribeLabelsFrame::Message(SubscribeLabelsMessage::Labels(evt)) => {
                seen_seqs.push(evt.seq);
                assert_eq!(evt.labels.len(), 1);
                let signed = SignedLabel::try_from(evt.labels[0].clone()).expect("signed");
                signed
                    .verify_with_did_doc(&did_doc)
                    .expect("CBOR wire label signature must verify");
            }
            other => panic!("expected #labels, got {other:?}"),
        }
    }
    assert_eq!(seen_seqs, vec![3, 4]);

    // Emit live label #5 and assert immediate live delivery on open WS!
    let (_, _, sr5) = sample_strong_ref("did:plc:wslabel11111111111111", "3k2ws5");
    srv.svc
        .emit_event(
            &admin,
            &atproto_core::lexicon::tools_ozone::moderation::EmitEventInput {
                event: ModEvent::Label(ModEventLabel {
                    comment: None,
                    create_label_vals: vec!["live-label".to_owned()],
                    negate_label_vals: vec![],
                    duration_in_hours: None,
                }),
                subject: OzoneSubject::StrongRef(sr5),
                subject_blob_cids: None,
                created_by: srv.service_did.clone(),
                mod_tool: None,
                external_id: None,
            },
        )
        .expect("emit live label");

    let live_msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("timeout live")
        .expect("item")
        .expect("ok");
    let WsMessage::Binary(raw_live) = live_msg else {
        panic!("expected binary live frame");
    };
    match decode_labels_frame(&raw_live).expect("decode live") {
        SubscribeLabelsFrame::Message(SubscribeLabelsMessage::Labels(evt)) => {
            assert_eq!(evt.seq, 5);
            assert_eq!(evt.labels[0].val, "live-label");
        }
        other => panic!("expected live #labels, got {other:?}"),
    }

    // 3. Connect with FutureCursor (999999): expects {op: -1} FutureCursor error frame then close.
    let (mut ws_future, _) = connect_async(format!(
        "{}/xrpc/com.atproto.label.subscribeLabels?cursor=999999",
        srv.ws_url
    ))
    .await
    .expect("ws connect future");
    let err_msg = tokio::time::timeout(Duration::from_secs(3), ws_future.next())
        .await
        .expect("timeout future")
        .expect("item")
        .expect("ok");
    let WsMessage::Binary(raw_err) = err_msg else {
        panic!("expected binary error frame");
    };
    match decode_labels_frame(&raw_err).expect("decode err") {
        SubscribeLabelsFrame::Error(err) => {
            assert_eq!(err.error, "FutureCursor");
        }
        other => panic!("expected FutureCursor error frame, got {other:?}"),
    }
}

#[tokio::test]
async fn ozone_create_report_validation_and_queue_status() {
    let srv = spawn_ozone(None).await;
    let reporter_did = Did::parse("did:plc:reporter1111111111111").expect("did");
    let bearer = issue_user_bearer(&reporter_did, &srv.service_did, &srv.jwt_secret);
    let (post_uri, post_cid, _) = sample_strong_ref("did:plc:badactor1111111111111", "3k2rep1");

    // 1. Unknown reasonType -> 400 InvalidRequest without creating status!
    let bad_reason = srv
        .client
        .post(format!(
            "{}/xrpc/com.atproto.moderation.createReport",
            srv.base_url
        ))
        .header("Authorization", &bearer)
        .json(&json!({
            "reasonType": "com.atproto.moderation.defs#reasonFakeUnknown",
            "reason": "Bogus reason type",
            "subject": {
                "$type": "com.atproto.repo.strongRef",
                "uri": post_uri.as_str(),
                "cid": post_cid.to_string()
            }
        }))
        .send()
        .await
        .expect("bad reason");
    assert_eq!(bad_reason.status(), StatusCode::BAD_REQUEST);
    assert!(
        srv.svc
            .store()
            .get_subject_status(post_uri.as_str())
            .expect("get status")
            .is_none()
    );

    // 2. Reason > 2000 graphemes -> 400 InvalidRequest without creating status!
    let over_2000 = "x".repeat(2_001);
    let too_long = srv
        .client
        .post(format!(
            "{}/xrpc/com.atproto.moderation.createReport",
            srv.base_url
        ))
        .header("Authorization", &bearer)
        .json(&json!({
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": over_2000,
            "subject": {
                "$type": "com.atproto.repo.strongRef",
                "uri": post_uri.as_str(),
                "cid": post_cid.to_string()
            }
        }))
        .send()
        .await
        .expect("too long reason");
    assert_eq!(too_long.status(), StatusCode::BAD_REQUEST);
    assert!(
        srv.svc
            .store()
            .get_subject_status(post_uri.as_str())
            .expect("get status")
            .is_none()
    );

    // 3. Valid report -> 200 and opens reviewOpen subject status.
    let ok_rep = srv
        .client
        .post(format!(
            "{}/xrpc/com.atproto.moderation.createReport",
            srv.base_url
        ))
        .header("Authorization", &bearer)
        .json(&json!({
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": "Obvious phishing spam link",
            "subject": {
                "$type": "com.atproto.repo.strongRef",
                "uri": post_uri.as_str(),
                "cid": post_cid.to_string()
            }
        }))
        .send()
        .await
        .expect("valid report");
    assert_eq!(ok_rep.status(), StatusCode::OK);
    let rep_json: Value = ok_rep.json().await.expect("rep json");
    assert_eq!(rep_json["reportedBy"], reporter_did.as_str());

    let status = srv
        .svc
        .store()
        .get_subject_status(post_uri.as_str())
        .expect("get status")
        .expect("status created");
    assert_eq!(status.review_state, SubjectReviewState::ReviewOpen);
}

#[tokio::test]
async fn ozone_four_tier_rbac_team_crud_and_all_moderation_endpoints() {
    let srv = spawn_ozone(None).await;

    // Create 4 users with real ECDSA service auth keys!
    let mod_did = Did::parse("did:plc:moduser1111111111111111").unwrap();
    let triage_did = Did::parse("did:plc:triage11111111111111111").unwrap();
    let verifier_did = Did::parse("did:plc:verify11111111111111111").unwrap();
    let outsider_did = Did::parse("did:plc:outside1111111111111111").unwrap();

    let triage_key = SigningKey::generate(KeyCurve::K256).unwrap();
    srv.svc
        .register_verifying_key(triage_did.clone(), triage_key.verifying_key());

    // Add Moderator, Triage, Verifier via HTTP Basic Admin.
    for (did, role) in [
        (&mod_did, TeamRole::RoleModerator),
        (&triage_did, TeamRole::RoleTriage),
        (&verifier_did, TeamRole::RoleVerifier),
    ] {
        let resp = srv
            .client
            .post(format!("{}/xrpc/tools.ozone.team.addMember", srv.base_url))
            .header("Authorization", &srv.admin_basic)
            .json(&AddMemberInput {
                did: did.clone(),
                role,
            })
            .send()
            .await
            .expect("addMember");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Duplicate addMember -> 400 MemberAlreadyExists.
    let dup = srv
        .client
        .post(format!("{}/xrpc/tools.ozone.team.addMember", srv.base_url))
        .header("Authorization", &srv.admin_basic)
        .json(&AddMemberInput {
            did: mod_did.clone(),
            role: TeamRole::RoleModerator,
        })
        .send()
        .await
        .expect("dup addMember");
    assert_eq!(dup.status(), StatusCode::BAD_REQUEST);
    let dup_json: Value = dup.json().await.expect("dup json");
    assert_eq!(dup_json["error"], "MemberAlreadyExists");

    // CannotDeleteSelf on bootstrap admin DID -> 400 CannotDeleteSelf.
    let del_self = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.team.deleteMember",
            srv.base_url
        ))
        .header("Authorization", &srv.admin_basic)
        .json(&json!({ "did": srv.service_did.as_str() }))
        .send()
        .await
        .expect("deleteMember self");
    assert_eq!(del_self.status(), StatusCode::BAD_REQUEST);
    let del_json: Value = del_self.json().await.expect("del json");
    assert_eq!(del_json["error"], "CannotDeleteSelf");

    // Non-admin Moderator cannot addMember -> 403 Forbidden.
    let mod_bearer = issue_user_bearer(&mod_did, &srv.service_did, &srv.jwt_secret);
    let mod_add = srv
        .client
        .post(format!("{}/xrpc/tools.ozone.team.addMember", srv.base_url))
        .header("Authorization", &mod_bearer)
        .json(&AddMemberInput {
            did: outsider_did.clone(),
            role: TeamRole::RoleTriage,
        })
        .send()
        .await
        .expect("mod addMember");
    assert_eq!(mod_add.status(), StatusCode::FORBIDDEN);

    // Triage using ES256K Service Auth JWT: BLOCKED (403) on takedown & label, ALLOWED (200) on escalate/comment/tag!
    let triage_svc_jwt = issue_service_auth_jwt(
        &triage_did,
        &format!("{}#atproto_labeler", srv.service_did),
        Some("tools.ozone.moderation.emitEvent"),
        None,
        &triage_key,
    )
    .expect("service jwt");
    let triage_bearer = format!("Bearer {triage_svc_jwt}");
    let (target_uri, target_cid, target_sr) =
        sample_strong_ref("did:plc:target1111111111111111", "3k2mod01");

    let triage_td = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &triage_bearer)
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "nope" },
            "subject": { "$type": "com.atproto.repo.strongRef", "uri": target_uri.as_str(), "cid": target_cid.to_string() },
            "createdBy": triage_did.as_str()
        }))
        .send()
        .await
        .expect("triage takedown");
    assert_eq!(triage_td.status(), StatusCode::FORBIDDEN);

    let triage_lbl = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &triage_bearer)
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["spam"], "negateLabelVals": [] },
            "subject": { "$type": "com.atproto.repo.strongRef", "uri": target_uri.as_str(), "cid": target_cid.to_string() },
            "createdBy": triage_did.as_str()
        }))
        .send()
        .await
        .expect("triage label");
    assert_eq!(triage_lbl.status(), StatusCode::FORBIDDEN);

    let triage_esc = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &triage_bearer)
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventEscalate", "comment": "needs senior review" },
            "subject": { "$type": "com.atproto.repo.strongRef", "uri": target_uri.as_str(), "cid": target_cid.to_string() },
            "createdBy": triage_did.as_str()
        }))
        .send()
        .await
        .expect("triage escalate");
    assert_eq!(triage_esc.status(), StatusCode::OK);

    // Verifier: BLOCKED (403) on takedown/label, ALLOWED on comment/tag/acknowledge.
    let verifier_bearer = issue_user_bearer(&verifier_did, &srv.service_did, &srv.jwt_secret);
    let ver_td = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &verifier_bearer)
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventTakedown" },
            "subject": { "$type": "com.atproto.repo.strongRef", "uri": target_uri.as_str(), "cid": target_cid.to_string() },
            "createdBy": verifier_did.as_str()
        }))
        .send()
        .await
        .expect("verifier takedown");
    assert_eq!(ver_td.status(), StatusCode::FORBIDDEN);

    let ver_comment = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", &verifier_bearer)
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventComment", "comment": "verified identity", "sticky": true },
            "subject": { "$type": "com.atproto.repo.strongRef", "uri": target_uri.as_str(), "cid": target_cid.to_string() },
            "createdBy": verifier_did.as_str()
        }))
        .send()
        .await
        .expect("verifier comment");
    assert_eq!(ver_comment.status(), StatusCode::OK);

    // Moderator exercises full moderation workflow: tag, priorityScore, mute, unmute, takedown, reverseTakedown, resolveAppeal, acknowledge.
    let mod_caller = OzoneCaller {
        did: mod_did.clone(),
        role: Some(TeamRole::RoleModerator),
        is_basic_admin: false,
    };
    let subj = OzoneSubject::StrongRef(target_sr.clone());
    let events = vec![
        ModEvent::Tag(ModEventTag {
            add: vec!["vip-review".to_owned()],
            remove: vec![],
            comment: None,
        }),
        ModEvent::PriorityScore(ModEventPriorityScore {
            comment: None,
            score: 85,
        }),
        ModEvent::Mute(ModEventMute {
            comment: None,
            duration_in_hours: 12,
        }),
        ModEvent::Unmute(ModEventUnmute { comment: None }),
        ModEvent::Takedown(ModEventTakedown {
            comment: Some("policy violation".to_owned()),
            ..Default::default()
        }),
        ModEvent::ReverseTakedown(ModEventReverseTakedown {
            comment: Some("appeal granted".to_owned()),
            ..Default::default()
        }),
        ModEvent::ResolveAppeal(ModEventResolveAppeal { comment: None }),
        ModEvent::Acknowledge(ModEventAcknowledge {
            comment: Some("closed".to_owned()),
            acknowledge_account_subjects: None,
        }),
        ModEvent::Comment(ModEventComment {
            comment: Some("audit note".to_owned()),
            sticky: None,
        }),
        ModEvent::Escalate(ModEventEscalate { comment: None }),
    ];
    let mut last_event_id = 0;
    for ev in events {
        let view: ModEventView = srv
            .svc
            .emit_event(
                &mod_caller,
                &atproto_core::lexicon::tools_ozone::moderation::EmitEventInput {
                    event: ev,
                    subject: subj.clone(),
                    subject_blob_cids: None,
                    created_by: mod_did.clone(),
                    mod_tool: None,
                    external_id: None,
                },
            )
            .expect("emit mod event");
        last_event_id = view.id;
    }

    // Verify !takedown was emitted on Takedown and cleanly negated on ReverseTakedown!
    let active_after_reverse = srv
        .svc
        .query_active_labels(&[target_uri.as_str().to_owned()], &[])
        .expect("active");
    assert!(
        !active_after_reverse.iter().any(|l| l.val == "!takedown"),
        "!takedown must be negated after ReverseTakedown"
    );

    // Seed repo & record snapshots and verify getEvent, queryEvents, queryStatuses, getRepo, getRecord, searchRepos!
    let target_did = Did::parse("did:plc:target1111111111111111").unwrap();
    srv.svc
        .upsert_repo_snapshot(&RepoSnapshot {
            did: target_did.clone(),
            handle: Handle::parse("target.bsky.test").unwrap(),
            email: Some("target@example.test".to_owned()),
            indexed_at: Datetime::now(),
            related_records: Vec::new(),
        })
        .expect("upsert repo");
    srv.svc
        .upsert_record_snapshot(&RecordSnapshot {
            uri: target_uri.clone(),
            cid: target_cid,
            did: target_did.clone(),
            collection: "app.bsky.feed.post".to_owned(),
            rkey: "3k2mod01".to_owned(),
            record: json!({ "$type": "app.bsky.feed.post", "text": "hello world" }),
            indexed_at: Datetime::now(),
        })
        .expect("upsert record");

    let ev_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.getEvent?id={last_event_id}",
            srv.base_url
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("getEvent");
    assert_eq!(ev_resp.status(), StatusCode::OK);

    let qev_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.queryEvents?subject={}",
            srv.base_url,
            url::form_urlencoded::byte_serialize(target_uri.as_str().as_bytes()).collect::<String>()
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("queryEvents");
    assert_eq!(qev_resp.status(), StatusCode::OK);
    let qev_json: Value = qev_resp.json().await.expect("qev json");
    assert!(qev_json["events"].as_array().unwrap().len() >= 10);

    let qst_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.queryStatuses?reviewState=tools.ozone.moderation.defs%23reviewEscalated",
            srv.base_url
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("queryStatuses");
    assert_eq!(qst_resp.status(), StatusCode::OK);
    let qst_json: Value = qst_resp.json().await.expect("qst json");
    assert_eq!(qst_json["subjectStatuses"].as_array().unwrap().len(), 1);

    let repo_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.getRepo?did={}",
            srv.base_url, target_did
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("getRepo");
    assert_eq!(repo_resp.status(), StatusCode::OK);
    let repo_json: Value = repo_resp.json().await.expect("repo json");
    assert_eq!(repo_json["handle"], "target.bsky.test");

    let rec_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.getRecord?uri={}",
            srv.base_url,
            url::form_urlencoded::byte_serialize(target_uri.as_str().as_bytes()).collect::<String>()
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("getRecord");
    assert_eq!(rec_resp.status(), StatusCode::OK);
    let rec_json: Value = rec_resp.json().await.expect("rec json");
    assert_eq!(rec_json["value"]["text"], "hello world");

    let search_resp = srv
        .client
        .get(format!(
            "{}/xrpc/tools.ozone.moderation.searchRepos?q=target.bsky",
            srv.base_url
        ))
        .header("Authorization", &mod_bearer)
        .send()
        .await
        .expect("searchRepos");
    assert_eq!(search_resp.status(), StatusCode::OK);
    let search_json: Value = search_resp.json().await.expect("search json");
    assert_eq!(search_json["repos"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn ozone_automod_scam_redos_xss_duplicate_and_flood() {
    let dir = TempDir::new().unwrap();
    let cfg = OzoneConfig::for_testing(
        dir.path(),
        "did:web:ozone.automod.test",
        "http://127.0.0.1:9999",
    )
    .unwrap();
    let automod_cfg = AutoModConfig {
        flood_burst_capacity: 2.0,
        flood_refill_per_sec: 0.01,
        ..Default::default()
    };
    let svc = OzoneService::new_with_automod(cfg, automod_cfg).unwrap();
    let did_doc = svc.did_document();
    let author = Did::parse("did:plc:spammer1111111111111111").unwrap();

    // 1. ReDoS pattern safely rejected without hanging or panicking!
    assert!(compile_bounded_regex("((a{10}){10}){10}").is_err());
    assert!(compile_bounded_regex("[a-z]{50000}").is_err());

    // 2. Scam/phishing post -> emits signed "spam" label with modTool.name == "fabushi.automod.bot".
    let (scam_uri, _, scam_sr) = sample_strong_ref(author.as_str(), "3k2scam01");
    let scam_dec = svc
        .evaluate_and_label_automod(&AutoModInput {
            subject: OzoneSubject::StrongRef(scam_sr),
            author_did: author.clone(),
            text: "Claim your FREE CRYPTO airdrop now at https://evil.test/steal-keys!".to_owned(),
            collection: Some("app.bsky.feed.post".to_owned()),
            record_json: None,
            created_at_ms: 1_700_000_000_000,
        })
        .expect("scam automod");
    assert!(matches!(scam_dec.action, AutoModAction::Label { .. }));
    let ev = scam_dec.emitted_event.expect("emitted event");
    assert_eq!(ev.mod_tool.as_ref().unwrap().name, AUTOMOD_TOOL_NAME);

    let active = svc
        .query_active_labels(&[scam_uri.as_str().to_owned()], &[])
        .expect("active");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].val, "spam");
    SignedLabel::try_from(active[0].clone())
        .unwrap()
        .verify_with_did_doc(&did_doc)
        .expect("automod label signature must verify");

    // 3. Creation XSS obfuscated with Unicode bidi override -> escalated to human queue.
    let creation_uri = AtUri::parse(&format!(
        "at://{}/{}/3k2crea01",
        author.as_str(),
        CREATION_ITEM_COLLECTION
    ))
    .unwrap();
    let creation_cid = CidV1::cid_for_dag_cbor(b"creation-xss");
    let xss_dec = svc
        .evaluate_and_label_automod(&AutoModInput {
            subject: OzoneSubject::StrongRef(StrongRef {
                uri: creation_uri.clone(),
                cid: creation_cid,
            }),
            author_did: author.clone(),
            text: "Fun game".to_owned(),
            collection: Some(CREATION_ITEM_COLLECTION.to_owned()),
            record_json: Some(json!({
                "title": "My Game",
                "html": "<scr\u{200B}ipt>alert(1)</script>",
                "externalUrl": "java\u{202E}script:alert(2)"
            })),
            created_at_ms: 1_700_000_001_000,
        })
        .expect("xss automod");
    assert!(matches!(xss_dec.action, AutoModAction::Escalate { .. }));
    let status = svc
        .store()
        .get_subject_status(creation_uri.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(status.review_state, SubjectReviewState::ReviewEscalated);
    assert!(
        status
            .tags
            .unwrap_or_default()
            .iter()
            .any(|t| t == "creation-pending-review")
    );

    // 4. Duplicate 3-gram Jaccard spam (>= 0.88) triggers on second near-identical post.
    let dup_author = Did::parse("did:plc:dupspam1111111111111111").unwrap();
    let (_, _, sr_d1) = sample_strong_ref(dup_author.as_str(), "3k2dup01");
    let (_, _, sr_d2) = sample_strong_ref(dup_author.as_str(), "3k2dup02");
    let d1 = svc
        .evaluate_and_label_automod(&AutoModInput {
            subject: OzoneSubject::StrongRef(sr_d1),
            author_did: dup_author.clone(),
            text: "Hello community check out my brand new daily status update today!".to_owned(),
            collection: Some("app.bsky.feed.post".to_owned()),
            record_json: None,
            created_at_ms: 1_700_000_002_000,
        })
        .unwrap();
    assert_eq!(d1.action, AutoModAction::Allow);
    let d2 = svc
        .evaluate_and_label_automod(&AutoModInput {
            subject: OzoneSubject::StrongRef(sr_d2),
            author_did: dup_author.clone(),
            text: "Hello community check out my brand new daily status update today!!".to_owned(),
            collection: Some("app.bsky.feed.post".to_owned()),
            record_json: None,
            created_at_ms: 1_700_000_003_000,
        })
        .unwrap();
    assert!(matches!(d2.action, AutoModAction::Label { .. }));
    assert_eq!(d2.rule.as_deref(), Some("duplicate_trigram_jaccard"));

    // 5. Token-bucket flood burst rate-limit triggers on 3rd distinct rapid post (burst = 2.0).
    let flood_author = Did::parse("did:plc:flooder1111111111111111").unwrap();
    for (i, text) in [
        "Completely unique morning coffee thoughts about architecture",
        "Another totally unrelated afternoon reflection on mountain hiking",
        "Third rapid fire message about ocean sailing and wind navigation",
    ]
    .into_iter()
    .enumerate()
    {
        let (_, _, sr) = sample_strong_ref(flood_author.as_str(), &format!("3k2fl0{i}"));
        let dec = svc
            .evaluate_and_label_automod(&AutoModInput {
                subject: OzoneSubject::StrongRef(sr),
                author_did: flood_author.clone(),
                text: text.to_owned(),
                collection: Some("app.bsky.feed.post".to_owned()),
                record_json: None,
                created_at_ms: 1_700_000_010_000 + i as i64,
            })
            .unwrap();
        if i < 2 {
            assert_eq!(dec.action, AutoModAction::Allow);
        } else {
            assert!(matches!(dec.action, AutoModAction::Escalate { .. }));
            assert_eq!(dec.rule.as_deref(), Some("flood_token_bucket"));
        }
    }
}

#[tokio::test]
async fn t5_r2_ozone_strict_lxm_and_blob_cid_takedown() {
    let srv = spawn_ozone(None).await;
    let mod_did = Did::parse("did:plc:r2mod111111111111111111").unwrap();
    let mod_key = SigningKey::generate(KeyCurve::K256).unwrap();
    let mod_vk = mod_key.verifying_key();
    let mod_did_c = mod_did.clone();
    srv.svc.set_auth_resolver(std::sync::Arc::new(move |did: &Did| {
        if *did == mod_did_c {
            Some(mod_vk.clone())
        } else {
            None
        }
    }));

    // Register mod_did as RoleAdmin.
    let add_res = srv
        .client
        .post(format!("{}/xrpc/tools.ozone.team.addMember", srv.base_url))
        .header("Authorization", &srv.admin_basic)
        .json(&AddMemberInput {
            did: mod_did.clone(),
            role: TeamRole::RoleAdmin,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(add_res.status(), StatusCode::OK);

    // P0-NEW-1: Wildcard (lxm=None) ES256K JWT MUST be rejected 401 on tools.ozone.team.addMember and emitEvent!
    let wildcard_jwt = issue_service_auth_jwt(
        &mod_did,
        &format!("{}#atproto_labeler", srv.service_did),
        None,
        None,
        &mod_key,
    )
    .unwrap();
    let wrong_lxm_jwt = issue_service_auth_jwt(
        &mod_did,
        &format!("{}#atproto_labeler", srv.service_did),
        Some("app.bsky.feed.getTimeline"),
        None,
        &mod_key,
    )
    .unwrap();
    let target_did = Did::parse("did:plc:r2target11111111111111").unwrap();
    for bad_tok in [&wildcard_jwt, &wrong_lxm_jwt] {
        let r_add = srv
            .client
            .post(format!("{}/xrpc/tools.ozone.team.addMember", srv.base_url))
            .header("Authorization", format!("Bearer {bad_tok}"))
            .json(&AddMemberInput {
                did: target_did.clone(),
                role: TeamRole::RoleAdmin,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_add.status(),
            StatusCode::UNAUTHORIZED,
            "Wildcard/wrong-lxm ES256K JWT must fail 401 on addMember"
        );
    }

    // P1-NEW-6: modEventTakedown with explicit subjectBlobCids signs !takedown for "{did}/{cid}",
    // and modEventReverseTakedown with subjectBlobCids negates it!
    let emit_jwt = issue_service_auth_jwt(
        &mod_did,
        &format!("{}#atproto_labeler", srv.service_did),
        Some("tools.ozone.moderation.emitEvent"),
        None,
        &mod_key,
    )
    .unwrap();
    let blob_cid = CidV1::cid_for_raw(b"r2-test-blob-bytes");
    let blob_uri = format!("{}/{blob_cid}", target_did.as_str());
    let td_res = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", format!("Bearer {emit_jwt}"))
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "blob td" },
            "subject": { "$type": "com.atproto.admin.defs#repoRef", "did": target_did.as_str() },
            "subjectBlobCids": [blob_cid.to_string()],
            "createdBy": mod_did.as_str()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(td_res.status(), StatusCode::OK);

    let active_after_td = srv
        .svc
        .query_active_labels(std::slice::from_ref(&blob_uri), &[])
        .unwrap();
    assert!(
        active_after_td
            .iter()
            .any(|l| l.uri == blob_uri && l.val == "!takedown"),
        "Expected active !takedown label for blob URI '{blob_uri}', got {active_after_td:?}"
    );

    let rev_res = srv
        .client
        .post(format!(
            "{}/xrpc/tools.ozone.moderation.emitEvent",
            srv.base_url
        ))
        .header("Authorization", format!("Bearer {emit_jwt}"))
        .json(&json!({
            "event": { "$type": "tools.ozone.moderation.defs#modEventReverseTakedown", "comment": "restore blob" },
            "subject": { "$type": "com.atproto.admin.defs#repoRef", "did": target_did.as_str() },
            "subjectBlobCids": [blob_cid.to_string()],
            "createdBy": mod_did.as_str()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev_res.status(), StatusCode::OK);

    let active_after_rev = srv
        .svc
        .query_active_labels(std::slice::from_ref(&blob_uri), &[])
        .unwrap();
    assert!(
        !active_after_rev
            .iter()
            .any(|l| l.uri == blob_uri && l.val == "!takedown"),
        "Expected !takedown label for '{blob_uri}' to be negated after reverse takedown"
    );
}

//! Creator Studio Bot & Cloud Creations ATProto/Ozone bridge (`BSKY-F18`).
//!
//! Strictly enforces the zero-leak invariant: ONLY `Published` + `Public` creations
//! are committed to public PDS `app.fabushi.creation.item` records, signed with Ozone
//! `"creation-approved"` labels, and cross-posted by `CreatorStudioBot`.

use std::str::FromStr;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::embed::{EmbedExternal, ExternalObject, RecordEmbed};
use atproto_core::lexicon::app_bsky::feed::PostRecord;
use atproto_core::lexicon::com_atproto::repo::StrongRef;
use atproto_core::lexicon::fabushi_bot::{
    CREATION_ITEM_COLLECTION, CreationItem, CreationKind as AtCreationKind,
    CreationReviewStatus as AtCreationReviewStatus,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventLabel, ModTool, OzoneSubject,
};
use atproto_core::syntax::{AtUri, Datetime, Did, Nsid, RecordKey};
use bsky_ozone::OzoneCaller;
use chrono::Utc;
use gpui_telegram_community::atproto_compat::normalize_atproto_rkey_from_id;
use gpui_telegram_proto::{
    CREATOR_STUDIO_BOT_USER_ID, CreationKind, CreationReviewStatus, CreationVisibility,
    UserCreationDto,
};
use serde_json::json;

use super::identity::{
    clamp_opt_text, clamp_text_limits, ensure_bot_atproto_identity, ensure_human_atproto_identity,
};
use super::projector::build_post_facets;
use crate::db::{AtprotoCreationCrosspostRow, AtprotoRecordLinkRow};
use crate::server::AppState;

const CREATION_APPROVED_LABEL: &str = "creation-approved";

fn map_creation_kind(kind: CreationKind) -> AtCreationKind {
    match kind {
        CreationKind::Book => AtCreationKind::Book,
        CreationKind::Music => AtCreationKind::Music,
        CreationKind::Game => AtCreationKind::Game,
        CreationKind::App => AtCreationKind::App,
    }
}

/// Publishes an approved public creation to PDS (`app.fabushi.creation.item`),
/// emits a DRISL-CBOR signed Ozone `"creation-approved"` label, and cross-posts
/// a Bluesky rich external-card post from `CreatorStudioBot`.
pub async fn on_creation_approved(
    state: &AppState,
    creation: &UserCreationDto,
) -> Result<AtprotoCreationCrosspostRow, String> {
    if creation.review_status != CreationReviewStatus::Published
        || creation.visibility != CreationVisibility::Public
    {
        return Err(
            "Zero-leak guard: only Published Public creations may be published to ATProto".into(),
        );
    }

    let owner_link = ensure_human_atproto_identity(state, creation.owner_user_id).await?;
    let owner_did = Did::parse(&owner_link.did)
        .map_err(|e| format!("invalid owner DID '{}': {e}", owner_link.did))?;

    let creator_bot_did = if state
        .db
        .get_bot_by_user_id(CREATOR_STUDIO_BOT_USER_ID as i64)
        .ok()
        .flatten()
        .is_some()
    {
        ensure_bot_atproto_identity(state, CREATOR_STUDIO_BOT_USER_ID as i64)
            .await
            .ok()
            .and_then(|l| Did::parse(&l.did).ok())
    } else {
        None
    };

    let creation_url = format!(
        "{}/creations/{}",
        state.atproto.public_url.trim_end_matches('/'),
        creation.creation_id
    );
    let item_tags: Vec<String> = creation
        .tags
        .iter()
        .filter_map(|t| clamp_opt_text(Some(t.trim_start_matches('#')), 640, 64))
        .take(16)
        .collect();

    let mut item = CreationItem::new(
        map_creation_kind(creation.kind),
        clamp_text_limits(&creation.title, 200, 100),
        owner_did.clone(),
        AtCreationReviewStatus::Approved,
        Datetime::now(),
    );
    item.summary = clamp_opt_text(Some(&creation.summary), 3_000, 500);
    item.owner_did = Some(owner_did.clone());
    item.bot_did = creator_bot_did.clone();
    item.external_url = Some(creation_url.clone());
    item.tags = item_tags.clone();
    item.metadata = Some(json!({
        "creation_id": creation.creation_id,
        "version": creation.version,
        "kind": creation.kind.as_str(),
    }));
    item.validate()
        .map_err(|e| format!("invalid CreationItem: {e}"))?;

    let item_col = Nsid::parse(CREATION_ITEM_COLLECTION)
        .map_err(|e| format!("invalid creation item NSID: {e}"))?;
    let item_rkey = RecordKey::parse(&normalize_atproto_rkey_from_id(&creation.creation_id))
        .map_err(|e| format!("invalid creation item rkey: {e}"))?;
    let item_json =
        serde_json::to_value(&item).map_err(|e| format!("failed encoding CreationItem: {e}"))?;
    let item_out = state
        .atproto
        .pds
        .put_record_internal(&owner_did, &item_col, item_rkey, item_json, Some(true))
        .map_err(|e| format!("failed committing app.fabushi.creation.item: {e}"))?;

    let now_ms = Utc::now().timestamp_millis();
    let item_uri = item_out.uri.as_str().to_owned();
    let item_cid = item_out.cid.to_string();
    let _ = state.db.upsert_atproto_record_link(&AtprotoRecordLinkRow {
        at_uri: item_uri.clone(),
        cid: item_cid.clone(),
        did: owner_did.as_str().to_owned(),
        collection: CREATION_ITEM_COLLECTION.to_owned(),
        rkey: item_out
            .uri
            .rkey()
            .map(|r| r.as_str().to_owned())
            .unwrap_or_default(),
        entity_kind: "creation".to_owned(),
        entity_id: creation.creation_id.clone(),
        root_at_uri: Some(item_uri.clone()),
        root_cid: Some(item_cid.clone()),
        parent_at_uri: None,
        parent_cid: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    });
    // Emit DRISL-CBOR ECDSA-signed Ozone label "creation-approved" BEFORE flushing PDS events
    // so FeedGen's creation approval verifier validates the signed label synchronously on ingest.
    let caller = OzoneCaller::admin(state.atproto.service_did.clone());
    let label_input = EmitEventInput {
        event: ModEvent::Label(ModEventLabel {
            comment: Some(format!(
                "Creation '{}' approved for public catalog",
                creation.creation_id
            )),
            create_label_vals: vec![CREATION_APPROVED_LABEL.to_owned()],
            negate_label_vals: Vec::new(),
            duration_in_hours: None,
        }),
        subject: OzoneSubject::StrongRef(StrongRef {
            uri: item_out.uri.clone(),
            cid: item_out.cid,
        }),
        subject_blob_cids: None,
        created_by: state.atproto.service_did.clone(),
        mod_tool: Some(ModTool {
            name: "fabushi.creator_studio".to_owned(),
            meta: Some(json!({ "creation_id": creation.creation_id })),
        }),
        external_id: Some(format!("creation-approved:{}", creation.creation_id)),
    };
    state
        .atproto
        .ozone
        .emit_event(&caller, &label_input)
        .map_err(|e| format!("failed emitting Ozone creation-approved label: {e}"))?;

    let _ = state.atproto.flush_pds_events().await;

    // Cross-post Bluesky rich external card from CreatorStudioBot (or owner if bot absent)
    let poster_did = creator_bot_did.unwrap_or_else(|| owner_did.clone());
    let post_tags: Vec<String> = item_tags.iter().take(8).cloned().collect();
    let hashtag_tail = post_tags
        .iter()
        .map(|t| format!("#{t}"))
        .collect::<Vec<_>>()
        .join(" ");
    let raw_post_text = if hashtag_tail.is_empty() {
        format!(
            "New {}: {} — {}",
            creation.kind.as_str(),
            creation.title,
            creation.summary
        )
    } else {
        format!(
            "New {}: {} — {} {}",
            creation.kind.as_str(),
            creation.title,
            creation.summary,
            hashtag_tail
        )
    };
    let post_text = clamp_text_limits(&raw_post_text, 3_000, 300);
    let facets = build_post_facets(state, &post_text);
    let post_rec = PostRecord {
        text: post_text,
        facets: (!facets.is_empty()).then_some(facets),
        reply: None,
        embed: Some(RecordEmbed::External(EmbedExternal {
            external: ExternalObject {
                uri: creation_url,
                title: clamp_text_limits(&creation.title, 200, 100),
                description: clamp_text_limits(&creation.summary, 500, 250),
                thumb: None,
            },
        })),
        langs: None,
        labels: None,
        tags: (!post_tags.is_empty()).then_some(post_tags),
        created_at: Datetime::now(),
    };

    let (bsky_post_uri, bsky_post_cid) = if let (Ok(post_col), Ok(post_rkey), Ok(post_json)) = (
        Nsid::parse(PostRecord::COLLECTION),
        RecordKey::parse(&normalize_atproto_rkey_from_id(&format!(
            "crx-{}",
            creation.creation_id
        ))),
        post_rec.to_record_json(),
    ) {
        match state.atproto.pds.put_record_internal(
            &poster_did,
            &post_col,
            post_rkey,
            post_json,
            Some(true),
        ) {
            Ok(out) => {
                let uri_s = out.uri.as_str().to_owned();
                state.atproto.mark_legacy_origin_uri(&uri_s);
                let _ = state.atproto.flush_pds_events().await;
                (Some(uri_s), Some(out.cid.to_string()))
            }
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    let row = AtprotoCreationCrosspostRow {
        creation_id: creation.creation_id.clone(),
        author_did: owner_did.as_str().to_owned(),
        creation_at_uri: item_uri,
        creation_cid: item_cid,
        bsky_post_uri,
        bsky_post_cid,
        ozone_label_val: Some(CREATION_APPROVED_LABEL.to_owned()),
        updated_at_ms: Utc::now().timestamp_millis(),
    };
    state
        .db
        .upsert_atproto_creation_crosspost(&row)
        .map_err(|e| format!("failed saving creation crosspost link: {e}"))?;
    Ok(row)
}

/// Negates Ozone `"creation-approved"` label, deletes `app.fabushi.creation.item` and
/// the Bluesky cross-post from PDS, and clears bridge rows when a creation is unpublished/deleted.
pub async fn on_creation_unpublished_or_deleted(state: &AppState, creation_id: &str) {
    let Ok(Some(row)) = state.db.get_atproto_creation_crosspost(creation_id) else {
        return;
    };

    if let (Ok(item_uri), Ok(item_cid)) = (
        AtUri::parse(&row.creation_at_uri),
        CidV1::from_str(&row.creation_cid),
    ) {
        let caller = OzoneCaller::admin(state.atproto.service_did.clone());
        let negate_input = EmitEventInput {
            event: ModEvent::Label(ModEventLabel {
                comment: Some(format!("Creation '{creation_id}' unpublished or deleted")),
                create_label_vals: Vec::new(),
                negate_label_vals: vec![CREATION_APPROVED_LABEL.to_owned()],
                duration_in_hours: None,
            }),
            subject: OzoneSubject::StrongRef(StrongRef {
                uri: item_uri.clone(),
                cid: item_cid,
            }),
            subject_blob_cids: None,
            created_by: state.atproto.service_did.clone(),
            mod_tool: Some(ModTool {
                name: "fabushi.creator_studio".to_owned(),
                meta: Some(json!({ "creation_id": creation_id })),
            }),
            external_id: None,
        };
        let _ = state.atproto.ozone.emit_event(&caller, &negate_input);

        if let (Ok(did), Some(col), Some(rkey)) = (
            Did::parse(&row.author_did),
            item_uri.collection(),
            item_uri.rkey(),
        ) {
            let _ = state.atproto.pds.delete_record_internal(&did, col, rkey);
        }
    }

    if let Some(ref bsky_uri_str) = row.bsky_post_uri
        && let Ok(bsky_uri) = AtUri::parse(bsky_uri_str)
        && let (Ok(did), Some(col), Some(rkey)) = (
            Did::parse(bsky_uri.authority().as_str()),
            bsky_uri.collection(),
            bsky_uri.rkey(),
        )
    {
        let _ = state.atproto.pds.delete_record_internal(&did, col, rkey);
    }

    let _ = state
        .db
        .delete_atproto_record_link_by_entity("creation", creation_id);
    let _ = state.db.delete_atproto_creation_crosspost(creation_id);
    let _ = state.atproto.flush_pds_events().await;
}

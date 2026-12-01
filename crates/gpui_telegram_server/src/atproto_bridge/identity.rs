//! First-class Human and AI Bot ATProto identity provisioning (`BSKY-F17`).
//!
//! Ensures every Human and `bots_registry` AI Bot gets a distinct `did:plc:...`,
//! K-256 signing keypair, PDS MST repo, `app.bsky.actor.profile/self` (with `"bot"`
//! self-label for AI Bots), `app.fabushi.bot.declaration/self` for AI Bots,
//! FeedGen bot marking, and Ozone `"bot-verified"` labels for official bots.

use atproto_core::lexicon::app_bsky::actor::ProfileRecord;
use atproto_core::lexicon::com_atproto::label::{RecordLabels, SelfLabel, SelfLabels};
use atproto_core::lexicon::fabushi_bot::{
    BOT_DECLARATION_COLLECTION, BOT_DECLARATION_RKEY, BotActorKind,
    BotAutonomyMode as AtBotAutonomyMode, BotDeclaration, DEFAULT_BOT_COOLDOWN_MS,
    DEFAULT_BOT_MAX_LOOP_HOPS, MAX_BOT_PERSONA_BYTES,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventLabel, ModTool, OzoneSubject,
};
use atproto_core::syntax::{Datetime, Did, Nsid, RecordKey};
use bsky_ozone::OzoneCaller;
use chrono::Utc;
use gpui_telegram_community::atproto_compat::{derive_atproto_handle_label, format_atproto_handle};
use gpui_telegram_community::identity::{bot_actor_id, human_actor_id};
use gpui_telegram_community::store::ops;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::CREATOR_STUDIO_BOT_USER_ID;
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CommunityActorDto, VerifiedTier,
};

use crate::db::AtprotoActorLinkRow;
use crate::routes::community::auth::ensure_bot_actor_synced;
use crate::server::AppState;

const FABUSHI_AI_BOT_USER_ID: i64 = 777_000;

/// Truncates a string to fit both UTF-8 byte and grapheme/scalar ceilings.
pub(crate) fn clamp_text_limits(raw: &str, max_bytes: usize, max_graphemes: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max_bytes && trimmed.chars().count() <= max_graphemes {
        return trimmed.to_owned();
    }
    let mut out = String::new();
    for (idx, ch) in trimmed.chars().enumerate() {
        if idx >= max_graphemes || out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn clamp_opt_text(
    raw: Option<&str>,
    max_bytes: usize,
    max_graphemes: usize,
) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let clamped = clamp_text_limits(s, max_bytes, max_graphemes);
    (!clamped.is_empty()).then_some(clamped)
}

pub fn map_bot_actor_kind(kind: ActorKind) -> BotActorKind {
    match kind {
        ActorKind::HybridAgent => BotActorKind::HybridAgent,
        ActorKind::Bot | ActorKind::Human => BotActorKind::Bot,
    }
}

pub fn map_bot_autonomy_mode(mode: BotAutonomyMode) -> AtBotAutonomyMode {
    match mode {
        BotAutonomyMode::Manual => AtBotAutonomyMode::Manual,
        BotAutonomyMode::MentionOnly => AtBotAutonomyMode::MentionOnly,
        BotAutonomyMode::Reactive => AtBotAutonomyMode::Reactive,
        BotAutonomyMode::Autonomous => AtBotAutonomyMode::Autonomous,
    }
}

pub fn map_atproto_autonomy_to_legacy(mode: AtBotAutonomyMode) -> BotAutonomyMode {
    match mode {
        AtBotAutonomyMode::Manual => BotAutonomyMode::Manual,
        AtBotAutonomyMode::MentionOnly => BotAutonomyMode::MentionOnly,
        AtBotAutonomyMode::Reactive => BotAutonomyMode::Reactive,
        AtBotAutonomyMode::Autonomous => BotAutonomyMode::Autonomous,
    }
}

fn primary_user_domain_suffix(state: &AppState) -> String {
    state
        .atproto
        .pds
        .config()
        .available_user_domains
        .first()
        .cloned()
        .unwrap_or_else(|| format!(".{}", state.atproto.pds_hostname))
}

fn sanitize_website(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if (s.starts_with("https://") || s.starts_with("http://")) && s.len() <= 2048 {
        Some(s.to_owned())
    } else {
        None
    }
}

fn commit_profile_record(
    state: &AppState,
    did: &Did,
    display_name: Option<&str>,
    description: Option<&str>,
    website: Option<&str>,
    is_bot: bool,
) -> Result<String, String> {
    let labels = is_bot.then(|| {
        RecordLabels::SelfLabels(SelfLabels {
            values: vec![SelfLabel {
                val: "bot".to_owned(),
            }],
        })
    });
    let record = ProfileRecord {
        display_name: clamp_opt_text(display_name, 640, 64),
        description: clamp_opt_text(description, 2_560, 256),
        website: sanitize_website(website),
        labels,
        created_at: Some(Datetime::now()),
        ..Default::default()
    };
    let json_val = record
        .to_record_json()
        .map_err(|e| format!("failed encoding ProfileRecord: {e}"))?;
    let col = Nsid::parse(ProfileRecord::COLLECTION)
        .map_err(|e| format!("invalid profile collection NSID: {e}"))?;
    let rkey = RecordKey::parse(ProfileRecord::RKEY)
        .map_err(|e| format!("invalid profile rkey: {e}"))?;
    let out = state
        .atproto
        .pds
        .put_record_internal(did, &col, rkey, json_val, Some(true))
        .map_err(|e| format!("failed committing profile record for {did}: {e}"))?;
    Ok(out.uri.as_str().to_owned())
}

fn commit_bot_declaration_record(
    state: &AppState,
    bot_did: &Did,
    owner_did: &Did,
    actor_kind: ActorKind,
    bot_badge: Option<&str>,
    bot_model: Option<&str>,
    autonomy_mode: BotAutonomyMode,
    capabilities: &[String],
    persona: Option<&str>,
) -> Result<String, String> {
    let mut decl = BotDeclaration::new(
        map_bot_actor_kind(actor_kind),
        owner_did.clone(),
        map_bot_autonomy_mode(autonomy_mode),
        Datetime::now(),
    );
    decl.bot_badge = clamp_opt_text(bot_badge, 64, 32);
    decl.bot_model = clamp_opt_text(bot_model, 128, 128);
    decl.persona = clamp_opt_text(persona, MAX_BOT_PERSONA_BYTES, MAX_BOT_PERSONA_BYTES);
    decl.capabilities = capabilities
        .iter()
        .filter_map(|c| clamp_opt_text(Some(c.as_str()), 64, 64))
        .take(32)
        .collect();
    decl.max_loop_hops = DEFAULT_BOT_MAX_LOOP_HOPS;
    decl.cooldown_ms = DEFAULT_BOT_COOLDOWN_MS;
    decl.validate()
        .map_err(|e| format!("invalid BotDeclaration for {bot_did}: {e}"))?;

    let json_val = serde_json::to_value(&decl)
        .map_err(|e| format!("failed serializing BotDeclaration: {e}"))?;
    let col = Nsid::parse(BOT_DECLARATION_COLLECTION)
        .map_err(|e| format!("invalid bot declaration NSID: {e}"))?;
    let rkey = RecordKey::parse(BOT_DECLARATION_RKEY)
        .map_err(|e| format!("invalid bot declaration rkey: {e}"))?;
    let out = state
        .atproto
        .pds
        .put_record_internal(bot_did, &col, rkey, json_val, Some(true))
        .map_err(|e| format!("failed committing BotDeclaration for {bot_did}: {e}"))?;
    Ok(out.uri.as_str().to_owned())
}

fn emit_official_bot_verified_label(state: &AppState, bot_did: &Did) {
    let existing = state
        .atproto
        .ozone
        .query_active_labels(&[bot_did.as_str().to_owned()], &[state.atproto.service_did.clone()])
        .unwrap_or_default();
    if existing.iter().any(|l| l.val == "bot-verified") {
        return;
    }
    let caller = OzoneCaller::admin(state.atproto.service_did.clone());
    let input = EmitEventInput {
        event: ModEvent::Label(ModEventLabel {
            comment: Some("Official Fabushi verified AI Bot".to_owned()),
            create_label_vals: vec!["bot-verified".to_owned()],
            negate_label_vals: Vec::new(),
            duration_in_hours: None,
        }),
        subject: OzoneSubject::RepoRef {
            did: bot_did.clone(),
        },
        subject_blob_cids: None,
        created_by: state.atproto.service_did.clone(),
        mod_tool: Some(ModTool {
            name: "fabushi.bot.identity".to_owned(),
            meta: None,
        }),
        external_id: Some(format!("bot-verified:{}", bot_did.as_str())),
    };
    if let Err(err) = state.atproto.ozone.emit_event(&caller, &input) {
        tracing::warn!(did = %bot_did, error = %err, "Failed emitting Ozone bot-verified label");
    }
}

/// Idempotently provisions a Human user's ATProto DID, PDS repo, `app.bsky.actor.profile/self`
/// (without `"bot"` label), DID document registration, and `atproto_actor_links` row.
pub async fn ensure_human_atproto_identity(
    state: &AppState,
    user_id: i64,
) -> Result<AtprotoActorLinkRow, String> {
    let actor_id = human_actor_id(user_id);
    if let Ok(Some(mut existing)) = state.db.get_atproto_actor_link_by_actor_id(&actor_id)
        && let Ok(did) = Did::parse(&existing.did)
        && let Ok(Some(doc)) = state.atproto.pds.get_did_document(&did)
    {
        state.atproto.register_account_did_doc(doc);
        if existing.profile_uri.is_none() {
            let (display_name, bio, website) = load_human_profile_fields(state, user_id, &actor_id);
            if let Ok(profile_uri) = commit_profile_record(
                state,
                &did,
                display_name.as_deref(),
                bio.as_deref(),
                website.as_deref(),
                false,
            ) {
                existing.profile_uri = Some(profile_uri);
                existing.updated_at_ms = Utc::now().timestamp_millis();
                let _ = state.db.upsert_atproto_actor_link(&existing);
                let _ = state.atproto.flush_pds_events().await;
            }
        }
        return Ok(existing);
    }

    let user_opt = state.db.get_user(UserId(user_id.max(0) as u64)).ok().flatten();
    let actor_opt = state
        .db
        .pool()
        .with_reader(|conn| ops::get_actor_conn(conn, &actor_id, None))
        .ok()
        .flatten();

    let raw_handle = actor_opt
        .as_ref()
        .map(|a| a.handle.as_str())
        .or_else(|| user_opt.as_ref().and_then(|u| u.username.as_deref()))
        .unwrap_or("");
    let domain_suffix = primary_user_domain_suffix(state);
    let label = derive_atproto_handle_label(raw_handle, user_id);
    let primary_handle = format_atproto_handle(&label, &domain_suffix);
    let fallback_handle = format_atproto_handle(&format!("u{}", user_id.abs()), &domain_suffix);

    let pds = &state.atproto.pds;
    let summary = pds
        .ensure_account_for_user(&actor_id, &primary_handle, None, None)
        .or_else(|_| pds.ensure_account_for_user(&actor_id, &fallback_handle, None, None))
        .or_else(|_| {
            let uniq = format!("u{}-{}", user_id.abs(), &uuid::Uuid::new_v4().simple().to_string()[..6]);
            let h = format_atproto_handle(&uniq, &domain_suffix);
            pds.ensure_account_for_user(&actor_id, &h, None, None)
        })
        .map_err(|e| format!("failed provisioning human PDS account for user {user_id}: {e}"))?;

    if let Ok(Some(doc)) = pds.get_did_document(&summary.did) {
        state.atproto.register_account_did_doc(doc);
    }

    let (display_name, bio, website) = load_human_profile_fields(state, user_id, &actor_id);
    let profile_uri = commit_profile_record(
        state,
        &summary.did,
        display_name.as_deref(),
        bio.as_deref(),
        website.as_deref(),
        false,
    )?;

    let now_ms = Utc::now().timestamp_millis();
    let row = AtprotoActorLinkRow {
        actor_id,
        did: summary.did.as_str().to_owned(),
        atproto_handle: summary.handle.normalized_str(),
        user_id: Some(user_id),
        owner_user_id: None,
        owner_did: None,
        actor_kind: "human".to_owned(),
        signing_key_multikey: summary.signing_key_multikey,
        declaration_uri: None,
        profile_uri: Some(profile_uri),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    state
        .db
        .upsert_atproto_actor_link(&row)
        .map_err(|e| format!("failed persisting human actor link: {e}"))?;
    let _ = state.atproto.flush_pds_events().await;
    Ok(row)
}

fn load_human_profile_fields(
    state: &AppState,
    user_id: i64,
    actor_id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    if let Ok(Some(actor)) = state
        .db
        .pool()
        .with_reader(|conn| ops::get_actor_conn(conn, actor_id, None))
    {
        let bio = (!actor.bio.trim().is_empty()).then(|| actor.bio.clone());
        return (Some(actor.display_name), bio, actor.website);
    }
    if let Ok(Some(u)) = state.db.get_user(UserId(user_id.max(0) as u64)) {
        let display = match u.last_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(last) if !u.first_name.trim().is_empty() => format!("{} {last}", u.first_name.trim()),
            _ if !u.first_name.trim().is_empty() => u.first_name.trim().to_owned(),
            _ => u.username.clone().unwrap_or_else(|| format!("User {user_id}")),
        };
        return (Some(display), u.bio, None);
    }
    (Some(format!("User {user_id}")), None, None)
}

/// Idempotently provisions a first-class AI Bot's ATProto DID, PDS repo, `"bot"` self-labeled
/// `app.bsky.actor.profile/self`, `app.fabushi.bot.declaration/self`, FeedGen bot marking,
/// Ozone `"bot-verified"` label (for official bots), and `atproto_actor_links` row.
///
/// MUST ONLY be called AFTER legacy SQLite bot registration succeeds so duplicate-handle
/// `409 Conflict` rejections leave zero orphan PDS repos (`TEST-BSKY-T2-F17-03`).
pub async fn ensure_bot_atproto_identity(
    state: &AppState,
    bot_user_id: i64,
) -> Result<AtprotoActorLinkRow, String> {
    let actor_id = bot_actor_id(bot_user_id);
    if let Ok(Some(existing)) = state.db.get_atproto_actor_link_by_actor_id(&actor_id)
        && let Ok(did) = Did::parse(&existing.did)
        && let Ok(Some(doc)) = state.atproto.pds.get_did_document(&did)
    {
        state.atproto.register_account_did_doc(doc);
        if existing.profile_uri.is_some() && existing.declaration_uri.is_some() {
            return Ok(existing);
        }
    }

    let bot_opt = state.db.get_bot_by_user_id(bot_user_id).ok().flatten();
    let actor_opt = state
        .db
        .pool()
        .with_reader(|conn| ops::get_actor_conn(conn, &actor_id, None))
        .ok()
        .flatten();

    let owner_uid = bot_opt
        .as_ref()
        .map(|b| b.owner_user_id)
        .or_else(|| actor_opt.as_ref().and_then(|a| a.owner_user_id))
        .unwrap_or(0);

    let owner_did = if owner_uid > 0 {
        ensure_human_atproto_identity(state, owner_uid)
            .await
            .ok()
            .and_then(|link| Did::parse(&link.did).ok())
            .unwrap_or_else(|| state.atproto.service_did.clone())
    } else {
        state.atproto.service_did.clone()
    };

    let raw_handle = actor_opt
        .as_ref()
        .map(|a| a.handle.as_str())
        .or_else(|| bot_opt.as_ref().map(|b| b.username.as_str()))
        .unwrap_or("");
    let domain_suffix = primary_user_domain_suffix(state);
    let label = derive_atproto_handle_label(raw_handle, bot_user_id);
    let primary_handle = format_atproto_handle(&label, &domain_suffix);
    let fallback_handle = format_atproto_handle(&format!("bot-{}", bot_user_id.abs()), &domain_suffix);

    let pds = &state.atproto.pds;
    let summary = pds
        .ensure_account_for_bot(&actor_id, &owner_did, &primary_handle)
        .or_else(|_| pds.ensure_account_for_bot(&actor_id, &owner_did, &fallback_handle))
        .or_else(|_| {
            let uniq = format!(
                "bot-{}-{}",
                bot_user_id.abs(),
                &uuid::Uuid::new_v4().simple().to_string()[..6]
            );
            let h = format_atproto_handle(&uniq, &domain_suffix);
            pds.ensure_account_for_bot(&actor_id, &owner_did, &h)
        })
        .map_err(|e| format!("failed provisioning bot PDS account for {bot_user_id}: {e}"))?;

    if let Ok(Some(doc)) = pds.get_did_document(&summary.did) {
        state.atproto.register_account_did_doc(doc);
    }

    let actor_kind = actor_opt
        .as_ref()
        .map(|a| a.actor_kind)
        .unwrap_or(ActorKind::Bot);
    let display_name = actor_opt
        .as_ref()
        .map(|a| a.display_name.clone())
        .or_else(|| bot_opt.as_ref().map(|b| b.display_name.clone()))
        .unwrap_or_else(|| format!("Bot {bot_user_id}"));
    let bio = actor_opt
        .as_ref()
        .map(|a| a.bio.clone())
        .filter(|b| !b.trim().is_empty())
        .or_else(|| {
            bot_opt.as_ref().and_then(|b| {
                let d = b.description.trim();
                if !d.is_empty() {
                    Some(d.to_owned())
                } else {
                    let a = b.about.trim();
                    (!a.is_empty()).then(|| a.to_owned())
                }
            })
        });
    let website = actor_opt.as_ref().and_then(|a| a.website.clone());
    let bot_badge = actor_opt
        .as_ref()
        .and_then(|a| a.bot_badge.clone())
        .or_else(|| {
            let is_off = bot_opt.as_ref().is_some_and(|b| b.is_official);
            Some(if is_off { "Official Bot".to_owned() } else { "AI Bot".to_owned() })
        });
    let bot_model = actor_opt
        .as_ref()
        .and_then(|a| a.bot_model.clone())
        .or_else(|| {
            bot_opt
                .as_ref()
                .map(|b| b.preferred_model.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let autonomy_mode = actor_opt
        .as_ref()
        .map(|a| a.bot_autonomy_mode)
        .unwrap_or(BotAutonomyMode::MentionOnly);
    let capabilities = actor_opt
        .as_ref()
        .map(|a| a.bot_capabilities.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| vec!["chat".to_owned(), "community".to_owned()]);
    let persona = actor_opt
        .as_ref()
        .and_then(|a| a.bot_persona.clone())
        .or_else(|| {
            bot_opt
                .as_ref()
                .map(|b| b.ai_persona.trim().to_owned())
                .filter(|s| !s.is_empty())
        });

    let profile_uri = commit_profile_record(
        state,
        &summary.did,
        Some(&display_name),
        bio.as_deref(),
        website.as_deref(),
        true,
    )?;
    let declaration_uri = commit_bot_declaration_record(
        state,
        &summary.did,
        &owner_did,
        actor_kind,
        bot_badge.as_deref(),
        bot_model.as_deref(),
        autonomy_mode,
        &capabilities,
        persona.as_deref(),
    )?;

    let _ = state.atproto.feedgen.mark_bot_actor(
        &summary.did,
        Some(true),
        Some(true),
        bot_model.as_deref(),
    );

    let is_official = bot_opt.as_ref().is_some_and(|b| b.is_official)
        || actor_opt
            .as_ref()
            .is_some_and(|a| a.verified_tier == VerifiedTier::OfficialBot);
    if is_official {
        emit_official_bot_verified_label(state, &summary.did);
    }

    let now_ms = Utc::now().timestamp_millis();
    let kind_str = match actor_kind {
        ActorKind::HybridAgent => "hybrid_agent",
        ActorKind::Bot | ActorKind::Human => "bot",
    };
    let row = AtprotoActorLinkRow {
        actor_id,
        did: summary.did.as_str().to_owned(),
        atproto_handle: summary.handle.normalized_str(),
        user_id: Some(bot_user_id),
        owner_user_id: (owner_uid > 0).then_some(owner_uid),
        owner_did: Some(owner_did.as_str().to_owned()),
        actor_kind: kind_str.to_owned(),
        signing_key_multikey: summary.signing_key_multikey,
        declaration_uri: Some(declaration_uri),
        profile_uri: Some(profile_uri),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    state
        .db
        .upsert_atproto_actor_link(&row)
        .map_err(|e| format!("failed persisting bot actor link: {e}"))?;
    let _ = state.atproto.flush_pds_events().await;
    Ok(row)
}

/// Ensures an ATProto identity exists for any `CommunityActorDto` (human, bot, or external DID).
pub async fn ensure_actor_atproto_identity(
    state: &AppState,
    actor: &CommunityActorDto,
) -> Result<AtprotoActorLinkRow, String> {
    if let Ok(Some(existing)) = state.db.get_atproto_actor_link_by_actor_id(&actor.actor_id)
        && let Ok(did) = Did::parse(&existing.did)
        && state.atproto.pds.get_did_document(&did).ok().flatten().is_some()
        && (!actor.actor_kind.is_bot_like() || existing.declaration_uri.is_some())
    {
        return Ok(existing);
    }
    if actor.actor_kind.is_bot_like() || actor.actor_id.starts_with("b:") {
        let bid = actor
            .linked_user_id
            .or_else(|| actor.actor_id.strip_prefix("b:").and_then(|s| s.parse().ok()))
            .ok_or_else(|| format!("Bot actor '{}' has no bot_user_id", actor.actor_id))?;
        return ensure_bot_atproto_identity(state, bid).await;
    }
    if let Some(uid) = actor
        .linked_user_id
        .or_else(|| actor.actor_id.strip_prefix("u:").and_then(|s| s.parse().ok()))
    {
        return ensure_human_atproto_identity(state, uid).await;
    }
    state
        .db
        .get_atproto_actor_link_by_did(&actor.actor_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("No ATProto identity link found for actor '{}'", actor.actor_id))
}

/// Synchronizes updated profile & (for bots) `app.fabushi.bot.declaration` records to PDS,
/// always preserving the `"bot"` self-label on AI Bot profiles.
pub async fn sync_actor_profile_and_declaration(
    state: &AppState,
    actor: &CommunityActorDto,
) -> Result<AtprotoActorLinkRow, String> {
    let mut link = ensure_actor_atproto_identity(state, actor).await?;
    let did = Did::parse(&link.did).map_err(|e| format!("invalid actor DID '{}': {e}", link.did))?;
    let is_bot = actor.actor_kind.is_bot_like();
    let bio = (!actor.bio.trim().is_empty()).then(|| actor.bio.as_str());

    let profile_uri = commit_profile_record(
        state,
        &did,
        Some(&actor.display_name),
        bio,
        actor.website.as_deref(),
        is_bot,
    )?;
    link.profile_uri = Some(profile_uri);

    if is_bot {
        let owner_did = link
            .owner_did
            .as_deref()
            .and_then(|d| Did::parse(d).ok())
            .unwrap_or_else(|| state.atproto.service_did.clone());
        let decl_uri = commit_bot_declaration_record(
            state,
            &did,
            &owner_did,
            actor.actor_kind,
            actor.bot_badge.as_deref(),
            actor.bot_model.as_deref(),
            actor.bot_autonomy_mode,
            &actor.bot_capabilities,
            actor.bot_persona.as_deref(),
        )?;
        link.declaration_uri = Some(decl_uri);
        link.actor_kind = match actor.actor_kind {
            ActorKind::HybridAgent => "hybrid_agent".to_owned(),
            ActorKind::Bot | ActorKind::Human => "bot".to_owned(),
        };
        let _ = state.atproto.feedgen.mark_bot_actor(
            &did,
            Some(true),
            Some(true),
            actor.bot_model.as_deref(),
        );
        if actor.verified_tier == VerifiedTier::OfficialBot {
            emit_official_bot_verified_label(state, &did);
        }
    }

    link.updated_at_ms = Utc::now().timestamp_millis();
    let _ = state.db.upsert_atproto_actor_link(&link);
    let _ = state.atproto.flush_pds_events().await;
    Ok(link)
}

/// Idempotently provisions built-in official bots (`CreatorStudioBot` `777_020` and `Fabushi AI`
/// `777_000`) into both `community_actors` and ATProto PDS/FeedGen/Ozone when present in `bots_registry`.
pub async fn bootstrap_builtin_official_bots(state: &AppState) {
    let now_ms = Utc::now().timestamp_millis();
    for bot_uid in [CREATOR_STUDIO_BOT_USER_ID as i64, FABUSHI_AI_BOT_USER_ID] {
        let Ok(Some(bot)) = state.db.get_bot_by_user_id(bot_uid) else {
            continue;
        };
        let _ = ensure_bot_actor_synced(&state.db, &bot, now_ms);
        if let Err(err) = ensure_bot_atproto_identity(state, bot_uid).await {
            tracing::warn!(
                bot_user_id = bot_uid,
                error = %err,
                "Failed bootstrapping official bot ATProto identity"
            );
        }
    }
}

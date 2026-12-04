use crate::db::schema::UserRecord;
use crate::db::ServerDatabase;
use crate::server::AppState;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::contracts::{PrivacyExceptionsDto, UserPrivacySettingsDto, UserProfileDto};
use serde_json::Value;

pub type PrivacyExceptions = PrivacyExceptionsDto;
pub type ExtendedPrivacySettings = UserPrivacySettingsDto;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyCategory {
    Phone,
    PhoneDiscovery,
    LastSeen,
    Photo,
    Forwards,
    Calls,
    P2pCalls,
    Groups,
    VoiceMessages,
    Bio,
    Birthday,
    Gifts,
    SavedMusic,
    Messages,
}

impl PrivacyCategory {
    pub fn key(self) -> &'static str {
        match self {
            Self::Phone => "phone_privacy",
            Self::PhoneDiscovery => "phone_discovery_privacy",
            Self::LastSeen => "last_seen_privacy",
            Self::Photo => "photo_privacy",
            Self::Forwards => "forwards_privacy",
            Self::Calls => "calls_privacy",
            Self::P2pCalls => "p2p_calls_privacy",
            Self::Groups => "groups_privacy",
            Self::VoiceMessages => "voice_messages_privacy",
            Self::Bio => "bio_privacy",
            Self::Birthday => "birthday_privacy",
            Self::Gifts => "gifts_privacy",
            Self::SavedMusic => "saved_music_privacy",
            Self::Messages => "messages_privacy",
        }
    }

    pub fn rule_value<'a>(self, s: &'a ExtendedPrivacySettings) -> &'a str {
        match self {
            Self::Phone => &s.phone_privacy,
            Self::PhoneDiscovery => &s.phone_discovery_privacy,
            Self::LastSeen => &s.last_seen_privacy,
            Self::Photo => &s.photo_privacy,
            Self::Forwards => &s.forwards_privacy,
            Self::Calls => &s.calls_privacy,
            Self::P2pCalls => s.p2p_calls_privacy.as_deref().unwrap_or(&s.p2p_mode),
            Self::Groups => &s.groups_privacy,
            Self::VoiceMessages => &s.voice_messages_privacy,
            Self::Bio => &s.bio_privacy,
            Self::Birthday => &s.birthday_privacy,
            Self::Gifts => &s.gifts_privacy,
            Self::SavedMusic => &s.saved_music_privacy,
            Self::Messages => &s.messages_privacy,
        }
    }
}

pub fn get_extended_privacy(db: &ServerDatabase, user_id: UserId) -> ExtendedPrivacySettings {
    let mut parsed: ExtendedPrivacySettings = db
        .get_user_privacy_raw_json(user_id)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if parsed.p2p_calls_privacy.is_none() {
        parsed.p2p_calls_privacy = Some(parsed.p2p_mode.clone());
    }
    match db.get_user_membership(user_id) {
        Ok(membership) if membership.is_active => {
            parsed.is_premium = true;
            let now_ms = chrono::Utc::now().timestamp_millis();
            let remaining_months = match membership.expires_at_ms {
                Some(exp_ms) if exp_ms > now_ms => {
                    const MONTH_MS: i64 = 30 * 86_400_000;
                    let remaining_ms = exp_ms.saturating_sub(now_ms);
                    let whole = (remaining_ms + MONTH_MS - 1) / MONTH_MS;
                    whole.clamp(1, u32::MAX as i64) as u32
                }
                _ => parsed.premium_months.max(1),
            };
            parsed.premium_months = remaining_months;
        }
        _ => {
            parsed.is_premium = false;
            parsed.premium_months = 0;
        }
    }
    parsed
}

pub fn save_extended_privacy(
    db: &ServerDatabase,
    user_id: UserId,
    settings: &ExtendedPrivacySettings,
) -> gpui_telegram_core::error::Result<ExtendedPrivacySettings> {
    let mut normalized = settings.clone();
    if let Some(ref p2p) = normalized.p2p_calls_privacy {
        normalized.p2p_mode = p2p.clone();
    } else {
        normalized.p2p_calls_privacy = Some(normalized.p2p_mode.clone());
    }
    let raw = serde_json::to_string(&normalized)
        .map_err(|e| gpui_telegram_core::error::TelegramError::Validation(e.to_string()))?;
    db.save_user_privacy_raw_json(user_id, &raw)?;
    Ok(normalized)
}

const PRIVACY_SCOPE_KEYS: &[&str] = &[
    "phone_privacy",
    "phone_discovery_privacy",
    "last_seen_privacy",
    "photo_privacy",
    "forwards_privacy",
    "calls_privacy",
    "p2p_calls_privacy",
    "p2p_mode",
    "groups_privacy",
    "voice_messages_privacy",
    "bio_privacy",
    "birthday_privacy",
    "gifts_privacy",
    "saved_music_privacy",
    "messages_privacy",
];

fn is_valid_privacy_scope(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "everybody"
            | "everyone"
            | "all"
            | "public"
            | "contacts"
            | "my_contacts"
            | "my contacts"
            | "nobody"
            | "none"
            | "private"
            | "never"
            | "always"
            | "premium"
            | "contacts_and_premium"
            | "contacts and premium"
            | "contacts_or_premium"
    )
}

pub fn validate_privacy_patch(patch: &Value) -> std::result::Result<(), String> {
    let Some(obj) = patch.as_object() else {
        return Ok(());
    };
    for &key in PRIVACY_SCOPE_KEYS {
        if let Some(val) = obj.get(key) {
            if val.is_null() && key == "p2p_calls_privacy" {
                continue;
            }
            let Some(s) = val.as_str() else {
                return Err(format!("Privacy field '{key}' must be a valid visibility scope string"));
            };
            if !is_valid_privacy_scope(s) {
                return Err(format!("Invalid privacy visibility scope '{s}' for '{key}'"));
            }
        }
    }
    Ok(())
}

pub fn merge_privacy_patch(current: &mut ExtendedPrivacySettings, patch: &Value) {
    let preserved_is_premium = current.is_premium;
    let preserved_premium_months = current.premium_months;

    let mut base_val = serde_json::to_value(&*current).unwrap_or_else(|_| Value::Object(Default::default()));
    if let (Some(dst), Some(src)) = (base_val.as_object_mut(), patch.as_object()) {
        for (k, v) in src {
            if k == "exceptions" {
                if let Some(exc_obj) = v.as_object() {
                    let dst_exc = dst
                        .entry("exceptions".to_string())
                        .or_insert_with(|| Value::Object(Default::default()));
                    if let Some(d_map) = dst_exc.as_object_mut() {
                        for (ek, ev) in exc_obj {
                            d_map.insert(ek.clone(), ev.clone());
                        }
                    }
                }
            } else {
                // Support legacy notify_* alias keys cleanly without creating duplicate fields
                let canonical_key = match k.as_str() {
                    "notify_private_chats" => "notifications_private",
                    "notify_groups" => "notifications_groups",
                    "notify_channels" => "notifications_channels",
                    "notify_sound" => "notifications_sound",
                    other => other,
                };
                if matches!(canonical_key, "is_premium" | "premium_months") {
                    continue;
                }
                dst.insert(canonical_key.to_string(), v.clone());
                if canonical_key == "p2p_calls_privacy" {
                    dst.insert("p2p_mode".to_string(), v.clone());
                } else if canonical_key == "p2p_mode" {
                    dst.insert("p2p_calls_privacy".to_string(), v.clone());
                }
            }
        }
    }
    if let Ok(mut updated) = serde_json::from_value::<ExtendedPrivacySettings>(base_val) {
        updated.is_premium = preserved_is_premium;
        updated.premium_months = preserved_premium_months;
        *current = updated;
    }
}

fn evaluate_single_direction(
    db: &ServerDatabase,
    target: UserId,
    viewer: UserId,
    category: PrivacyCategory,
) -> bool {
    if viewer == target {
        return true;
    }
    if db.is_user_blocked(target, viewer).unwrap_or(false)
        || db.is_user_blocked(viewer, target).unwrap_or(false)
    {
        return false;
    }
    let settings = get_extended_privacy(db, target);
    if category == PrivacyCategory::Calls && !settings.accept_calls {
        return false;
    }
    if let Some(exc) = settings.exceptions.get(category.key()) {
        if exc.deny_user_ids.contains(&viewer.0) {
            return false;
        }
        if exc.allow_user_ids.contains(&viewer.0) {
            return true;
        }
    }
    match category.rule_value(&settings).trim().to_ascii_lowercase().as_str() {
        "everybody" | "everyone" | "all" | "public" | "always" => true,
        "contacts" | "my_contacts" | "my contacts" => db.is_user_contact(target, viewer).unwrap_or(false),
        "nobody" | "none" | "private" | "never" => false,
        _ => false,
    }
}

pub fn evaluate_privacy_rule(
    db: &ServerDatabase,
    target: UserId,
    viewer: UserId,
    category: PrivacyCategory,
) -> bool {
    if viewer == target {
        return true;
    }
    let allowed = evaluate_single_direction(db, target, viewer, category);
    if !allowed {
        return false;
    }
    if category == PrivacyCategory::LastSeen {
        // Upstream reciprocity: if viewer hides their own last_seen from target, viewer cannot see target's exact online/last_seen.
        return evaluate_single_direction(db, viewer, target, PrivacyCategory::LastSeen);
    }
    true
}

pub fn bucket_last_seen_status(last_seen_ms: Option<i64>, now_ms: i64) -> &'static str {
    let Some(ts) = last_seen_ms else {
        return "recently";
    };
    let age_ms = (now_ms - ts).max(0);
    const THREE_DAYS_MS: i64 = 3 * 86_400_000;
    const SEVEN_DAYS_MS: i64 = 7 * 86_400_000;
    const THIRTY_DAYS_MS: i64 = 30 * 86_400_000;
    if age_ms <= THREE_DAYS_MS {
        "recently"
    } else if age_ms <= SEVEN_DAYS_MS {
        "within_week"
    } else if age_ms <= THIRTY_DAYS_MS {
        "within_month"
    } else {
        "long_time_ago"
    }
}

pub fn redact_user_profile_for_viewer(
    state: &AppState,
    target: &UserRecord,
    viewer: Option<UserId>,
) -> UserProfileDto {
    let emoji_status = state.db.get_user_emoji_status(target.user_id).ok().flatten();
    let online = state.gateway_hub.user_connection_count(target.user_id) > 0;
    let ext = get_extended_privacy(&state.db, target.user_id);
    let true_last_seen_ms = state
        .db
        .get_user_last_seen_ms(target.user_id)
        .ok()
        .flatten()
        .or(Some(target.updated_at_ms));
    let now_ms = chrono::Utc::now().timestamp_millis();

    let Some(v) = viewer.filter(|&uid| uid != target.user_id) else {
        return UserProfileDto {
            user_id: target.user_id.raw(),
            username: target.username.clone(),
            first_name: target.first_name.clone(),
            last_name: target.last_name.clone(),
            bio: target.bio.clone(),
            phone: target.phone.clone(),
            avatar_media_id: target.profile_photo_file_id.clone(),
            photo_file_id: target.profile_photo_file_id.clone(),
            emoji_status,
            is_bot: target.is_bot,
            is_verified: target.is_verified,
            is_premium: ext.is_premium,
            status: if online { "online".into() } else { "offline".into() },
            last_seen_ms: true_last_seen_ms,
        };
    };

    let show_phone = evaluate_privacy_rule(&state.db, target.user_id, v, PrivacyCategory::Phone);
    let show_bio = evaluate_privacy_rule(&state.db, target.user_id, v, PrivacyCategory::Bio);
    let show_photo = evaluate_privacy_rule(&state.db, target.user_id, v, PrivacyCategory::Photo);
    let show_last_seen = evaluate_privacy_rule(&state.db, target.user_id, v, PrivacyCategory::LastSeen);

    let (status, last_seen_ms) = if target.is_bot {
        ("online".to_string(), true_last_seen_ms)
    } else if show_last_seen {
        (if online { "online".into() } else { "offline".into() }, true_last_seen_ms)
    } else {
        (bucket_last_seen_status(true_last_seen_ms, now_ms).to_string(), None)
    };

    UserProfileDto {
        user_id: target.user_id.raw(),
        username: target.username.clone(),
        first_name: target.first_name.clone(),
        last_name: target.last_name.clone(),
        bio: if show_bio { target.bio.clone() } else { None },
        phone: if show_phone { target.phone.clone() } else { None },
        avatar_media_id: if show_photo { target.profile_photo_file_id.clone() } else { None },
        photo_file_id: if show_photo { target.profile_photo_file_id.clone() } else { None },
        emoji_status,
        is_bot: target.is_bot,
        is_verified: target.is_verified,
        is_premium: ext.is_premium,
        status,
        last_seen_ms,
    }
}

#[cfg(test)]
mod privacy_premium_lockdown_tests {
    use super::*;
    use crate::db::schema::OrderRecord;
    use serde_json::json;

    #[test]
    fn test_merge_privacy_patch_strips_is_premium_and_premium_months_preserving_other_fields() {
        let mut settings = ExtendedPrivacySettings::default();
        assert!(!settings.is_premium);
        assert_eq!(settings.premium_months, 0);

        let patch = json!({
            "is_premium": true,
            "premium_months": 12,
            "phone_privacy": "Nobody",
            "ttl_months": 6,
            "notify_sound": false,
            "p2p_calls_privacy": "Contacts"
        });
        merge_privacy_patch(&mut settings, &patch);

        assert!(!settings.is_premium, "is_premium must never be user-writable");
        assert_eq!(settings.premium_months, 0, "premium_months must never be user-writable");
        assert_eq!(settings.phone_privacy, "Nobody");
        assert_eq!(settings.ttl_months, 6);
        assert!(!settings.notifications_sound);
        assert_eq!(settings.p2p_mode, "Contacts");

        // Also ensure pre-existing authoritative server premium values cannot be overwritten by patch
        settings.is_premium = true;
        settings.premium_months = 3;
        merge_privacy_patch(
            &mut settings,
            &json!({ "is_premium": false, "premium_months": 99, "bio_privacy": "Contacts" }),
        );
        assert!(settings.is_premium);
        assert_eq!(settings.premium_months, 3);
        assert_eq!(settings.bio_privacy, "Contacts");
    }

    #[test]
    fn test_get_extended_privacy_reconciles_premium_from_authoritative_membership() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let now_ms = chrono::Utc::now().timestamp_millis();
        let uid = UserId(7001);
        db.create_user(&UserRecord {
            user_id: uid,
            username: Some("priv_user".into()),
            phone: None,
            first_name: "Priv".into(),
            last_name: None,
            bio: None,
            profile_photo_file_id: None,
            password_hash: Some("hash".into()),
            is_bot: false,
            is_verified: false,
            is_support: false,
            is_scam: false,
            is_fake: false,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .expect("create user");

        // Even if raw stored settings JSON has forged is_premium=true, get_extended_privacy forces false/0
        db.save_user_privacy_raw_json(
            uid,
            &json!({ "is_premium": true, "premium_months": 12, "phone_privacy": "Nobody" })
                .to_string(),
        )
        .expect("save raw json");
        let reconciled = get_extended_privacy(&db, uid);
        assert!(!reconciled.is_premium);
        assert_eq!(reconciled.premium_months, 0);
        assert_eq!(reconciled.phone_privacy, "Nobody");

        // After legitimate paid membership fulfillment, get_extended_privacy reflects authoritative status
        let order = OrderRecord {
            order_id: "PRIV_ORD_1".into(),
            user_id: uid,
            username: "priv_user".into(),
            plan: "quarterly".into(),
            amount: "63.00".into(),
            original_amount: Some("63.00".into()),
            is_admin_order: false,
            status: "PENDING".into(),
            platform: "app".into(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        db.create_order(&order).expect("create order");
        db.fulfill_order_membership("PRIV_ORD_1", Some("TRADE_PRIV_1"))
            .expect("fulfill membership");

        let active = get_extended_privacy(&db, uid);
        assert!(active.is_premium);
        assert!(active.premium_months >= 3, "quarterly plan should report >= 3 months");
    }
}

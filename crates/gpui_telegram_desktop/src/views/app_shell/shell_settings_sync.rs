//! Settings truth synchronization, preference hydration, privacy rules, and local storage cleanup.

use std::collections::HashMap;
use std::path::Path;

use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
use gpui_telegram_client::net::{WalletBalanceDto, WalletTransactionDto};
use gpui_telegram_proto::contracts::auth::UserPrivacySettingsDto;
use gpui_telegram_proto::contracts::chats::ChatFolderDto;

use crate::i18n::tr_str;
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::boxes::edit_privacy_box::PrivacyRuleOption;
use crate::views::nav_rail::NavFolderItem;
use crate::views::settings::sections::SettingsVaultAction;
use crate::views::settings::sections::settings_active_sessions::SessionRowData;
use crate::views::settings::sections::settings_blocked_peers::BlockedPeerItem;
use crate::views::settings::sections::settings_credits::StarsTransaction;
use crate::views::settings::sections::settings_folders::ChatFolderItem;
use crate::views::settings::sections::settings_notifications::BadgeCountType;
use crate::views::shell::AppShell;

pub(crate) fn format_ms_human(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| ms.to_string())
}

fn is_persistent_store_file(path: &Path) -> bool {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    fname == "session.json"
        || fname == "preferences.json"
        || fname.ends_with(".db")
        || fname.ends_with(".db-wal")
        || fname.ends_with(".db-shm")
        || fname.ends_with(".sqlite")
        || fname.ends_with(".sqlite-wal")
        || fname.ends_with(".sqlite-shm")
        || fname.starts_with("localstorage")
}

/// Scans cached media files under `dir` into the 6 local-storage byte slots.
pub fn scan_local_cache_bytes_by_category(dir: &Path) -> [u64; 6] {
    let mut slots = [0_u64; 6];
    fn visit(path: &Path, slots: &mut [u64; 6]) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                visit(&p, slots);
                continue;
            }
            if is_persistent_store_file(&p) {
                continue;
            }
            let len = meta.len();
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match ext.as_str() {
                "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" => slots[0] += len,
                "mp4" | "mov" | "mkv" | "webm" | "avi" => slots[1] += len,
                "ogg" | "opus" | "mp3" | "wav" | "m4a" | "flac" => slots[3] += len,
                "tgs" | "lottie" | "svg" => slots[4] += len,
                "tmp" | "cache" | "bin" => slots[5] += len,
                _ => slots[2] += len,
            }
        }
    }
    visit(dir, &mut slots);
    slots
}

/// Deletes removable cached media files under `dir` while preserving session/database state.
pub fn delete_cached_media_in_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            delete_cached_media_in_dir(&p);
            continue;
        }
        if is_persistent_store_file(&p) {
            continue;
        }
        let _ = std::fs::remove_file(&p);
    }
}

fn stable_session_hash(session_id: &str, idx: usize) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in session_id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    if h == 0 { (idx as u64) + 1 } else { h }
}

pub(crate) fn apply_folders_to_shell(
    shell: &mut AppShell,
    folders: &[ChatFolderDto],
    cx: &mut Context<AppShell>,
) {
    let (nav_folders, cfg_folders, avail_chats) = shell.sidebar.update(cx, |sb, sb_cx| {
        sb.set_custom_folders(folders.to_vec());
        let avail: Vec<(i64, String)> = sb
            .dialogs
            .iter()
            .map(|d| (d.id as i64, d.peer_name.clone()))
            .collect();
        let nav: Vec<NavFolderItem> = folders
            .iter()
            .map(|f| {
                let unread: u32 = sb
                    .dialogs
                    .iter()
                    .filter(|d| sb.dialog_matches_custom_folder(d, f))
                    .map(|d| sb.dialog_unread_contribution(d))
                    .sum();
                NavFolderItem {
                    folder_id: f.id as i32,
                    title: f.title.clone(),
                    icon_hint: f.emoticon.clone().unwrap_or_default(),
                    unread_badge: unread,
                    is_muted: f.exclude_muted,
                }
            })
            .collect();
        let cfg: Vec<ChatFolderItem> = folders
            .iter()
            .map(|f| {
                let matched_count = sb
                    .dialogs
                    .iter()
                    .filter(|d| sb.dialog_matches_custom_folder(d, f))
                    .count()
                    .max(f.include_chats.len());
                let unread: usize = sb
                    .dialogs
                    .iter()
                    .filter(|d| sb.dialog_matches_custom_folder(d, f))
                    .map(|d| sb.dialog_unread_contribution(d) as usize)
                    .sum();
                ChatFolderItem {
                    id: f.id as i32,
                    title: f.title.clone(),
                    icon_name: f.emoticon.clone().unwrap_or_else(|| "Folder".into()),
                    included_peers_count: matched_count,
                    excluded_peers_count: f.exclude_chats.len(),
                    unread_count: unread,
                    is_removed: false,
                }
            })
            .collect();
        sb_cx.notify();
        (nav, cfg, avail)
    });
    shell.nav_rail.update(cx, |r, _| r.set_folders(nav_folders));
    shell.settings_router.update(cx, |sr, scx| {
        let sf = sr.ensure_folders(scx);
        sf.update(scx, |sf, sf_cx| {
            sf.sync_folders(cfg_folders);
            sf.sync_folder_dtos(folders.to_vec(), avail_chats);
            sf_cx.notify();
        });
    });
}

pub(crate) fn privacy_category_to_exc_key(category: &str) -> &'static str {
    let low = category.to_ascii_lowercase();
    if low.contains("discovery") || category.contains("查找") {
        "phone_discovery_privacy"
    } else if low.contains("phone") || category.contains("手机") {
        "phone_privacy"
    } else if low.contains("last") || category.contains("上线") {
        "last_seen_privacy"
    } else if low.contains("photo") || category.contains("头像") {
        "photo_privacy"
    } else if low.contains("p2p") || category.contains("点对点") {
        "p2p_calls_privacy"
    } else if low.contains("call") || category.contains("通话") {
        "calls_privacy"
    } else if low.contains("forward") || category.contains("转发") {
        "forwards_privacy"
    } else if low.contains("voice") || category.contains("语音") {
        "voice_messages_privacy"
    } else if low.contains("bio") || category.contains("简介") {
        "bio_privacy"
    } else if low.contains("birth") || category.contains("生日") {
        "birthday_privacy"
    } else if low.contains("gift") || category.contains("礼物") {
        "gifts_privacy"
    } else if low.contains("music") || category.contains("音乐") {
        "saved_music_privacy"
    } else if low.contains("message") || category.contains("私信") {
        "messages_privacy"
    } else {
        "groups_privacy"
    }
}

pub(crate) fn apply_wallet_to_shell(
    shell: &mut AppShell,
    bal: &WalletBalanceDto,
    txs: &[WalletTransactionDto],
    cx: &mut Context<AppShell>,
) {
    let mapped: Vec<StarsTransaction> = txs
        .iter()
        .map(|t| StarsTransaction {
            id: t.tx_id.clone(),
            title: t.description.clone(),
            date: format_ms_human(t.created_at_ms),
            amount: t.amount_stars,
            is_outgoing: t.amount_stars < 0 || t.kind == "gift_sent",
        })
        .collect();
    let ledger: Vec<crate::views::openbot::CreditLedgerEntry> = txs
        .iter()
        .map(|t| crate::views::openbot::CreditLedgerEntry {
            id: t.tx_id.clone(),
            label: t.description.clone(),
            delta_credits: t.amount_stars,
            created_at: format_ms_human(t.created_at_ms),
        })
        .collect();
    let ton = bal.ton_nano as f64 / 1_000_000_000.0;
    let stars = bal.stars_balance.max(0) as u64;
    shell.settings_router.update(cx, |sr, scx| {
        let sc = sr.ensure_credits(scx);
        sc.update(scx, |sc, sc_cx| {
            sc.sync_wallet(stars, ton, mapped);
            sc_cx.notify();
        });
    });
    if let Some(ws) = shell.openbot_workspace.clone() {
        ws.update(cx, |w, wcx| {
            w.sync_wallet_credits(bal.stars_balance.max(0), ton, 0, ledger);
            wcx.notify();
        });
    }
}

impl AppShell {
    /// Clears local media cache files and updates local-storage metrics in settings.
    pub fn clear_local_cache_files(&mut self, cx: &mut Context<Self>) {
        let app_dir = self.preferences_dir.clone();
        delete_cached_media_in_dir(&app_dir);
        let slots = scan_local_cache_bytes_by_category(&app_dir);
        self.settings_router.update(cx, |sr, scx| {
            let ls = sr.ensure_local_storage(scx);
            ls.update(scx, |ls, ls_cx| {
                ls.sync_category_bytes(slots);
                ls_cx.notify();
            });
        });
        let lang = self.active_lang_id();
        self.show_non_chat_toast(
            tr_str(lang, "本地缓存已清理", "Local media cache cleared"),
            2200,
            cx,
        );
        cx.notify();
    }

    /// Builds the full cloud-synced `UserPrivacySettingsDto` snapshot from current settings & preferences.
    pub(crate) fn build_user_settings_dto(&self, cx: &Context<Self>) -> UserPrivacySettingsDto {
        let sr = self.settings_router.read(cx);
        let sp = sr.settings_privacy.as_ref().map(|e| e.read(cx));
        let gt = sr.settings_global_ttl.as_ref().map(|e| e.read(cx));
        let sn = sr.settings_notifications.as_ref().map(|e| e.read(cx));
        let sc = sr.settings_calls.as_ref().map(|e| e.read(cx));
        let notif_prefs = &self.preferences.notifications;
        let has_passcode = self
            .preferences
            .local_passcode_hash
            .as_deref()
            .is_some_and(|h| !h.is_empty());
        let is_premium = sr
            .settings_premium
            .as_ref()
            .is_some_and(|e| e.read(cx).is_premium_active)
            || sr
                .settings_main
                .as_ref()
                .is_some_and(|e| e.read(cx).profile.is_premium);
        UserPrivacySettingsDto {
            phone_privacy: sp.map_or_else(|| "Contacts".to_string(), |s| s.phone_privacy.clone()),
            phone_discovery_privacy: sp.map_or_else(
                || "Everybody".to_string(),
                |s| s.phone_discovery_privacy.clone(),
            ),
            last_seen_privacy: sp
                .map_or_else(|| "Everybody".to_string(), |s| s.last_seen_privacy.clone()),
            photo_privacy: sp.map_or_else(|| "Everybody".to_string(), |s| s.photo_privacy.clone()),
            calls_privacy: sp.map_or_else(|| "Contacts".to_string(), |s| s.calls_privacy.clone()),
            forwards_privacy: sp
                .map_or_else(|| "Everybody".to_string(), |s| s.forwards_privacy.clone()),
            groups_privacy: sp.map_or_else(|| "Contacts".to_string(), |s| s.groups_privacy.clone()),
            voice_messages_privacy: sp.map_or_else(
                || "Everybody".to_string(),
                |s| s.voice_messages_privacy.clone(),
            ),
            bio_privacy: sp.map_or_else(|| "Everybody".to_string(), |s| s.bio_privacy.clone()),
            birthday_privacy: sp
                .map_or_else(|| "Contacts".to_string(), |s| s.birthday_privacy.clone()),
            gifts_privacy: sp.map_or_else(|| "Everybody".to_string(), |s| s.gifts_privacy.clone()),
            saved_music_privacy: sp.map_or_else(
                || "Everybody".to_string(),
                |s| s.saved_music_privacy.clone(),
            ),
            messages_privacy: sp
                .map_or_else(|| "Everybody".to_string(), |s| s.messages_privacy.clone()),
            p2p_calls_privacy: Some(sp.map_or_else(
                || sc.map_or_else(|| "Contacts".to_string(), |s| s.p2p_mode.clone()),
                |s| s.p2p_calls_privacy.clone(),
            )),
            exceptions: sp.map_or_else(HashMap::new, |s| s.privacy_exceptions.clone()),
            hide_read_time: sp.is_some_and(|s| s.hide_read_time),
            birthday: sp.and_then(|s| s.birthday.clone()),
            ttl_months: sp.map_or(6, |s| s.ttl_months),
            global_ttl_seconds: gt
                .map(|s| s.current_ttl)
                .unwrap_or_else(|| sp.map_or(0, |s| s.global_ttl_seconds)),
            sensitive_content_enabled: sp.is_some_and(|s| s.sensitive_content_enabled),
            passcode_enabled: sp.map_or(has_passcode, |s| s.passcode_enabled),
            notifications_private: sn
                .map_or(notif_prefs.private_chats, |s| s.private_chats_enabled),
            notifications_groups: sn.map_or(notif_prefs.groups, |s| s.groups_enabled),
            notifications_channels: sn.map_or(notif_prefs.channels, |s| s.channels_enabled),
            notifications_sound: sn.map_or(notif_prefs.sound_enabled, |s| s.sound_enabled),
            include_muted_in_badge: sn.map_or(notif_prefs.include_muted_in_badge, |s| {
                s.include_muted_in_badge
            }),
            badge_count_messages: sn.map_or(notif_prefs.badge_count_messages, |s| {
                s.badge_count_type == BadgeCountType::CountMessages
            }),
            p2p_mode: sc.map_or_else(
                || sp.map_or_else(|| "Contacts".to_string(), |s| s.p2p_calls_privacy.clone()),
                |s| s.p2p_mode.clone(),
            ),
            accept_calls: sc.map_or(true, |s| s.accept_calls),
            is_premium,
            premium_months: sr
                .settings_premium
                .as_ref()
                .map_or(0, |e| e.read(cx).selected_months),
            connected_website_domains: self.preferences.connected_website_domains.clone(),
            business_configured_tools: self.preferences.business_configured_tools.clone(),
            shortcuts_enabled: self.preferences.shortcuts_enabled,
            shortcuts_filter: self.preferences.shortcuts_filter.clone(),
            folder_tags_enabled: self.preferences.folder_tags_enabled,
            ask_download_path: self.preferences.ask_download_path,
            download_path: self.preferences.download_path.clone(),
            auto_download_photos: self.preferences.auto_download.photos,
            auto_download_videos: self.preferences.auto_download.videos,
            auto_download_files: self.preferences.auto_download.files,
            auto_download_max_mb: self.preferences.auto_download.max_file_size_mb,
            max_cache_gb: self.preferences.max_cache_gb,
            retention_weeks: self.preferences.retention_weeks,
            power_saving_enabled: self.preferences.power_saving_enabled,
        }
    }

    /// Reads current settings state lazily from `SettingsRouter` / preferences and pushes to backend.
    pub fn push_user_settings_to_backend(&self, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.session_sync.session_token.is_none() {
            return;
        }
        let dto = self.build_user_settings_dto(cx);
        if let Some(fence) = self.capture_client_fence() {
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let _ = fence
                    .client
                    .save_my_settings_with_token(&fence.token, fence.client_epoch, &dto)
                    .await;
            })
            .detach();
        }
    }

    /// Applies an updated privacy rule option (preserving existing exceptions) and syncs to backend.
    pub fn apply_privacy_rule_update(
        &mut self,
        category: &str,
        rule: PrivacyRuleOption,
        cx: &mut Context<Self>,
    ) {
        let exc_key = privacy_category_to_exc_key(category);
        let (existing_allow, existing_deny) = self
            .settings_router
            .read(cx)
            .settings_privacy
            .as_ref()
            .and_then(|e| e.read(cx).privacy_exceptions.get(exc_key).cloned())
            .map(|ex| (ex.allow_user_ids, ex.deny_user_ids))
            .unwrap_or_default();
        self.apply_privacy_rule_extended_update(category, rule, existing_allow, existing_deny, cx);
    }

    /// Applies an updated privacy rule option AND per-contact Always/Never Allow exceptions across all 14 categories.
    pub fn apply_privacy_rule_extended_update(
        &mut self,
        category: &str,
        rule: PrivacyRuleOption,
        allow_user_ids: Vec<u64>,
        deny_user_ids: Vec<u64>,
        cx: &mut Context<Self>,
    ) {
        let label = match rule {
            PrivacyRuleOption::Everyone => "Everybody",
            PrivacyRuleOption::Contacts => "Contacts",
            PrivacyRuleOption::Nobody => "Nobody",
            PrivacyRuleOption::Premium => "Premium",
            PrivacyRuleOption::ChargeStars => "Paid (Stars)",
        }
        .to_string();
        let exc_key = privacy_category_to_exc_key(category);
        let sync_p2p = exc_key == "calls_privacy" || exc_key == "p2p_calls_privacy";
        self.settings_router.update(cx, |sr, scx| {
            let sp_ent = sr.ensure_privacy(scx);
            sp_ent.update(scx, |sp, sp_cx| {
                match exc_key {
                    "phone_privacy" => sp.phone_privacy = label.clone(),
                    "phone_discovery_privacy" => sp.phone_discovery_privacy = label.clone(),
                    "last_seen_privacy" => sp.last_seen_privacy = label.clone(),
                    "photo_privacy" => sp.photo_privacy = label.clone(),
                    "calls_privacy" => sp.calls_privacy = label.clone(),
                    "p2p_calls_privacy" => sp.p2p_calls_privacy = label.clone(),
                    "forwards_privacy" => sp.forwards_privacy = label.clone(),
                    "voice_messages_privacy" => sp.voice_messages_privacy = label.clone(),
                    "bio_privacy" => sp.bio_privacy = label.clone(),
                    "birthday_privacy" => sp.birthday_privacy = label.clone(),
                    "gifts_privacy" => sp.gifts_privacy = label.clone(),
                    "saved_music_privacy" => sp.saved_music_privacy = label.clone(),
                    "messages_privacy" => sp.messages_privacy = label.clone(),
                    _ => sp.groups_privacy = label.clone(),
                }
                if allow_user_ids.is_empty() && deny_user_ids.is_empty() {
                    sp.privacy_exceptions.remove(exc_key);
                } else {
                    sp.privacy_exceptions.insert(
                        exc_key.to_string(),
                        gpui_telegram_proto::contracts::PrivacyExceptionsDto {
                            allow_user_ids: allow_user_ids.clone(),
                            deny_user_ids: deny_user_ids.clone(),
                        },
                    );
                }
                sp_cx.notify();
            });
            if sync_p2p {
                let p2p = match rule {
                    PrivacyRuleOption::Everyone => "Everybody",
                    PrivacyRuleOption::Nobody => "Nobody",
                    _ => "Contacts",
                };
                let sc_ent = sr.ensure_calls(scx);
                sc_ent.update(scx, |sc, sc_cx| {
                    sc.p2p_mode = p2p.to_string();
                    sc_cx.notify();
                });
            }
        });
        self.push_user_settings_to_backend(cx);
        let lang = self.active_lang_id();
        self.show_non_chat_toast(
            tr_str(lang, "隐私规则已保存", "Privacy rule updated"),
            2000,
            cx,
        );
        cx.notify();
    }

    /// Scans local cache and fetches live profile, sessions, privacy, blocked peers, folders, proxies, and wallet.
    pub fn refresh_settings_truth(&mut self, cx: &mut Context<Self>) {
        let slots = scan_local_cache_bytes_by_category(&self.preferences_dir);
        self.settings_router.update(cx, |sr, scx| {
            let ls = sr.ensure_local_storage(scx);
            ls.update(scx, |ls, ls_cx| {
                ls.sync_category_bytes(slots);
                ls_cx.notify();
            });
        });

        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let start_proxy_op_gen = self.proxy_op_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let me_res = fence
                .client
                .get_my_profile_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let sessions_res = fence
                .client
                .list_sessions_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let twofa_res = fence
                .client
                .get_2fa_status_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let blocked_res = fence
                .client
                .list_blocked_users_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let my_settings_res = fence
                .client
                .get_my_settings_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let folders_res = fence
                .client
                .list_folders_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let proxies_res = fence
                .client
                .list_proxies_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let bal_res = fence
                .client
                .wallet_balance_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let txs_res = fence
                .client
                .wallet_transactions_with_token(&fence.token, fence.client_epoch)
                .await
                .unwrap_or_default();
            let passkeys_res = fence
                .client
                .list_passkeys_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let magpie_res = fence.client.hermes.magpie_state(&fence.token).await.ok();

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }

                let existing_chats_count = shell.sidebar.read(cx).dialogs.len();

                if let Some(me) = me_res {
                    let first = me.first_name.clone();
                    let last = me.last_name.clone().unwrap_or_default();
                    let full_name = format!("{} {}", first, last).trim().to_string();
                    let uname = me.username.clone().unwrap_or_default();
                    let phone = me.phone.clone().unwrap_or_default();
                    let bio = me.bio.clone().unwrap_or_default();
                    let display_name = if full_name.is_empty() {
                        if !uname.is_empty() {
                            uname.clone()
                        } else {
                            format!("User #{}", me.user_id)
                        }
                    } else {
                        full_name
                    };
                    if !uname.is_empty() {
                        shell.session_sync.username = Some(uname.clone());
                    }
                    let avatar_fid = me
                        .avatar_media_id
                        .clone()
                        .or_else(|| me.photo_file_id.clone())
                        .filter(|s| !s.trim().is_empty());
                    shell.session_sync.my_avatar_media_id = avatar_fid.clone();
                    let cached_avatar_path = avatar_fid
                        .as_deref()
                        .and_then(crate::views::stage::rich_meta::lookup_local_media_path)
                        .map(|p| p.display().to_string());
                    shell.settings_router.update(cx, |sr, scx| {
                        let sm = sr.ensure_main(scx);
                        sm.update(scx, |sm, sm_cx| {
                            sm.sync_profile(
                                display_name.clone(),
                                phone.clone(),
                                uname.clone(),
                                bio.clone(),
                                me.is_verified,
                                me.is_premium,
                            );
                            sm_cx.notify();
                        });
                        let si = sr.ensure_information(scx);
                        si.update(scx, |si, si_cx| {
                            si.sync_from_profile(
                                me.user_id,
                                first,
                                last,
                                uname,
                                phone.clone(),
                                bio,
                                me.is_premium,
                            );
                            si.sync_avatar(avatar_fid.clone(), cached_avatar_path.clone());
                            si_cx.notify();
                        });
                        let sprem = sr.ensure_premium(scx);
                        sprem.update(scx, |sprem, sprem_cx| {
                            sprem.is_premium_active = me.is_premium;
                            sprem_cx.notify();
                        });
                        let sbiz = sr.ensure_business(scx);
                        sbiz.update(scx, |biz, biz_cx| {
                            biz.business_active = me.is_premium;
                            biz_cx.notify();
                        });
                    });
                    if let (Some(fid), None) = (avatar_fid, cached_avatar_path) {
                        shell.spawn_authed_shell_fut(
                            cx,
                            move |f| {
                                let fid_req = fid.clone();
                                async move {
                                    let bytes = f
                                        .client
                                        .get_media_bytes_with_token(
                                            &f.token,
                                            f.client_epoch,
                                            &fid_req,
                                        )
                                        .await?;
                                    Ok::<_, gpui_telegram_client::HttpClientError>((fid_req, bytes))
                                }
                            },
                            |s, res, cx| {
                                if let Ok((fid, bytes)) = res {
                                    let cache_dir =
                                        std::env::temp_dir().join("fabushi_media_cache");
                                    let _ = std::fs::create_dir_all(&cache_dir);
                                    let safe: String = fid
                                        .chars()
                                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                                        .collect();
                                    let dest = cache_dir.join(format!("avatar_{safe}.img"));
                                    if std::fs::write(&dest, &bytes).is_ok() {
                                        crate::views::stage::rich_meta::register_local_media_path(
                                            &fid,
                                            dest.clone(),
                                        );
                                        let path_s = dest.display().to_string();
                                        let si = s
                                            .settings_router
                                            .update(cx, |r, rcx| r.ensure_information(rcx));
                                        si.update(cx, |si, sicx| {
                                            si.sync_avatar(Some(fid), Some(path_s));
                                            sicx.notify();
                                        });
                                        s.refresh_my_avatar_across_groups(cx);
                                    }
                                }
                            },
                        );
                    }
                    shell.main_menu_drawer.update(cx, |drawer, d_cx| {
                        if let Some(acc) = drawer
                            .accounts
                            .iter_mut()
                            .find(|a| a.account_id == drawer.active_account_id)
                        {
                            acc.display_name = display_name;
                            if !phone.is_empty() {
                                acc.phone = phone;
                            }
                            acc.is_premium = me.is_premium;
                        }
                        d_cx.notify();
                    });
                }

                if let Some(sessions) = sessions_res {
                    let count = sessions.len();
                    let mut ids_map = HashMap::new();
                    let rows: Vec<SessionRowData> = sessions
                        .into_iter()
                        .enumerate()
                        .map(|(idx, s)| {
                            let h = stable_session_hash(&s.session_id, idx);
                            ids_map.insert(h, s.session_id.clone());
                            SessionRowData {
                                hash: h,
                                app_name: "Fabushi Desktop".to_string(),
                                device_model: if s.device_name.is_empty() {
                                    "Desktop Session".to_string()
                                } else {
                                    s.device_name
                                },
                                platform: s.platform.unwrap_or_else(|| "macOS".to_string()),
                                ip: s.ip_address.unwrap_or_else(|| "127.0.0.1".to_string()),
                                location: if s.is_current {
                                    "Current Session".to_string()
                                } else {
                                    "Active".to_string()
                                },
                                is_current: s.is_current,
                            }
                        })
                        .collect();
                    shell.settings_router.update(cx, |sr, scx| {
                        let sas = sr.ensure_active_sessions(scx);
                        sas.update(scx, |sas, sas_cx| {
                            sas.sessions = rows;
                            sas.session_ids_by_hash = ids_map;
                            sas_cx.notify();
                        });
                        let sp = sr.ensure_privacy(scx);
                        sp.update(scx, |sp, sp_cx| {
                            sp.active_sessions_count = count;
                            sp_cx.notify();
                        });
                    });
                }

                if let Some(twofa) = twofa_res {
                    shell.settings_router.update(cx, |sr, scx| {
                        let sp = sr.ensure_privacy(scx);
                        sp.update(scx, |sp, sp_cx| {
                            sp.set_two_factor_enabled(twofa.has_password);
                            sp_cx.notify();
                        });
                    });
                }

                if let Some(blocked) = blocked_res {
                    let count = blocked.len();
                    let items: Vec<BlockedPeerItem> = blocked
                        .into_iter()
                        .map(|b| {
                            let full =
                                format!("{} {}", b.first_name, b.last_name.unwrap_or_default())
                                    .trim()
                                    .to_string();
                            let name = if !full.is_empty() {
                                full
                            } else if let Some(u) = b.username {
                                format!("@{}", u)
                            } else {
                                format!("User #{}", b.user_id)
                            };
                            BlockedPeerItem {
                                user_id: b.user_id,
                                name,
                                blocked_date: format_ms_human(b.blocked_at_ms),
                            }
                        })
                        .collect();
                    shell.settings_router.update(cx, |sr, scx| {
                        let sbp = sr.ensure_blocked_peers(scx);
                        sbp.update(scx, |sbp, sbp_cx| {
                            sbp.blocked_list = items;
                            sbp_cx.notify();
                        });
                        let sp = sr.ensure_privacy(scx);
                        sp.update(scx, |sp, sp_cx| {
                            sp.set_blocked_count(count);
                            sp_cx.notify();
                        });
                    });
                }

                if let Some(passkeys) = passkeys_res {
                    shell.sync_passkey_rows_to_settings(&passkeys, cx);
                }

                if let Some(cfg) = my_settings_res {
                    let inc_muted = cfg.include_muted_in_badge;
                    let cnt_msgs = cfg.badge_count_messages;
                    let local_passcode_enabled = shell.has_local_passcode_configured();
                    shell.preferences.notifications.private_chats = cfg.notifications_private;
                    shell.preferences.notifications.groups = cfg.notifications_groups;
                    shell.preferences.notifications.channels = cfg.notifications_channels;
                    shell.preferences.notifications.sound_enabled = cfg.notifications_sound;
                    shell.preferences.notifications.include_muted_in_badge = inc_muted;
                    shell.preferences.notifications.badge_count_messages = cnt_msgs;
                    shell.preferences.connected_website_domains =
                        cfg.connected_website_domains.clone();
                    shell.preferences.business_configured_tools =
                        cfg.business_configured_tools.clone();
                    shell.preferences.shortcuts_enabled = cfg.shortcuts_enabled;
                    shell.preferences.shortcuts_filter = cfg.shortcuts_filter.clone();
                    shell.preferences.folder_tags_enabled = cfg.folder_tags_enabled;
                    shell.preferences.ask_download_path = cfg.ask_download_path;
                    if let Some(ref dl_path) = cfg.download_path {
                        if !dl_path.trim().is_empty() {
                            shell.preferences.download_path = Some(dl_path.clone());
                        }
                    }
                    shell.preferences.auto_download.photos = cfg.auto_download_photos;
                    shell.preferences.auto_download.videos = cfg.auto_download_videos;
                    shell.preferences.auto_download.files = cfg.auto_download_files;
                    shell.preferences.auto_download.max_file_size_mb = cfg.auto_download_max_mb;
                    shell.preferences.max_cache_gb = cfg.max_cache_gb;
                    shell.preferences.retention_weeks = cfg.retention_weeks;
                    shell.preferences.power_saving_enabled = cfg.power_saving_enabled;
                    let _ = shell.preferences.save_to_dir(&shell.preferences_dir);
                    let dl_path_clone = shell.preferences.download_path.clone();
                    shell.sidebar.update(cx, |sb, sb_cx| {
                        sb.set_notification_badge_rules(cnt_msgs, inc_muted);
                        sb.folder_tags_enabled = cfg.folder_tags_enabled;
                        sb_cx.notify();
                    });
                    shell.settings_router.update(cx, |sr, scx| {
                        let sp = sr.ensure_privacy(scx);
                        sp.update(scx, |sp, sp_cx| {
                            sp.phone_privacy = cfg.phone_privacy;
                            sp.phone_discovery_privacy = cfg.phone_discovery_privacy;
                            sp.last_seen_privacy = cfg.last_seen_privacy;
                            sp.photo_privacy = cfg.photo_privacy;
                            sp.calls_privacy = cfg.calls_privacy;
                            sp.p2p_calls_privacy = cfg
                                .p2p_calls_privacy
                                .clone()
                                .unwrap_or_else(|| cfg.p2p_mode.clone());
                            sp.forwards_privacy = cfg.forwards_privacy;
                            sp.groups_privacy = cfg.groups_privacy;
                            sp.voice_messages_privacy = cfg.voice_messages_privacy;
                            sp.bio_privacy = cfg.bio_privacy;
                            sp.birthday_privacy = cfg.birthday_privacy;
                            sp.gifts_privacy = cfg.gifts_privacy;
                            sp.saved_music_privacy = cfg.saved_music_privacy;
                            sp.messages_privacy = cfg.messages_privacy;
                            sp.privacy_exceptions = cfg.exceptions;
                            sp.hide_read_time = cfg.hide_read_time;
                            sp.birthday = cfg.birthday;
                            sp.set_ttl_months(cfg.ttl_months);
                            sp.global_ttl_seconds = cfg.global_ttl_seconds;
                            sp.sensitive_content_enabled = cfg.sensitive_content_enabled;
                            sp.passcode_enabled = local_passcode_enabled;
                            sp_cx.notify();
                        });
                        let gt = sr.ensure_global_ttl(scx);
                        gt.update(scx, |gt, gt_cx| {
                            gt.current_ttl = cfg.global_ttl_seconds;
                            gt.existing_chats_count = existing_chats_count;
                            gt_cx.notify();
                        });
                        let sn = sr.ensure_notifications(scx);
                        sn.update(scx, |sn, sn_cx| {
                            sn.private_chats_enabled = cfg.notifications_private;
                            sn.groups_enabled = cfg.notifications_groups;
                            sn.channels_enabled = cfg.notifications_channels;
                            sn.sound_enabled = cfg.notifications_sound;
                            sn.include_muted_in_badge = cfg.include_muted_in_badge;
                            sn.badge_count_type = if cfg.badge_count_messages {
                                BadgeCountType::CountMessages
                            } else {
                                BadgeCountType::CountChats
                            };
                            sn_cx.notify();
                        });
                        let sc = sr.ensure_calls(scx);
                        sc.update(scx, |sc, sc_cx| {
                            sc.p2p_mode = cfg.p2p_mode;
                            sc.accept_calls = cfg.accept_calls;
                            sc_cx.notify();
                        });
                        if let Some(ref sw) = sr.settings_websites {
                            sw.update(scx, |sw, sw_cx| {
                                sw.sync_from_domains(&cfg.connected_website_domains);
                                sw_cx.notify();
                            });
                        }
                        if let Some(ref sbiz) = sr.settings_business {
                            sbiz.update(scx, |sbiz, b_cx| {
                                sbiz.sync_configured_tools(&cfg.business_configured_tools);
                                b_cx.notify();
                            });
                        }
                        if let Some(ref sshort) = sr.settings_shortcuts {
                            sshort.update(scx, |ss, ss_cx| {
                                ss.shortcuts_enabled = cfg.shortcuts_enabled;
                                ss.search_query = cfg.shortcuts_filter.clone();
                                ss_cx.notify();
                            });
                        }
                        if let Some(ref sfold) = sr.settings_folders {
                            sfold.update(scx, |sf, sf_cx| {
                                sf.tags_enabled = cfg.folder_tags_enabled;
                                sf_cx.notify();
                            });
                        }
                        if let Some(ref sadv) = sr.settings_advanced {
                            sadv.update(scx, |sa, sa_cx| {
                                sa.ask_download_path = cfg.ask_download_path;
                                if let Some(ref p) = dl_path_clone {
                                    sa.download_path = p.clone();
                                }
                                sa_cx.notify();
                            });
                        }
                        if let Some(ref sls) = sr.settings_local_storage {
                            sls.update(scx, |ls, ls_cx| {
                                ls.max_cache_gb = cfg.max_cache_gb;
                                ls.retention_weeks = cfg.retention_weeks;
                                ls.auto_download_photos = cfg.auto_download_photos;
                                ls.auto_download_videos = cfg.auto_download_videos;
                                ls.auto_download_files = cfg.auto_download_files;
                                ls.auto_download_max_mb = cfg.auto_download_max_mb;
                                ls_cx.notify();
                            });
                        }
                        if let Some(ref sps) = sr.settings_power_saving {
                            sps.update(scx, |ps, ps_cx| {
                                ps.battery_saver_enabled = cfg.power_saving_enabled;
                                ps_cx.notify();
                            });
                        }
                        if cfg.is_premium {
                            let sprem = sr.ensure_premium(scx);
                            sprem.update(scx, |sprem, sprem_cx| {
                                sprem.is_premium_active = true;
                                if cfg.premium_months > 0 {
                                    sprem.selected_months = cfg.premium_months;
                                }
                                sprem_cx.notify();
                            });
                            let sm = sr.ensure_main(scx);
                            sm.update(scx, |sm, sm_cx| {
                                sm.profile.is_premium = true;
                                sm_cx.notify();
                            });
                            let sbiz = sr.ensure_business(scx);
                            sbiz.update(scx, |biz, biz_cx| {
                                biz.business_active = true;
                                biz_cx.notify();
                            });
                        }
                    });
                }

                if shell.proxy_op_generation == start_proxy_op_gen {
                    if let Some(proxies) = proxies_res {
                        let active_proxy = proxies
                            .iter()
                            .find(|p| p.enabled && !p.kind.eq_ignore_ascii_case("Direct"))
                            .or_else(|| proxies.iter().find(|p| p.enabled));
                        shell.settings_router.update(cx, |sr, scx| {
                            let sa = sr.ensure_advanced(scx);
                            sa.update(scx, |sa, sa_cx| {
                                if let Some(p) = active_proxy {
                                    sa.sync_proxy(&p.kind, &p.host, p.port, p.enabled);
                                } else {
                                    sa.sync_proxy("Direct", "", 1080, false);
                                }
                                sa_cx.notify();
                            });
                        });
                    }
                }

                if let Some(folders) = folders_res {
                    apply_folders_to_shell(shell, &folders, cx);
                }

                if let Some(b) = bal_res {
                    apply_wallet_to_shell(shell, &b, &txs_res, cx);
                }

                if let Some(ms) = magpie_res {
                    shell.apply_magpie_state_to_views(ms, cx);
                }
                shell.sync_vault_custody_to_settings(cx);
                shell.refresh_pending_device_sync_requests(cx);

                cx.notify();
            });
        })
        .detach();
    }

    /// Dispatches a Zero-Knowledge Vault / Device Trust Ring / Credential Meta action
    /// from Settings → Privacy & Security (or first-creation notice banner).
    pub fn handle_settings_vault_action(
        &mut self,
        action: &SettingsVaultAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsVaultAction::RefreshVaultState => {
                self.sync_vault_custody_to_settings(cx);
                self.refresh_pending_device_sync_requests(cx);
            }
            SettingsVaultAction::SyncNow => {
                self.trigger_browser_sync_now(true, true, cx);
            }
            SettingsVaultAction::CopyEmergencyKit => {
                if let Some(ek) = self.bot_browser.last_recovery_key_notice.clone() {
                    cx.write_to_clipboard(ClipboardItem::new_string(ek.as_str().to_string()));
                    self.bot_browser.first_creation_banner_open = false;
                    self.enqueue_localized_non_chat_toast(
                        "已复制恢复密钥，请妥善离线保存",
                        "Copied Emergency Kit — store it offline safely",
                        2800,
                        cx,
                    );
                } else {
                    self.enqueue_localized_non_chat_toast(
                        "恢复密钥仅在首次创建保险库时本地生成展示",
                        "Emergency Kit is only shown locally during initial vault creation",
                        2800,
                        cx,
                    );
                }
                cx.notify();
            }
            SettingsVaultAction::SubmitRecoveryKey(rk) => {
                self.unlock_vault_with_recovery_key_from_settings(rk.clone(), cx);
            }
            SettingsVaultAction::RequestDeviceSync => {
                self.initiate_device_sync_request_from_settings(cx);
            }
            SettingsVaultAction::ApproveDeviceSync {
                request_id,
                device_public_key_b64,
            } => {
                self.approve_device_sync_request_from_settings(
                    request_id.clone(),
                    device_public_key_b64.clone(),
                    cx,
                );
            }
            SettingsVaultAction::DenyDeviceSync { request_id } => {
                self.deny_device_sync_request_from_settings(request_id.clone(), cx);
            }
            SettingsVaultAction::ToggleCredentialAutoReuse {
                credential_id,
                allow_auto_reuse,
            } => {
                self.toggle_credential_auto_reuse_from_settings(
                    credential_id.clone(),
                    *allow_auto_reuse,
                    cx,
                );
            }
            SettingsVaultAction::DeleteCredential { credential_id } => {
                self.delete_credential_from_settings(credential_id.clone(), cx);
            }
        }
    }

    /// Hydrates composer/stage/sidebar behavior and lazily syncs persisted `AppPreferences` into `SettingsRouter`.
    pub fn hydrate_settings_from_preferences(&mut self, cx: &mut Context<Self>) {
        let prefs = self.preferences.clone();
        self.theme_state.bubble_radius_px = prefs.appearance.bubble_radius;
        self.composer.update(cx, |comp, _| {
            comp.send_on_enter = prefs.appearance.send_on_enter;
            comp.suggest_stickers_by_emoji = prefs.appearance.suggest_stickers_by_emoji;
            comp.loop_animated_stickers = prefs.appearance.loop_animated_stickers;
            comp.stickers_list.loop_animated = prefs.appearance.loop_animated_stickers;
        });
        self.stage.update(cx, |st, _| {
            st.loop_animated_stickers = prefs.appearance.loop_animated_stickers;
        });
        self.sidebar.update(cx, |sb, _| {
            sb.folder_tags_enabled = prefs.folder_tags_enabled;
            sb.set_notification_badge_rules(
                prefs.notifications.badge_count_messages,
                prefs.notifications.include_muted_in_badge,
            );
        });
        self.settings_router.update(cx, |sr, scx| {
            sr.sync_preferences(prefs, scx);
        });
        self.sync_theme_and_locale_to_views(cx);
        self.sync_keep_awake_from_preferences(cx);
    }

    /// Reconciles server passkey rows with the local protected keystore and updates both
    /// `SettingsPasskeysSections` and the `SettingsPrivacySecuritySections` summary row.
    pub fn sync_passkey_rows_to_settings(
        &mut self,
        rows: &[serde_json::Value],
        cx: &mut Context<Self>,
    ) {
        let server_url = self.client.config.server_url.clone();
        let server_host = server_url
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_string();
        let account_label = self
            .session_sync
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| format!("@{u}"))
            .or_else(|| self.session_sync.user_id.map(|id| format!("UID #{id}")))
            .unwrap_or_default();
        let local_meta = crate::views::auth::local_passkey_store::local_credential_metadata_map(
            &self.app_root_dir,
            &server_url,
        );
        let server_cids: std::collections::HashSet<String> = rows
            .iter()
            .filter_map(|r| {
                r.get("credential_id")
                    .or_else(|| r.get("id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .collect();
        let current_uid = self.session_sync.user_id.unwrap_or(0);
        let orphan_local_count =
            crate::views::auth::local_passkey_store::list_local_credentials_for_server(
                &self.app_root_dir,
                &server_url,
            )
            .into_iter()
            .filter(|rec| {
                (current_uid == 0 || rec.user_id == current_uid)
                    && !server_cids.contains(&rec.credential_id)
            })
            .count();
        let local_count = server_cids
            .iter()
            .filter(|cid| local_meta.contains_key(cid.as_str()))
            .count();
        let total_count = rows.len();

        self.settings_router.update(cx, |sr, scx| {
            let spk = sr.ensure_passkeys(scx);
            spk.update(scx, |spk, spk_cx| {
                spk.sync_from_server_passkeys_with_local_state(
                    rows,
                    &local_meta,
                    orphan_local_count,
                    account_label,
                    server_host,
                );
                spk_cx.notify();
            });
            let sp = sr.ensure_privacy(scx);
            sp.update(scx, |sp, sp_cx| {
                sp.set_passkeys_summary(total_count, local_count);
                sp_cx.notify();
            });
        });
    }

    /// Fetches authoritative passkeys from server and reconciles them with local keystore state.
    pub fn refresh_passkeys_truth(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.session_sync.session_token.is_none() {
            self.settings_router.update(cx, |sr, scx| {
                let spk = sr.ensure_passkeys(scx);
                spk.update(scx, |sec, sec_cx| {
                    sec.is_busy = false;
                    sec_cx.notify();
                });
            });
            return;
        }
        self.spawn_authed_shell_fut(
            cx,
            |fence| async move {
                fence
                    .client
                    .list_passkeys_with_token(&fence.token, fence.client_epoch)
                    .await
            },
            |shell, res, cx| match res {
                Ok(rows) => {
                    shell.sync_passkey_rows_to_settings(&rows, cx);
                }
                Err(err) => {
                    let spk = shell
                        .settings_router
                        .update(cx, |r, rcx| r.ensure_passkeys(rcx));
                    spk.update(cx, |sec, scx| {
                        sec.is_busy = false;
                        let msg = if sec.is_zh() {
                            format!("同步通行密钥失败：{err}")
                        } else {
                            format!("Failed to sync passkeys: {err}")
                        };
                        sec.set_status(msg, true);
                        scx.notify();
                    });
                }
            },
        );
    }
}

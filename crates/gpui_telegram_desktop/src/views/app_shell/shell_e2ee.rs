use std::collections::{HashMap, HashSet, VecDeque};

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::cache::local_store::LocalStore;
use gpui_telegram_client::e2ee::keys::{b64_decode_32, b64_encode, random_32, x25519_pub_from_secret};
use gpui_telegram_client::net::m2_dtos::{
    AcceptSecretChatRequest, InitSecretChatRequest, RekeySecretChatRequest, SecretChatDto,
};
use gpui_telegram_client::net::{HistoricalMessage, HttpClientError, RichSendMessageRequest};
use gpui_telegram_client::{compute_safety_number_emojis, E2eeManager};
use gpui_telegram_core::types::ChatId;
use gpui_telegram_proto::e2ee::{EncryptedEnvelope, EncryptedPayloadKind};
use gpui_telegram_proto::message::MessageContent as ProtoMessageContent;

use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::peer_avatar_color;
use crate::views::app_shell::shell_truth::derive_initials;
use crate::views::chat_sidebar::DialogDeliveryStatus;
use crate::views::drawer::inspector_tabs::{InspectorAction, SecretChatInspectorSnapshot};
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel, ReplyReference,
};

pub const E2EE_INITIAL_OTPK_BATCH: usize = 20;
pub const E2EE_LOW_OTPK_THRESHOLD: usize = 5;
pub const E2EE_PLAINTEXT_CACHE_META_KEY: &str = "e2ee_decrypted_plaintexts_v1";
pub const E2EE_SECRET_CHATS_META_KEY: &str = "e2ee_secret_chats_v1";
pub const E2EE_ENCRYPTED_GROUPS_META_KEY: &str = "e2ee_encrypted_groups_v1";
const MAX_CACHED_PLAINTEXTS: usize = 4096;

#[derive(Debug, Clone, Default)]
pub struct ShellE2eeState {
    pub prekeys_published_auth_gen: Option<u64>,
    pub prekeys_in_flight_auth_gen: Option<u64>,
    pub secret_chats_by_id: HashMap<u64, SecretChatDto>,
    pub probed_non_secret_chats: HashSet<u64>,
    pub probing_secret_chats: HashSet<u64>,
    pub encrypted_group_chat_ids: HashSet<u64>,
    pub decrypted_plaintexts: HashMap<(u64, u64), String>,
    pub pending_outgoing_plaintexts: HashMap<u64, VecDeque<(u64, String)>>,
    pub processed_skd_ids: HashSet<(u64, u64)>,
    pub known_peer_identity_keys: HashMap<u64, String>,
}

impl ShellE2eeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_for_account_boundary(&mut self) {
        self.prekeys_published_auth_gen = None;
        self.prekeys_in_flight_auth_gen = None;
        self.secret_chats_by_id.clear();
        self.probed_non_secret_chats.clear();
        self.probing_secret_chats.clear();
        self.encrypted_group_chat_ids.clear();
        self.decrypted_plaintexts.clear();
        self.pending_outgoing_plaintexts.clear();
        self.processed_skd_ids.clear();
        self.known_peer_identity_keys.clear();
    }

    pub fn hydrate_from_local_store(&mut self, store: &LocalStore) {
        if let Some(raw) = store.get_cache_meta(E2EE_SECRET_CHATS_META_KEY) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, SecretChatDto>>(&raw) {
                for (k, sc) in map {
                    if let Ok(cid) = k.parse::<u64>() {
                        if sc.state != "destroyed" {
                            self.probed_non_secret_chats.remove(&cid);
                            self.secret_chats_by_id.insert(cid, sc);
                        }
                    }
                }
            }
        }
        if let Some(raw) = store.get_encrypted_cache_meta(E2EE_PLAINTEXT_CACHE_META_KEY) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
                for (k, v) in map {
                    if let Some((c_str, m_str)) = k.split_once(':') {
                        if let (Ok(cid), Ok(mid)) = (c_str.parse::<u64>(), m_str.parse::<u64>()) {
                            if !self.is_ttl_memory_only_chat(cid) {
                                self.decrypted_plaintexts.insert((cid, mid), v);
                            }
                        }
                    }
                }
            }
        }
        if let Some(raw) = store.get_cache_meta(E2EE_ENCRYPTED_GROUPS_META_KEY) {
            if let Ok(ids) = serde_json::from_str::<Vec<u64>>(&raw) {
                for cid in ids {
                    self.encrypted_group_chat_ids.insert(cid);
                }
            }
        }
    }

    pub fn is_ttl_memory_only_chat(&self, chat_id: u64) -> bool {
        self.secret_chats_by_id
            .get(&chat_id)
            .is_some_and(|sc| sc.ttl_seconds > 0)
    }

    pub fn persist_plaintexts(&mut self, store: &LocalStore) {
        if self.decrypted_plaintexts.len() > MAX_CACHED_PLAINTEXTS {
            let mut keys: Vec<(u64, u64)> = self.decrypted_plaintexts.keys().copied().collect();
            keys.sort_by_key(|&(_, mid)| mid);
            let remove_n = keys.len().saturating_sub(MAX_CACHED_PLAINTEXTS);
            for k in keys.into_iter().take(remove_n) {
                self.decrypted_plaintexts.remove(&k);
            }
        }
        // Never persist messages for Secret Chats with self-destruct TTL > 0; keep them strictly memory-only.
        let ser_map: HashMap<String, &String> = self
            .decrypted_plaintexts
            .iter()
            .filter(|((cid, _), _)| !self.is_ttl_memory_only_chat(*cid))
            .map(|((cid, mid), val)| (format!("{cid}:{mid}"), val))
            .collect();
        if ser_map.is_empty() {
            store.delete_cache_meta(E2EE_PLAINTEXT_CACHE_META_KEY);
            return;
        }
        if let Ok(json) = serde_json::to_string(&ser_map) {
            let _ = store.set_encrypted_cache_meta(E2EE_PLAINTEXT_CACHE_META_KEY, &json);
        }
    }

    pub fn persist_secret_chats(&self, store: &LocalStore) {
        let ser_map: HashMap<String, &SecretChatDto> = self
            .secret_chats_by_id
            .iter()
            .map(|(cid, sc)| (cid.to_string(), sc))
            .collect();
        if let Ok(json) = serde_json::to_string(&ser_map) {
            store.set_cache_meta(E2EE_SECRET_CHATS_META_KEY, &json);
        }
    }

    pub fn persist_encrypted_groups(&self, store: &LocalStore) {
        let mut ids: Vec<u64> = self.encrypted_group_chat_ids.iter().copied().collect();
        ids.sort_unstable();
        if let Ok(json) = serde_json::to_string(&ids) {
            store.set_cache_meta(E2EE_ENCRYPTED_GROUPS_META_KEY, &json);
        }
    }

    pub fn cache_decrypted_plaintext(
        &mut self,
        chat_id: u64,
        msg_id: u64,
        plaintext: String,
        store: &LocalStore,
    ) {
        self.decrypted_plaintexts
            .insert((chat_id, msg_id), plaintext);
        if !self.is_ttl_memory_only_chat(chat_id) {
            self.persist_plaintexts(store);
        }
    }

    pub fn remove_decrypted_plaintexts(
        &mut self,
        chat_id: Option<u64>,
        msg_ids: &[u64],
        store: &LocalStore,
    ) -> usize {
        if msg_ids.is_empty() {
            return 0;
        }
        let id_set: HashSet<u64> = msg_ids.iter().copied().collect();
        let before = self.decrypted_plaintexts.len();
        self.decrypted_plaintexts.retain(|&(cid, mid), _| {
            if !id_set.contains(&mid) {
                return true;
            }
            match chat_id {
                Some(target) if target > 0 => cid != target,
                _ => false,
            }
        });
        let removed = before.saturating_sub(self.decrypted_plaintexts.len());
        if removed > 0 {
            self.persist_plaintexts(store);
        }
        removed
    }

    pub fn clear_decrypted_plaintexts_for_chat(&mut self, chat_id: u64, store: &LocalStore) {
        self.pending_outgoing_plaintexts.remove(&chat_id);
        let before = self.decrypted_plaintexts.len();
        self.decrypted_plaintexts
            .retain(|&(cid, _), _| cid != chat_id);
        if self.decrypted_plaintexts.len() != before {
            self.persist_plaintexts(store);
        }
    }

    pub fn lookup_decrypted_plaintext(&self, chat_id: u64, msg_id: u64) -> Option<&str> {
        self.decrypted_plaintexts
            .get(&(chat_id, msg_id))
            .map(String::as_str)
    }

    pub fn upsert_secret_chat(&mut self, sc: SecretChatDto, store: &LocalStore) {
        let Some(cid) = u64::try_from(sc.chat_id).ok() else {
            return;
        };
        let ttl_gt_zero = sc.ttl_seconds > 0;
        self.probed_non_secret_chats.remove(&cid);
        if let Some(ref k) = sc.initiator_public_key_b64 {
            if b64_decode_32(k).is_ok() {
                self.known_peer_identity_keys
                    .insert(sc.initiator_user_id, k.clone());
            }
        }
        if let Some(ref k) = sc.participant_public_key_b64 {
            if b64_decode_32(k).is_ok() {
                self.known_peer_identity_keys
                    .insert(sc.participant_user_id, k.clone());
            }
        }
        self.secret_chats_by_id.insert(cid, sc);
        self.persist_secret_chats(store);
        if ttl_gt_zero {
            // Scrub any previously persisted entries for this TTL>0 Secret Chat from disk.
            self.persist_plaintexts(store);
        }
    }

    pub fn purge_chat(&mut self, chat_id: u64, store: &LocalStore) {
        self.secret_chats_by_id.remove(&chat_id);
        self.encrypted_group_chat_ids.remove(&chat_id);
        self.pending_outgoing_plaintexts.remove(&chat_id);
        self.processed_skd_ids.retain(|&(cid, _)| cid != chat_id);
        self.decrypted_plaintexts
            .retain(|&(cid, _), _| cid != chat_id);
        self.persist_secret_chats(store);
        self.persist_encrypted_groups(store);
        self.persist_plaintexts(store);
    }

    pub fn secret_chat(&self, chat_id: u64) -> Option<&SecretChatDto> {
        self.secret_chats_by_id.get(&chat_id)
    }

    pub fn is_secret_chat(&self, chat_id: u64) -> bool {
        self.secret_chats_by_id.contains_key(&chat_id)
    }

    pub fn is_ready_secret_chat(&self, chat_id: u64) -> bool {
        self.secret_chats_by_id
            .get(&chat_id)
            .is_some_and(|sc| sc.state == "ready" || sc.state == "rekeyed")
    }

    pub fn is_encrypted_group(&self, chat_id: u64) -> bool {
        self.encrypted_group_chat_ids.contains(&chat_id)
    }
}

/// Returns true if `text` is an undecrypted server or fallback placeholder for an encrypted message.
pub fn is_encrypted_placeholder_text(text: &str) -> bool {
    let t = text.trim();
    t.is_empty()
        || t == "[Encrypted message]"
        || t == "🔒 Encrypted message"
        || t.starts_with("🔒 Encrypted message (")
        || t.starts_with("🔒 加密消息（")
}

/// Derives authentic 4-emoji safety number locally using `compute_safety_number_emojis`.
/// Never trusts server-supplied `key_fingerprint` when real cryptographic keys are present.
pub fn derive_secret_chat_safety_emojis(
    e2ee: &E2eeManager,
    sc: &SecretChatDto,
    self_user_id: u64,
) -> Option<String> {
    let init_32 = sc
        .initiator_public_key_b64
        .as_deref()
        .and_then(|s| b64_decode_32(s).ok());
    let part_32 = sc
        .participant_public_key_b64
        .as_deref()
        .and_then(|s| b64_decode_32(s).ok());
    if let (Some(k_init), Some(k_part)) = (init_32, part_32) {
        return Some(compute_safety_number_emojis(&k_init, &k_part));
    }
    let remote_32 = if self_user_id == sc.initiator_user_id {
        part_32
    } else {
        init_32
    };
    if let (Some(r32), Ok(id)) = (remote_32, e2ee.identity()) {
        return Some(compute_safety_number_emojis(&id.x25519_pub, &r32));
    }
    None
}

/// Extracts `EncryptedEnvelope` from `HistoricalMessage.content` JSON (`{"type":"Encrypted","data":{...}}`).
pub fn extract_encrypted_envelope_from_value(val: &serde_json::Value) -> Option<EncryptedEnvelope> {
    let kind = val.get("type").and_then(|v| v.as_str())?;
    if !kind.eq_ignore_ascii_case("encrypted") {
        return None;
    }
    let data = val.get("data")?;
    serde_json::from_value::<EncryptedEnvelope>(data.clone()).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecryptedEnvelopeOutcome {
    Plaintext(String),
    SenderKeyDistributionControl,
    Undecryptable(String),
}

fn undecryptable_fallback_label(lang: &str) -> String {
    tr_str(
        lang,
        "🔒 加密消息（当前设备密钥不可用）",
        "🔒 Encrypted message (keys unavailable on this device)",
    )
    .to_string()
}

fn envelope_consumed_otpk(env: &EncryptedEnvelope) -> bool {
    match &env.kind {
        EncryptedPayloadKind::PairwiseFanout { recipients }
        | EncryptedPayloadKind::SenderKeyDistribution { recipients } => recipients
            .iter()
            .any(|r| r.used_one_time_prekey_id.is_some()),
        EncryptedPayloadKind::GroupSenderKey(_) => false,
    }
}

/// Pure, replay-safe decryption helper backed by `ShellE2eeState` and `LocalStore`.
pub fn decrypt_envelope_cached(
    e2ee: &E2eeManager,
    state: &mut ShellE2eeState,
    local_store: &LocalStore,
    chat_id: u64,
    msg_id: u64,
    sender_user_id: u64,
    env: &EncryptedEnvelope,
    lang: &str,
) -> (DecryptedEnvelopeOutcome, bool) {
    if sender_user_id > 0 && env.sender_user_id != sender_user_id {
        return (
            DecryptedEnvelopeOutcome::Undecryptable(undecryptable_fallback_label(lang)),
            false,
        );
    }

    if b64_decode_32(&env.sender_identity_key).is_ok() {
        state
            .known_peer_identity_keys
            .insert(env.sender_user_id, env.sender_identity_key.clone());
    }

    match &env.kind {
        EncryptedPayloadKind::SenderKeyDistribution { .. } => {
            if state.encrypted_group_chat_ids.insert(chat_id) {
                state.persist_encrypted_groups(local_store);
            }
            if state.processed_skd_ids.contains(&(chat_id, msg_id)) {
                return (DecryptedEnvelopeOutcome::SenderKeyDistributionControl, false);
            }
            let otpk = envelope_consumed_otpk(env);
            let _ = e2ee.decrypt_envelope(env);
            if msg_id > 0 {
                state.processed_skd_ids.insert((chat_id, msg_id));
            }
            return (DecryptedEnvelopeOutcome::SenderKeyDistributionControl, otpk);
        }
        EncryptedPayloadKind::GroupSenderKey(_) => {
            if state.encrypted_group_chat_ids.insert(chat_id) {
                state.persist_encrypted_groups(local_store);
            }
        }
        EncryptedPayloadKind::PairwiseFanout { .. } => {}
    }

    if msg_id > 0 {
        if let Some(cached) = state.lookup_decrypted_plaintext(chat_id, msg_id) {
            return (DecryptedEnvelopeOutcome::Plaintext(cached.to_string()), false);
        }
    }

    let otpk = envelope_consumed_otpk(env);
    match e2ee.decrypt_envelope(env) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => {
                if msg_id > 0 {
                    state.cache_decrypted_plaintext(chat_id, msg_id, text.clone(), local_store);
                }
                (DecryptedEnvelopeOutcome::Plaintext(text), otpk)
            }
            Err(_) => (
                DecryptedEnvelopeOutcome::Undecryptable(undecryptable_fallback_label(lang)),
                otpk,
            ),
        },
        Err(_) => (
            DecryptedEnvelopeOutcome::Undecryptable(undecryptable_fallback_label(lang)),
            false,
        ),
    }
}

/// Preprocesses historical messages chronologically:
/// - Applies `SenderKeyDistribution` control frames and filters them out of visible rows.
/// - Decrypts or retrieves cached plaintexts for `PairwiseFanout` and `GroupSenderKey` messages.
pub fn preprocess_historical_messages(
    e2ee: &E2eeManager,
    state: &mut ShellE2eeState,
    local_store: &LocalStore,
    chat_id: u64,
    messages: Vec<HistoricalMessage>,
    lang: &str,
) -> (Vec<HistoricalMessage>, Option<String>, bool) {
    let mut visible = Vec::with_capacity(messages.len());
    let mut latest_preview: Option<String> = None;
    let mut any_otpk = false;

    for mut hm in messages {
        let env_opt = hm
            .content
            .as_ref()
            .and_then(extract_encrypted_envelope_from_value);
        if let Some(env) = env_opt {
            let (outcome, otpk) = decrypt_envelope_cached(
                e2ee,
                state,
                local_store,
                chat_id,
                hm.message_id,
                hm.sender_id,
                &env,
                lang,
            );
            any_otpk |= otpk;
            match outcome {
                DecryptedEnvelopeOutcome::SenderKeyDistributionControl => {
                    continue;
                }
                DecryptedEnvelopeOutcome::Plaintext(pt) => {
                    latest_preview = Some(pt.clone());
                    hm.text = pt;
                }
                DecryptedEnvelopeOutcome::Undecryptable(fallback) => {
                    hm.text = fallback;
                }
            }
        }
        visible.push(hm);
    }

    (visible, latest_preview, any_otpk)
}

pub fn format_secret_chat_ttl_label(ttl_seconds: u32, lang: &str) -> String {
    match ttl_seconds {
        0 => tr_str(lang, "关闭", "Off").to_string(),
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s if s < 604_800 => format!("{}d", s / 86_400),
        s => format!("{}w", s / 604_800),
    }
}

pub fn next_secret_chat_ttl(current_secs: u32) -> u32 {
    const STEPS: &[u32] = &[0, 5, 30, 60, 3600, 86_400, 604_800];
    if let Some(pos) = STEPS.iter().position(|&s| s == current_secs) {
        STEPS[(pos + 1) % STEPS.len()]
    } else {
        5
    }
}

pub fn build_secret_chat_inspector_snapshot(
    e2ee: &E2eeManager,
    sc: &SecretChatDto,
    self_user_id: u64,
) -> SecretChatInspectorSnapshot {
    let is_initiator = sc.initiator_user_id == self_user_id;
    let can_accept = sc.state == "requested" && !is_initiator && sc.participant_user_id == self_user_id;
    let safety_emojis = derive_secret_chat_safety_emojis(e2ee, sc, self_user_id).unwrap_or_default();
    SecretChatInspectorSnapshot {
        chat_id: u64::try_from(sc.chat_id).unwrap_or(0),
        state: sc.state.clone(),
        is_initiator,
        can_accept,
        safety_emojis,
        key_fingerprint_hex: sc.key_fingerprint.clone(),
        ttl_seconds: sc.ttl_seconds,
        rekey_epoch: sc.rekey_epoch,
    }
}

impl AppShell {
    /// Hydrates cached E2EE state and publishes initial 20 OTPKs + Ed25519-signed SPK once per auth generation.
    pub fn bootstrap_e2ee_on_session_auth(&mut self, cx: &mut Context<Self>) {
        self.e2ee_state
            .hydrate_from_local_store(&self.client.local_store);
        let secret_cids: Vec<u64> = self
            .e2ee_state
            .secret_chats_by_id
            .keys()
            .copied()
            .collect();
        for sc_cid in secret_cids {
            self.enforce_secret_chat_no_forwards(sc_cid, cx);
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        if self.e2ee_state.prekeys_published_auth_gen == Some(fence.auth_generation)
            || self.e2ee_state.prekeys_in_flight_auth_gen == Some(fence.auth_generation)
        {
            return;
        }
        self.e2ee_state.prekeys_in_flight_auth_gen = Some(fence.auth_generation);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .e2ee_init_and_publish_prekeys(E2EE_INITIAL_OTPK_BATCH)
                .await;
            let _ = weak.update(app, |shell, _| {
                if !fence.is_valid(shell) {
                    return;
                }
                if shell.e2ee_state.prekeys_in_flight_auth_gen == Some(fence.auth_generation) {
                    shell.e2ee_state.prekeys_in_flight_auth_gen = None;
                }
                if res.is_ok() {
                    shell.e2ee_state.prekeys_published_auth_gen = Some(fence.auth_generation);
                }
            });
        })
        .detach();
    }

    pub fn maybe_replenish_e2ee_prekeys(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let _ = fence
                .client
                .e2ee_manager()
                .replenish_prekeys_if_low(E2EE_LOW_OTPK_THRESHOLD, E2EE_INITIAL_OTPK_BATCH)
                .await;
        })
        .detach();
    }

    /// Pushes cached E2EE state into `ContextInspector` and `ConversationStage`, and lazily probes
    /// `GET /api/v1/secret-chats/{chat_id}` for 1:1 non-bot chats (caching 404s negatively).
    pub fn sync_secret_chat_for_selected_chat(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        self.push_e2ee_state_to_inspector_and_stage(chat_id, cx);
        if self.is_chat_bot(chat_id, cx)
            || self.is_chat_group_or_channel(chat_id, cx)
            || self.e2ee_state.probed_non_secret_chats.contains(&chat_id)
            || self.e2ee_state.probing_secret_chats.contains(&chat_id)
        {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        self.e2ee_state.probing_secret_chats.insert(chat_id);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .http_client
                .get_secret_chat(&fence.token, chat_id as i64)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.e2ee_state.probing_secret_chats.remove(&chat_id);
                match res {
                    Ok(sc) => {
                        if sc.state == "destroyed" {
                            shell.e2ee_state.purge_chat(chat_id, &shell.client.local_store);
                        } else {
                            shell
                                .e2ee_state
                                .upsert_secret_chat(sc, &shell.client.local_store);
                            shell.enforce_secret_chat_no_forwards(chat_id, cx);
                        }
                        if shell.stage.read(cx).active_chat_id == Some(chat_id) {
                            shell.push_e2ee_state_to_inspector_and_stage(chat_id, cx);
                        }
                    }
                    Err(HttpClientError::Api { status: 404, .. }) => {
                        shell.e2ee_state.probed_non_secret_chats.insert(chat_id);
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Marks Secret Chats as `NoForwards` across both `ConversationStage` and `DownloadsManagerView`.
    pub fn enforce_secret_chat_no_forwards(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        if self.e2ee_state.is_secret_chat(chat_id) {
            self.stage.update(cx, |st, _| {
                st.set_chat_no_forwards(chat_id, true);
            });
            self.downloads_manager.update(cx, |dm, _| {
                dm.set_chat_no_forwards(chat_id, true);
            });
        }
    }

    pub fn push_e2ee_state_to_inspector_and_stage(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        self.enforce_secret_chat_no_forwards(chat_id, cx);
        let self_uid = self.session_sync.user_id.unwrap_or(0);
        let lang = self.active_lang_id().to_string();
        let snapshot = self
            .e2ee_state
            .secret_chat(chat_id)
            .map(|sc| build_secret_chat_inspector_snapshot(self.client.e2ee_manager(), sc, self_uid));
        let encrypted_group = self.e2ee_state.is_encrypted_group(chat_id);

        self.inspector.update(cx, |insp, icx| {
            insp.sync_secret_chat_state(snapshot.clone(), encrypted_group, &lang);
            icx.notify();
        });

        if self.stage.read(cx).active_chat_id == Some(chat_id) {
            if let Some(ref snap) = snapshot {
                let subtitle = match snap.state.as_str() {
                    "requested" if snap.can_accept => tr_str(
                        &lang,
                        "🔒 私密聊天请求（待接受）",
                        "🔒 Secret Chat request (accept in info)",
                    ),
                    "requested" => tr_str(
                        &lang,
                        "🔒 等待对方接受私密聊天...",
                        "🔒 Waiting for acceptance...",
                    ),
                    "destroyed" => tr_str(&lang, "🔒 私密聊天已销毁", "🔒 Destroyed"),
                    _ => tr_str(&lang, "🔒 私密聊天 · 端到端加密", "🔒 Secret Chat • E2EE"),
                }
                .to_string();
                let ttl = snap.ttl_seconds;
                self.stage.update(cx, |st, scx| {
                    st.chat_subtitle = subtitle;
                    st.set_chat_no_forwards(chat_id, true);
                    if ttl > 0 {
                        st.message_ttl_seconds = ttl;
                    }
                    scx.notify();
                });
            }
        }
    }

    pub fn apply_secret_chat_destroyed_locally(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        self.e2ee_state
            .purge_chat(chat_id, &self.client.local_store);
        self.clear_persisted_local_messages_for_chat(chat_id);
        self.client.local_store.remove_chat(ChatId(chat_id as i64));
        if self.stage.read(cx).active_chat_id == Some(chat_id) {
            self.stage.update(cx, |st, scx| {
                st.messages.clear();
                st.chat_histories.remove(&chat_id);
                st.row_height_cache.rebuild_prefix_sums(&st.messages);
                st.chat_subtitle = tr_str(
                    self.active_lang_id(),
                    "🔒 私密聊天已销毁",
                    "🔒 Secret Chat destroyed",
                )
                .to_string();
                scx.notify();
            });
            self.inspector.update(cx, |insp, icx| {
                insp.sync_secret_chat_state(None, false, self.active_lang_id());
                icx.notify();
            });
        }
        self.sidebar.update(cx, |sb, sbcx| {
            sb.dialogs.retain(|d| d.id != chat_id);
            sb.recompute_folder_badges();
            sbcx.notify();
        });
        let msg = tr_str(
            self.active_lang_id(),
            "私密聊天已销毁并清除本地密钥与缓存",
            "Secret Chat destroyed and local cache purged",
        )
        .to_string();
        self.show_non_chat_toast(msg, 3000, cx);
        self.refresh_chats(cx);
        cx.notify();
    }

    pub fn handle_secret_chat_updated_event(
        &mut self,
        chat_id: ChatId,
        state: String,
        _peer_public_key_b64: Option<String>,
        _key_fingerprint: Option<String>,
        _ttl_seconds: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat_u64) = u64::try_from(chat_id.0).ok() else {
            return;
        };
        if state == "destroyed" {
            self.apply_secret_chat_destroyed_locally(chat_u64, cx);
            return;
        }
        self.e2ee_state.probed_non_secret_chats.remove(&chat_u64);
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let state_toast = state.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(sc) = fence
                .client
                .http_client
                .get_secret_chat(&fence.token, chat_id.0)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell
                        .e2ee_state
                        .upsert_secret_chat(sc, &shell.client.local_store);
                    shell.enforce_secret_chat_no_forwards(chat_u64, cx);
                    if shell.stage.read(cx).active_chat_id == Some(chat_u64) {
                        shell.push_e2ee_state_to_inspector_and_stage(chat_u64, cx);
                    }
                    let has_dialog = shell
                        .sidebar
                        .read(cx)
                        .dialogs
                        .iter()
                        .any(|d| d.id == chat_u64);
                    if !has_dialog {
                        shell.refresh_chats(cx);
                    }
                    let lang = shell.active_lang_id();
                    let toast = match state_toast.as_str() {
                        "requested" => tr_str(lang, "收到新的私密聊天请求", "New Secret Chat request"),
                        "rekeyed" => tr_str(lang, "私密聊天密钥已轮换", "Secret Chat keys rotated"),
                        _ => tr_str(lang, "私密聊天已激活", "Secret Chat active"),
                    };
                    shell.show_non_chat_toast(toast.to_string(), 2600, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn decrypt_and_filter_historical_messages(
        &mut self,
        chat_id: u64,
        messages: Vec<HistoricalMessage>,
        cx: &mut Context<Self>,
    ) -> (Vec<HistoricalMessage>, Option<String>) {
        let lang = self.active_lang_id().to_string();
        let (visible, latest_preview, otpk_used) = preprocess_historical_messages(
            self.client.e2ee_manager(),
            &mut self.e2ee_state,
            &self.client.local_store,
            chat_id,
            messages,
            &lang,
        );
        if otpk_used {
            self.maybe_replenish_e2ee_prekeys(cx);
        }
        if let Some(ref prev) = latest_preview {
            let formatted = super::shell_pts_updates::format_sidebar_preview(prev);
            self.sidebar.update(cx, |sb, sbcx| {
                if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                    if is_encrypted_placeholder_text(&d.last_message) {
                        d.last_message = formatted;
                        sbcx.notify();
                    }
                }
            });
        }
        (visible, latest_preview)
    }

    pub fn handle_e2ee_inspector_action(
        &mut self,
        action: InspectorAction,
        active_chat: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.active_lang_id().to_string();
        let Some(fence) = self.capture_client_fence() else {
            return false;
        };
        let self_uid = self.session_sync.user_id.unwrap_or(0);
        match action {
            InspectorAction::StartSecretChat { ttl_seconds } => {
                let peer_uid = self
                    .current_peer_user_id(cx)
                    .filter(|&uid| uid > 0 && uid != self_uid && !self.is_active_chat_bot(cx));
                let Some(peer_user_id) = peer_uid else {
                    self.show_non_chat_toast(
                        tr_str(
                            &lang,
                            "请在 1 对 1 私聊联系人页面发起私密聊天",
                            "Select a 1:1 human contact to start a Secret Chat",
                        )
                        .to_string(),
                        2800,
                        cx,
                    );
                    return true;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .e2ee_init_and_publish_prekeys(E2EE_INITIAL_OTPK_BATCH)
                        .await;
                    let Ok(id_keys) = fence.client.e2ee_manager().identity() else {
                        return;
                    };
                    let req = InitSecretChatRequest {
                        peer_user_id,
                        dh_public_key_b64: b64_encode(&id_keys.x25519_pub),
                        ttl_seconds,
                    };
                    let res = fence
                        .client
                        .http_client
                        .init_secret_chat(&fence.token, &req)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(sc) => {
                                let new_cid = u64::try_from(sc.chat_id).unwrap_or(0);
                                shell
                                    .e2ee_state
                                    .upsert_secret_chat(sc, &shell.client.local_store);
                                shell.refresh_chats(cx);
                                if new_cid > 0 {
                                    shell.push_e2ee_state_to_inspector_and_stage(new_cid, cx);
                                }
                                shell.show_non_chat_toast(
                                    tr_str(
                                        shell.active_lang_id(),
                                        "已发起端到端私密聊天，等待对方接受",
                                        "Secret Chat initiated — waiting for peer to accept",
                                    )
                                    .to_string(),
                                    3000,
                                    cx,
                                );
                            }
                            Err(err) => {
                                shell.show_non_chat_toast(
                                    format!(
                                        "{}: {}",
                                        tr_str(
                                            shell.active_lang_id(),
                                            "发起私密聊天失败",
                                            "Start Secret Chat failed"
                                        ),
                                        err
                                    ),
                                    3000,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                true
            }
            InspectorAction::AcceptSecretChat(cid) => {
                let target_cid = if cid > 0 { Some(cid) } else { active_chat };
                let Some(chat_id) = target_cid else {
                    return true;
                };
                let init_pub = self
                    .e2ee_state
                    .secret_chat(chat_id)
                    .and_then(|sc| sc.initiator_public_key_b64.clone());
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .e2ee_init_and_publish_prekeys(E2EE_INITIAL_OTPK_BATCH)
                        .await;
                    let Ok(id_keys) = fence.client.e2ee_manager().identity() else {
                        return;
                    };
                    let fp = init_pub
                        .as_deref()
                        .and_then(|k| b64_decode_32(k).ok())
                        .map(|other_32| {
                            compute_safety_number_emojis(&id_keys.x25519_pub, &other_32)
                        });
                    let req = AcceptSecretChatRequest {
                        chat_id: chat_id as i64,
                        dh_public_key_b64: b64_encode(&id_keys.x25519_pub),
                        key_fingerprint: fp,
                    };
                    let res = fence
                        .client
                        .http_client
                        .accept_secret_chat(&fence.token, &req)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(sc) => {
                                shell
                                    .e2ee_state
                                    .upsert_secret_chat(sc, &shell.client.local_store);
                                shell.push_e2ee_state_to_inspector_and_stage(chat_id, cx);
                                shell.show_chat_toast(
                                    chat_id,
                                    tr_str(
                                        shell.active_lang_id(),
                                        "已接受私密聊天，端到端加密已就绪",
                                        "Secret Chat accepted — E2EE active",
                                    )
                                    .to_string(),
                                    2800,
                                    cx,
                                );
                            }
                            Err(err) => {
                                shell.show_chat_toast(
                                    chat_id,
                                    format!("Accept Secret Chat failed: {err}"),
                                    3000,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                true
            }
            InspectorAction::RekeySecretChat(cid) => {
                let target_cid = if cid > 0 { Some(cid) } else { active_chat };
                let Some(chat_id) = target_cid else {
                    return true;
                };
                let Some(sc) = self.e2ee_state.secret_chat(chat_id).cloned() else {
                    return true;
                };
                if sc.state != "ready" && sc.state != "rekeyed" {
                    return true;
                }
                let peer_uid = if self_uid == sc.initiator_user_id {
                    sc.participant_user_id
                } else {
                    sc.initiator_user_id
                };
                let other_pub = if self_uid == sc.initiator_user_id {
                    sc.participant_public_key_b64.clone()
                } else {
                    sc.initiator_public_key_b64.clone()
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let Ok(new_sec) = random_32() else {
                        return;
                    };
                    let new_pub = x25519_pub_from_secret(&new_sec);
                    if let Ok(bundles) = fence
                        .client
                        .http_client
                        .fetch_user_prekey_bundles(&fence.token, peer_uid, None)
                        .await
                    {
                        for b in &bundles.devices {
                            let _ = fence
                                .client
                                .e2ee_manager()
                                .establish_session_from_bundle(b);
                        }
                    }
                    let new_fp = other_pub
                        .as_deref()
                        .and_then(|k| b64_decode_32(k).ok())
                        .map(|o32| compute_safety_number_emojis(&new_pub, &o32));
                    let req = RekeySecretChatRequest {
                        chat_id: chat_id as i64,
                        new_dh_public_key_b64: b64_encode(&new_pub),
                        key_fingerprint: new_fp,
                    };
                    let res = fence
                        .client
                        .http_client
                        .rekey_secret_chat(&fence.token, &req)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        match res {
                            Ok(updated) => {
                                shell
                                    .e2ee_state
                                    .upsert_secret_chat(updated, &shell.client.local_store);
                                shell.push_e2ee_state_to_inspector_and_stage(chat_id, cx);
                                shell.show_chat_toast(
                                    chat_id,
                                    tr_str(
                                        shell.active_lang_id(),
                                        "密钥轮换完成，安全指纹已更新",
                                        "Secret Chat keys rotated — safety emojis updated",
                                    )
                                    .to_string(),
                                    2800,
                                    cx,
                                );
                            }
                            Err(err) => {
                                shell.show_chat_toast(
                                    chat_id,
                                    format!("Rekey failed: {err}"),
                                    3000,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                true
            }
            InspectorAction::DestroySecretChat(cid) => {
                let target_cid = if cid > 0 { Some(cid) } else { active_chat };
                let Some(chat_id) = target_cid else {
                    return true;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .http_client
                        .destroy_secret_chat(&fence.token, chat_id as i64)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if fence.is_valid(shell) {
                            shell.apply_secret_chat_destroyed_locally(chat_id, cx);
                        }
                    });
                })
                .detach();
                true
            }
            InspectorAction::SetSecretChatTtl {
                chat_id,
                ttl_seconds,
            } => {
                let target_cid = if chat_id > 0 {
                    chat_id
                } else if let Some(c) = active_chat {
                    c
                } else {
                    return true;
                };
                if let Some(sc) = self.e2ee_state.secret_chats_by_id.get_mut(&target_cid) {
                    sc.ttl_seconds = ttl_seconds;
                }
                self.e2ee_state.persist_secret_chats(&self.client.local_store);
                self.stage.update(cx, |st, scx| {
                    if st.active_chat_id == Some(target_cid) {
                        st.message_ttl_seconds = ttl_seconds;
                        scx.notify();
                    }
                });
                self.push_e2ee_state_to_inspector_and_stage(target_cid, cx);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .set_chat_ttl_with_token(
                            &fence.token,
                            fence.client_epoch,
                            target_cid as i64,
                            ttl_seconds,
                        )
                        .await;
                })
                .detach();
                true
            }
            InspectorAction::ToggleEncryptedGroup(enabled) => {
                let Some(chat_id) = active_chat else {
                    return true;
                };
                if enabled {
                    self.e2ee_state.encrypted_group_chat_ids.insert(chat_id);
                } else {
                    self.e2ee_state.encrypted_group_chat_ids.remove(&chat_id);
                }
                self.e2ee_state
                    .persist_encrypted_groups(&self.client.local_store);
                self.push_e2ee_state_to_inspector_and_stage(chat_id, cx);
                let msg = if enabled {
                    tr_str(
                        &lang,
                        "已为当前群组启用 E2EE 发送者密钥加密",
                        "E2EE Group (Sender Keys) enabled for this group",
                    )
                } else {
                    tr_str(
                        &lang,
                        "已关闭当前群组 E2EE 发送者密钥加密",
                        "E2EE Group (Sender Keys) disabled for this group",
                    )
                };
                self.show_chat_toast(chat_id, msg.to_string(), 2600, cx);
                true
            }
            _ => false,
        }
    }

    /// Intercepts outgoing text sends in Secret Chats and E2EE Groups.
    /// Returns `false` immediately for all normal (non-E2EE) chats.
    /// NEVER transmits plaintext `text` or `quote_text` to the server.
    pub fn try_dispatch_encrypted_outgoing_text(
        &mut self,
        chat_id: u64,
        my_user_id: u64,
        text: String,
        clear_composer_draft: bool,
        reply_ref: Option<ReplyReference>,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_secret = self.e2ee_state.is_secret_chat(chat_id);
        let is_enc_group = self.e2ee_state.is_encrypted_group(chat_id);
        if !is_secret && !is_enc_group {
            return false;
        }
        let lang = self.active_lang_id().to_string();
        if let Some(sc) = self.e2ee_state.secret_chat(chat_id) {
            if sc.state == "requested" {
                self.show_chat_toast(
                    chat_id,
                    tr_str(
                        &lang,
                        "请等待对方接受私密聊天后再发送消息",
                        "Waiting for peer to accept Secret Chat",
                    )
                    .to_string(),
                    2800,
                    cx,
                );
                return true;
            }
            if sc.state == "destroyed" {
                self.show_chat_toast(
                    chat_id,
                    tr_str(&lang, "此私密聊天已销毁", "This Secret Chat has been destroyed")
                        .to_string(),
                    2800,
                    cx,
                );
                return true;
            }
        }
        let Some(fence) = self.capture_client_fence() else {
            return true;
        };

        let reply_to_id = reply_ref
            .as_ref()
            .and_then(|r| i64::try_from(r.message_id).ok())
            .filter(|&id| id > 0);
        let msg_id = self.session_sync.next_message_id;
        self.session_sync.next_message_id += 1;
        let now_ts = chrono::Local::now().format("%H:%M").to_string();
        let my_name = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "You".to_string());
        let my_init = derive_initials(&my_name);
        let my_color = peer_avatar_color(my_user_id);

        self.e2ee_state
            .pending_outgoing_plaintexts
            .entry(chat_id)
            .or_default()
            .push_back((msg_id, text.clone()));

        let optimistic = MessageItemModel {
            id: msg_id,
            sender_id: my_user_id,
            sender_name: my_name,
            avatar_initials: my_init,
            avatar_color: my_color,
            direction: MessageDirection::Outgoing,
            timestamp: now_ts.clone(),
            delivery_status: DeliveryStatus::Sending,
            reply_to: reply_ref,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: text.clone(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        self.stage.update(cx, |st, scx| {
            if st.active_chat_id == Some(chat_id) {
                st.add_message(optimistic);
                scx.notify();
            }
        });
        self.sidebar.update(cx, |sb, sbcx| {
            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                d.last_message = super::shell_pts_updates::format_sidebar_preview(&text);
                d.timestamp = now_ts.clone();
                d.delivery_status = DialogDeliveryStatus::Sending;
                sbcx.notify();
            }
        });
        if clear_composer_draft {
            self.composer.update(cx, |c, ccx| {
                c.set_text(String::new());
                c.cancel_reply_or_edit();
                ccx.notify();
            });
            self.sidebar
                .update(cx, |sb, _| sb.set_draft(chat_id, String::new()));
        }

        let secret_peer_uid = self.e2ee_state.secret_chat(chat_id).map(|sc| {
            if my_user_id == sc.initiator_user_id {
                sc.participant_user_id
            } else {
                sc.initiator_user_id
            }
        });
        let cached_member_ids: Vec<u64> = self
            .session_sync
            .chat_members_by_chat
            .get(&chat_id)
            .map(|ms| ms.iter().map(|m| m.user_id).collect())
            .unwrap_or_default();
        let pt_bytes = text.as_bytes().to_vec();
        let pt_for_cache = text;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let send_res = if let Some(peer_uid) = secret_peer_uid {
                if reply_to_id.is_none() {
                    fence
                        .client
                        .send_encrypted_dm(chat_id as i64, peer_uid, &pt_bytes)
                        .await
                } else {
                    match fence.client.e2ee_encrypt_dm(peer_uid, &pt_bytes).await {
                        Ok(env) => {
                            let req = RichSendMessageRequest {
                                chat_id: chat_id as i64,
                                text: None,
                                content: Some(ProtoMessageContent::Encrypted(env)),
                                entities: Vec::new(),
                                reply_to: reply_to_id,
                                quote_text: None,
                                topic_id: None,
                                client_nonce: Some(msg_id),
                                forward_from_chat_id: None,
                                forward_from_msg_id: None,
                                silent: false,
                                scheduled_at_ms: None,
                                inline_keyboard: None,
                                send_as_peer_id: None,
                                skip_server_bot_reply: true,
                                ..Default::default()
                            };
                            fence
                                .client
                                .send_message_durable_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    req,
                                )
                                .await
                        }
                        Err(e) => Err(HttpClientError::Api {
                            status: 400,
                            message: e.to_string(),
                        }),
                    }
                }
            } else {
                let mut members = cached_member_ids;
                if members.is_empty() {
                    if let Ok(mems) = fence
                        .client
                        .get_chat_members_with_token(&fence.token, fence.client_epoch, chat_id as i64)
                        .await
                    {
                        members = mems.into_iter().map(|m| m.user_id).collect();
                    }
                }
                if reply_to_id.is_none() {
                    fence
                        .client
                        .send_encrypted_group(chat_id as i64, &members, &pt_bytes)
                        .await
                } else {
                    match fence
                        .client
                        .e2ee_encrypt_group(chat_id as i64, &members, &pt_bytes)
                        .await
                    {
                        Ok((dist_opt, group_env)) => {
                            if let Some(dist_env) = dist_opt {
                                let dist_req = RichSendMessageRequest {
                                    chat_id: chat_id as i64,
                                    text: None,
                                    content: Some(ProtoMessageContent::Encrypted(dist_env)),
                                    quote_text: None,
                                    skip_server_bot_reply: true,
                                    ..Default::default()
                                };
                                let _ = fence
                                    .client
                                    .send_message_durable_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        dist_req,
                                    )
                                    .await;
                            }
                            let req = RichSendMessageRequest {
                                chat_id: chat_id as i64,
                                text: None,
                                content: Some(ProtoMessageContent::Encrypted(group_env)),
                                reply_to: reply_to_id,
                                quote_text: None,
                                client_nonce: Some(msg_id),
                                skip_server_bot_reply: true,
                                ..Default::default()
                            };
                            fence
                                .client
                                .send_message_durable_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    req,
                                )
                                .await
                        }
                        Err(e) => Err(HttpClientError::Api {
                            status: 400,
                            message: e.to_string(),
                        }),
                    }
                }
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Some(q) = shell.e2ee_state.pending_outgoing_plaintexts.get_mut(&chat_id) {
                    q.retain(|(lid, _)| *lid != msg_id);
                }
                match send_res {
                    Ok(resp) => {
                        let server_id = resp.message_id as u64;
                        shell.e2ee_state.cache_decrypted_plaintext(
                            chat_id,
                            server_id,
                            pt_for_cache,
                            &shell.client.local_store,
                        );
                        shell.stage.update(cx, |st, scx| {
                            if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                                m.id = server_id;
                                m.delivery_status = DeliveryStatus::Sent;
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                    m.id = server_id;
                                    m.delivery_status = DeliveryStatus::Sent;
                                }
                            }
                            scx.notify();
                        });
                        shell.sidebar.update(cx, |sb, sbcx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                                d.delivery_status = DialogDeliveryStatus::Sent;
                                sbcx.notify();
                            }
                        });
                    }
                    Err(err) => {
                        let raw = err.to_string();
                        let friendly = if raw.contains("prekeys") || raw.contains("404") {
                            tr_str(
                                shell.active_lang_id(),
                                "对方尚未在任何设备发布端到端加密密钥",
                                "Peer has not enabled E2EE keys on any device yet",
                            )
                            .to_string()
                        } else {
                            format!(
                                "{}: {}",
                                tr_str(shell.active_lang_id(), "加密消息发送失败", "Encrypted send failed"),
                                raw
                            )
                        };
                        shell.show_chat_toast(chat_id, friendly, 3400, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Intercepts rich/silent/scheduled text sends in Secret Chats and E2EE Groups.
    /// Guarantees `text: None` and `quote_text: None` on the wire.
    pub fn try_dispatch_encrypted_rich_text(
        &mut self,
        chat_id: u64,
        text: String,
        silent: bool,
        scheduled_at_ms: Option<i64>,
        reply_to: Option<i64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_secret = self.e2ee_state.is_secret_chat(chat_id);
        let is_enc_group = self.e2ee_state.is_encrypted_group(chat_id);
        if !is_secret && !is_enc_group {
            return false;
        }
        let Some(my_uid) = self.session_sync.user_id else {
            return true;
        };
        if !silent && scheduled_at_ms.is_none() {
            let reply_ref = reply_to.map(|rid| ReplyReference {
                message_id: rid.max(0) as u64,
                sender_name: String::new(),
                snippet: String::new(),
            });
            return self.try_dispatch_encrypted_outgoing_text(
                chat_id, my_uid, text, false, reply_ref, cx,
            );
        }
        if let Some(sc) = self.e2ee_state.secret_chat(chat_id) {
            if sc.state == "requested" || sc.state == "destroyed" {
                let lang = self.active_lang_id();
                self.show_chat_toast(
                    chat_id,
                    tr_str(lang, "私密聊天尚未就绪或已销毁", "Secret Chat is not ready or destroyed")
                        .to_string(),
                    2800,
                    cx,
                );
                return true;
            }
        }
        let Some(fence) = self.capture_client_fence() else {
            return true;
        };
        let secret_peer_uid = self.e2ee_state.secret_chat(chat_id).map(|sc| {
            if my_uid == sc.initiator_user_id {
                sc.participant_user_id
            } else {
                sc.initiator_user_id
            }
        });
        let cached_members: Vec<u64> = self
            .session_sync
            .chat_members_by_chat
            .get(&chat_id)
            .map(|ms| ms.iter().map(|m| m.user_id).collect())
            .unwrap_or_default();
        let nonce = self.client.next_client_nonce();
        let pt_bytes = text.as_bytes().to_vec();
        let pt_cache = text;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let env_res = if let Some(peer_uid) = secret_peer_uid {
                fence.client.e2ee_encrypt_dm(peer_uid, &pt_bytes).await
            } else {
                let mut members = cached_members;
                if members.is_empty() {
                    if let Ok(mems) = fence
                        .client
                        .get_chat_members_with_token(&fence.token, fence.client_epoch, chat_id as i64)
                        .await
                    {
                        members = mems.into_iter().map(|m| m.user_id).collect();
                    }
                }
                match fence
                    .client
                    .e2ee_encrypt_group(chat_id as i64, &members, &pt_bytes)
                    .await
                {
                    Ok((dist_opt, group_env)) => {
                        if let Some(dist_env) = dist_opt {
                            let dist_req = RichSendMessageRequest {
                                chat_id: chat_id as i64,
                                text: None,
                                content: Some(ProtoMessageContent::Encrypted(dist_env)),
                                quote_text: None,
                                skip_server_bot_reply: true,
                                ..Default::default()
                            };
                            let _ = fence
                                .client
                                .send_message_durable_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    dist_req,
                                )
                                .await;
                        }
                        Ok(group_env)
                    }
                    Err(e) => Err(e),
                }
            };
            if let Ok(env) = env_res {
                let req = RichSendMessageRequest {
                    chat_id: chat_id as i64,
                    text: None,
                    content: Some(ProtoMessageContent::Encrypted(env)),
                    entities: Vec::new(),
                    reply_to,
                    quote_text: None,
                    topic_id: None,
                    client_nonce: Some(nonce),
                    forward_from_chat_id: None,
                    forward_from_msg_id: None,
                    silent,
                    scheduled_at_ms,
                    inline_keyboard: None,
                    send_as_peer_id: None,
                    skip_server_bot_reply: true,
                    ..Default::default()
                };
                if let Ok(resp) = fence
                    .client
                    .send_message_durable_with_token(&fence.token, fence.client_epoch, req)
                    .await
                {
                    let _ = weak.update(app, |shell, cx| {
                        if fence.is_valid(shell) {
                            shell.e2ee_state.cache_decrypted_plaintext(
                                chat_id,
                                resp.message_id as u64,
                                pt_cache,
                                &shell.client.local_store,
                            );
                            if shell.stage.read(cx).active_chat_id == Some(chat_id) {
                                shell.load_historical_messages(chat_id, cx);
                            }
                        }
                    });
                }
            }
        })
        .detach();
        true
    }

    /// Decrypts incoming WS `MessageContent::Encrypted` frames.
    /// Returns `None` when the message should be suppressed (`SenderKeyDistribution` control
    /// message or already-rendered local outgoing echo reconciled via `pending_outgoing_plaintexts`).
    pub fn decrypt_incoming_ws_encrypted_message(
        &mut self,
        chat_id: u64,
        server_id: u64,
        sender_id: u64,
        is_outgoing: bool,
        env: &EncryptedEnvelope,
        cx: &mut Context<Self>,
    ) -> Option<(MessageContent, String, String)> {
        if matches!(env.kind, EncryptedPayloadKind::SenderKeyDistribution { .. }) {
            let lang = self.active_lang_id().to_string();
            let (_, otpk) = decrypt_envelope_cached(
                self.client.e2ee_manager(),
                &mut self.e2ee_state,
                &self.client.local_store,
                chat_id,
                server_id,
                sender_id,
                env,
                &lang,
            );
            if otpk {
                self.maybe_replenish_e2ee_prekeys(cx);
            }
            return None;
        }

        if is_outgoing {
            if let Some(cached) = self.e2ee_state.lookup_decrypted_plaintext(chat_id, server_id) {
                let text = cached.to_string();
                let preview = super::shell_pts_updates::format_sidebar_preview(&text);
                return Some((
                    MessageContent::Text {
                        text: text.clone(),
                        is_edited: false,
                    },
                    text,
                    preview,
                ));
            }
            if let Some(q) = self.e2ee_state.pending_outgoing_plaintexts.get_mut(&chat_id) {
                if let Some((local_id, pt)) = q.pop_front() {
                    self.e2ee_state.cache_decrypted_plaintext(
                        chat_id,
                        server_id,
                        pt,
                        &self.client.local_store,
                    );
                    self.stage.update(cx, |st, scx| {
                        if let Some(m) = st.messages.iter_mut().find(|m| m.id == local_id) {
                            m.id = server_id;
                            m.delivery_status = DeliveryStatus::Sent;
                        }
                        if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                            if let Some(m) = hist.iter_mut().find(|m| m.id == local_id) {
                                m.id = server_id;
                                m.delivery_status = DeliveryStatus::Sent;
                            }
                        }
                        scx.notify();
                    });
                    return None;
                }
            }
            // Sent from another of our own devices: decrypt normally via fan-out!
        }

        let lang = self.active_lang_id().to_string();
        let (outcome, otpk) = decrypt_envelope_cached(
            self.client.e2ee_manager(),
            &mut self.e2ee_state,
            &self.client.local_store,
            chat_id,
            server_id,
            sender_id,
            env,
            &lang,
        );
        if otpk {
            self.maybe_replenish_e2ee_prekeys(cx);
        }
        match outcome {
            DecryptedEnvelopeOutcome::SenderKeyDistributionControl => None,
            DecryptedEnvelopeOutcome::Plaintext(text) => {
                let preview = super::shell_pts_updates::format_sidebar_preview(&text);
                Some((
                    MessageContent::Text {
                        text: text.clone(),
                        is_edited: false,
                    },
                    text,
                    preview,
                ))
            }
            DecryptedEnvelopeOutcome::Undecryptable(fallback) => Some((
                MessageContent::Text {
                    text: fallback.clone(),
                    is_edited: false,
                },
                fallback.clone(),
                fallback,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_client::e2ee::store::E2eeStore;
    use gpui_telegram_client::net::HttpClient;
    use gpui_telegram_proto::e2ee::DevicePreKeyBundle;
    use std::sync::Arc;

    fn make_test_e2ee(user_id: u64, dev_id: &str) -> Arc<E2eeManager> {
        let store = E2eeStore::in_memory();
        let http = HttpClient::new("http://localhost:1".to_string());
        let dev = dev_id.to_string();
        E2eeManager::new(
            store,
            http,
            Arc::new(|| Some("tok".to_string())),
            Arc::new(move || dev.clone()),
            Arc::new(move || Some(user_id)),
        )
    }

    fn make_bundle(mgr: &E2eeManager, uid: u64, dev: &str) -> DevicePreKeyBundle {
        let pub_req = mgr
            .store()
            .build_publish_request(dev, Some("Test".into()), 4)
            .expect("build publish req");
        DevicePreKeyBundle {
            user_id: uid,
            device_id: dev.to_string(),
            device_name: Some("Test".into()),
            identity_key: pub_req.identity_key,
            identity_signing_key: pub_req.identity_signing_key,
            signed_prekey: pub_req.signed_prekey,
            one_time_prekey: pub_req.one_time_prekeys.into_iter().next(),
        }
    }

    fn make_historical_encrypted(
        msg_id: u64,
        _chat_id: u64,
        sender_id: u64,
        env: &EncryptedEnvelope,
    ) -> HistoricalMessage {
        let content_val = serde_json::to_value(ProtoMessageContent::Encrypted(env.clone()))
            .expect("serialize encrypted content");
        serde_json::from_value(serde_json::json!({
            "message_id": msg_id,
            "sender_id": sender_id,
            "text": "[Encrypted message]",
            "date": 1_700_000_000,
            "content": content_val,
        }))
        .expect("historical message")
    }

    #[test]
    fn test_safety_number_emojis_symmetric_and_changes_on_rekey() {
        let alice = make_test_e2ee(101, "alice_dev");
        let bob = make_test_e2ee(202, "bob_dev");
        let a_pub = alice.identity().unwrap().x25519_pub;
        let b_pub = bob.identity().unwrap().x25519_pub;

        let sc = SecretChatDto {
            chat_id: 900,
            initiator_user_id: 101,
            participant_user_id: 202,
            state: "ready".into(),
            initiator_public_key_b64: Some(b64_encode(&a_pub)),
            participant_public_key_b64: Some(b64_encode(&b_pub)),
            key_fingerprint: Some("SPOOFED_SERVER_VALUE".into()),
            ttl_seconds: 30,
            rekey_epoch: 0,
            updated_at_ms: 1,
        };
        let a_emojis = derive_secret_chat_safety_emojis(&alice, &sc, 101).unwrap();
        let b_emojis = derive_secret_chat_safety_emojis(&bob, &sc, 202).unwrap();
        let expected = compute_safety_number_emojis(&a_pub, &b_pub);
        assert_eq!(a_emojis, b_emojis);
        assert_eq!(a_emojis, expected);
        assert_ne!(a_emojis, "SPOOFED_SERVER_VALUE");

        let mut rotated = sc.clone();
        let new_pub = x25519_pub_from_secret(&[0x7Au8; 32]);
        rotated.initiator_public_key_b64 = Some(b64_encode(&new_pub));
        rotated.rekey_epoch = 1;
        let a_rot = derive_secret_chat_safety_emojis(&alice, &rotated, 101).unwrap();
        let b_rot = derive_secret_chat_safety_emojis(&bob, &rotated, 202).unwrap();
        assert_eq!(a_rot, b_rot);
        assert_ne!(a_rot, a_emojis);
    }

    #[test]
    fn test_decrypt_envelope_cached_dm_roundtrip_and_replay_safe_reload() {
        let alice = make_test_e2ee(101, "alice_dev");
        let bob = make_test_e2ee(202, "bob_dev");
        let bob_bundle = make_bundle(&bob, 202, "bob_dev");
        alice
            .establish_session_from_bundle(&bob_bundle)
            .expect("x3dh session");

        let env = alice
            .encrypt_pairwise_for_targets(
                &[(202, "bob_dev".to_string())],
                b"Top secret GPUI payload",
                false,
            )
            .expect("encrypt dm");

        let bob_store = LocalStore::new();
        let mut bob_state = ShellE2eeState::new();

        // First decrypt consumes OTPK & persists plaintext in local_store
        let (out1, otpk1) = decrypt_envelope_cached(
            &bob,
            &mut bob_state,
            &bob_store,
            777,
            42,
            101,
            &env,
            "en",
        );
        assert_eq!(
            out1,
            DecryptedEnvelopeOutcome::Plaintext("Top secret GPUI payload".into())
        );
        assert!(otpk1);

        // Second call hits cache without triggering ReplayDetected
        let (out2, otpk2) = decrypt_envelope_cached(
            &bob,
            &mut bob_state,
            &bob_store,
            777,
            42,
            101,
            &env,
            "en",
        );
        assert_eq!(
            out2,
            DecryptedEnvelopeOutcome::Plaintext("Top secret GPUI payload".into())
        );
        assert!(!otpk2);

        // Fresh ShellE2eeState hydrated from persisted LocalStore still resolves plaintext
        let mut reloaded = ShellE2eeState::new();
        reloaded.hydrate_from_local_store(&bob_store);
        let (out3, _) = decrypt_envelope_cached(
            &bob,
            &mut reloaded,
            &bob_store,
            777,
            42,
            101,
            &env,
            "en",
        );
        assert_eq!(
            out3,
            DecryptedEnvelopeOutcome::Plaintext("Top secret GPUI payload".into())
        );
    }

    #[test]
    fn test_preprocess_historical_messages_sender_key_dist_filtered_and_group_decrypted() {
        let alice = make_test_e2ee(101, "alice_dev");
        let bob = make_test_e2ee(202, "bob_dev");
        let bob_bundle = make_bundle(&bob, 202, "bob_dev");
        alice
            .establish_session_from_bundle(&bob_bundle)
            .expect("x3dh");

        let (dist_opt, grp_env) = alice
            .encrypt_group_for_targets(555, &[(202, "bob_dev".to_string())], b"Encrypted group hello")
            .expect("encrypt group");
        let dist_env = dist_opt.expect("sender key distribution envelope");

        let batch = vec![
            make_historical_encrypted(10, 555, 101, &dist_env),
            make_historical_encrypted(11, 555, 101, &grp_env),
        ];

        let bob_store = LocalStore::new();
        let mut bob_state = ShellE2eeState::new();
        let (visible, latest_preview, otpk) =
            preprocess_historical_messages(&bob, &mut bob_state, &bob_store, 555, batch, "en");

        assert_eq!(visible.len(), 1, "SenderKeyDistribution must be filtered out");
        assert_eq!(visible[0].message_id, 11);
        assert_eq!(visible[0].text, "Encrypted group hello");
        assert_eq!(latest_preview.as_deref(), Some("Encrypted group hello"));
        assert!(otpk);
        assert!(bob_state.is_encrypted_group(555));
    }

    #[test]
    fn test_undecryptable_and_sender_mismatch_graceful_fallback() {
        let alice = make_test_e2ee(101, "alice_dev");
        let bob = make_test_e2ee(202, "bob_dev");
        let charlie = make_test_e2ee(303, "charlie_dev");
        let bob_bundle = make_bundle(&bob, 202, "bob_dev");
        alice.establish_session_from_bundle(&bob_bundle).unwrap();

        let env = alice
            .encrypt_pairwise_for_targets(&[(202, "bob_dev".into())], b"hello", false)
            .unwrap();
        let store = LocalStore::new();
        let mut state = ShellE2eeState::new();

        // Sender mismatch (claims sender_user_id=999 while env says 101)
        let (mismatch, _) =
            decrypt_envelope_cached(&bob, &mut state, &store, 888, 1, 999, &env, "en");
        assert!(matches!(mismatch, DecryptedEnvelopeOutcome::Undecryptable(_)));

        // Charlie has no session or recipient entry -> safe fallback, never panics
        let (no_key, _) =
            decrypt_envelope_cached(&charlie, &mut state, &store, 888, 2, 101, &env, "en");
        assert!(matches!(no_key, DecryptedEnvelopeOutcome::Undecryptable(_)));
    }

    #[test]
    fn test_destroy_secret_chat_purges_cached_plaintexts_and_meta() {
        let store = LocalStore::new();
        let mut state = ShellE2eeState::new();
        state.cache_decrypted_plaintext(10, 1, "secret A".into(), &store);
        state.cache_decrypted_plaintext(20, 1, "keep B".into(), &store);
        state.upsert_secret_chat(
            SecretChatDto {
                chat_id: 10,
                initiator_user_id: 1,
                participant_user_id: 2,
                state: "ready".into(),
                initiator_public_key_b64: None,
                participant_public_key_b64: None,
                key_fingerprint: None,
                ttl_seconds: 60,
                rekey_epoch: 0,
                updated_at_ms: 1,
            },
            &store,
        );

        state.purge_chat(10, &store);
        assert!(!state.is_secret_chat(10));
        assert!(state.lookup_decrypted_plaintext(10, 1).is_none());
        assert_eq!(state.lookup_decrypted_plaintext(20, 1), Some("keep B"));

        let mut reloaded = ShellE2eeState::new();
        reloaded.hydrate_from_local_store(&store);
        assert!(!reloaded.is_secret_chat(10));
        assert!(reloaded.lookup_decrypted_plaintext(10, 1).is_none());
        assert_eq!(reloaded.lookup_decrypted_plaintext(20, 1), Some("keep B"));
    }

    #[test]
    fn test_ttl_cycling_and_inspector_snapshot_state_matrix() {
        assert_eq!(next_secret_chat_ttl(0), 5);
        assert_eq!(next_secret_chat_ttl(5), 30);
        assert_eq!(next_secret_chat_ttl(30), 60);
        assert_eq!(next_secret_chat_ttl(60), 3600);
        assert_eq!(next_secret_chat_ttl(3600), 86_400);
        assert_eq!(next_secret_chat_ttl(86_400), 604_800);
        assert_eq!(next_secret_chat_ttl(604_800), 0);
        assert_eq!(format_secret_chat_ttl_label(0, "en"), "Off");
        assert_eq!(format_secret_chat_ttl_label(30, "en"), "30s");
        assert_eq!(format_secret_chat_ttl_label(3600, "en"), "1h");

        let alice = make_test_e2ee(101, "a");
        let bob = make_test_e2ee(202, "b");
        let a_pub = alice.identity().unwrap().x25519_pub;
        let b_pub = bob.identity().unwrap().x25519_pub;

        let req_sc = SecretChatDto {
            chat_id: 500,
            initiator_user_id: 101,
            participant_user_id: 202,
            state: "requested".into(),
            initiator_public_key_b64: Some(b64_encode(&a_pub)),
            participant_public_key_b64: None,
            key_fingerprint: None,
            ttl_seconds: 0,
            rekey_epoch: 0,
            updated_at_ms: 1,
        };
        let init_snap = build_secret_chat_inspector_snapshot(&alice, &req_sc, 101);
        assert!(init_snap.is_initiator && !init_snap.can_accept);
        let recv_snap = build_secret_chat_inspector_snapshot(&bob, &req_sc, 202);
        assert!(!recv_snap.is_initiator && recv_snap.can_accept);

        let ready_sc = SecretChatDto {
            state: "ready".into(),
            participant_public_key_b64: Some(b64_encode(&b_pub)),
            rekey_epoch: 2,
            ..req_sc
        };
        let ready_snap = build_secret_chat_inspector_snapshot(&alice, &ready_sc, 101);
        assert_eq!(ready_snap.rekey_epoch, 2);
        assert_eq!(ready_snap.safety_emojis, compute_safety_number_emojis(&a_pub, &b_pub));
    }
}

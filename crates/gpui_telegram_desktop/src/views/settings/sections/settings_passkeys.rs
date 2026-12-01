//! Upstream Source: Telegram/SourceFiles/settings/sections/settings_passkeys.cpp

use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::settings_theme_ui::{
    settings_action_row, settings_card, settings_container, settings_empty_state,
    settings_group_card, settings_section_block,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

#[derive(Debug, Clone)]
pub struct PasskeyEntry {
    pub id: u64,
    pub name: String,
    pub software_emoji_id: Option<u64>,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct SettingsPasskeysSections {
    pub passkeys: Vec<PasskeyEntry>,
    pub credential_ids_by_id: std::collections::HashMap<u64, String>,
    pub pending_register_device_name: Option<String>,
    pub pending_delete_credential_id: Option<String>,
    pub is_live_backend: bool,
    pub is_registering: bool,
    pub can_register: bool,
    pub is_visible: bool,
    pub pending_sync: bool,
    pub status_message: Option<String>,
    next_id: u64,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
}

impl SettingsPasskeysSections {
    pub fn new() -> Self {
        Self {
            passkeys: vec![
                PasskeyEntry { id: 1, name: "MacBook Touch ID".into(), software_emoji_id: Some(0x1F4BB), created_at: 1700000000, last_used_at: Some(1705000000) },
                PasskeyEntry { id: 2, name: "YubiKey 5C NFC".into(), software_emoji_id: Some(0x1F511), created_at: 1701000000, last_used_at: None },
            ],
            credential_ids_by_id: std::collections::HashMap::new(),
            pending_register_device_name: None,
            pending_delete_credential_id: None,
            is_live_backend: false,
            is_registering: false,
            can_register: true,
            is_visible: true,
            pending_sync: false,
            status_message: None,
            next_id: 3,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12),
            language_id: "en".into(),
        }
    }

    pub fn new_live() -> Self {
        let mut s = Self::new();
        s.passkeys.clear();
        s.credential_ids_by_id.clear();
        s.is_live_backend = true;
        s.next_id = 1;
        s
    }

    pub fn sync_from_server_passkeys(&mut self, rows: &[serde_json::Value]) {
        self.passkeys.clear();
        self.credential_ids_by_id.clear();
        self.next_id = 1;
        self.is_live_backend = true;
        self.is_registering = false;
        for row in rows {
            let cid = row
                .get("credential_id")
                .or_else(|| row.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let device_name = row
                .get("device_name")
                .or_else(|| row.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("Passkey #{}", self.next_id));
            let created_at = row
                .get("created_at_ms")
                .and_then(|v| v.as_i64())
                .map(|ms| (ms.max(0) / 1000) as u64)
                .unwrap_or(0);
            let last_used_at = row
                .get("last_used_at_ms")
                .and_then(|v| v.as_i64())
                .filter(|&ms| ms > 0)
                .map(|ms| (ms / 1000) as u64);
            let id = self.next_id;
            self.next_id += 1;
            if !cid.is_empty() {
                self.credential_ids_by_id.insert(id, cid);
            }
            self.passkeys.push(PasskeyEntry {
                id,
                name: device_name,
                software_emoji_id: Some(0x1F511),
                created_at,
                last_used_at,
            });
        }
    }

    pub fn sync_from_names(&mut self, names: &[String]) {
        self.passkeys.clear();
        self.next_id = 1;
        for name in names {
            let entry = PasskeyEntry {
                id: self.next_id,
                name: name.clone(),
                software_emoji_id: Some(0x1F511),
                created_at: 0,
                last_used_at: None,
            };
            self.next_id += 1;
            self.passkeys.push(entry);
        }
    }

    pub fn passkey_names(&self) -> Vec<String> {
        self.passkeys.iter().map(|p| p.name.clone()).collect()
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) { self.palette = palette; }
    pub fn set_language(&mut self, lang: impl Into<String>) { self.language_id = lang.into(); }
    pub fn passkeys_id(&self) -> &'static str { "settings_passkeys" }
    pub fn can_register(&self) -> bool { self.can_register }
    pub fn request_list(&self) -> &[PasskeyEntry] { &self.passkeys }

    pub fn add_passkey(&mut self, name: &str, emoji_id: Option<u64>) -> PasskeyEntry {
        let resolved_name = if name.trim().is_empty() {
            format!("Passkey #{}", self.next_id)
        } else {
            name.trim().to_string()
        };
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = PasskeyEntry {
            id: self.next_id,
            name: resolved_name.clone(),
            software_emoji_id: emoji_id,
            created_at: now_secs,
            last_used_at: None,
        };
        self.next_id += 1;
        self.passkeys.push(entry.clone());
        self.pending_sync = true;
        self.status_message = Some(if self.language_id.starts_with("zh") {
            format!("已注册通行密钥: {}", resolved_name)
        } else {
            format!("Registered passkey: {}", resolved_name)
        });
        entry
    }

    pub fn delete_passkey(&mut self, id: u64) -> bool {
        let initial_len = self.passkeys.len();
        self.passkeys.retain(|p| p.id != id);
        let removed = self.passkeys.len() < initial_len;
        if removed {
            self.pending_sync = true;
            self.status_message = Some(
                tr_str(&self.language_id, "已移除通行密钥", "Passkey removed").to_string(),
            );
        }
        removed
    }

    pub fn rename_passkey(&mut self, id: u64, new_name: &str) -> bool {
        if let Some(entry) = self.passkeys.iter_mut().find(|p| p.id == id) {
            entry.name = new_name.trim().to_string();
            self.pending_sync = true;
            true
        } else { false }
    }

    pub fn toggle_visibility(&mut self) { self.is_visible = !self.is_visible; }
}

impl Default for SettingsPasskeysSections {
    fn default() -> Self { Self::new() }
}

impl Render for SettingsPasskeysSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;

        let keys_body: AnyElement = if self.passkeys.is_empty() {
            settings_card(pal)
                .child(settings_empty_state(
                    IconName::Lock,
                    tr_str(lang, "暂无通行密钥", "No passkeys registered"),
                    pal,
                ))
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = self
                .passkeys
                .clone()
                .into_iter()
                .map(|pk| {
                    let id = pk.id;
                    settings_action_row(
                        IconName::Verified,
                        &pk.name,
                        tr_str(lang, "删除", "Remove"),
                        pal,
                        true,
                        move |this| {
                            if let Some(cid) = this.credential_ids_by_id.get(&id).cloned() {
                                this.pending_delete_credential_id = Some(cid);
                                this.status_message = Some(
                                    tr_str(
                                        &this.language_id,
                                        "正在从服务器移除通行密钥...",
                                        "Removing passkey from server...",
                                    )
                                    .to_string(),
                                );
                            } else {
                                this.delete_passkey(id);
                            }
                        },
                        cx,
                    )
                })
                .collect();
            settings_group_card(pal, rows)
        };

        settings_container(pal)
            .child(settings_section_block(
                tr_str(lang, "添加密钥", "Add Passkey"),
                Some(tr_str(
                    lang,
                    "使用系统生物识别或硬件安全密钥无密码登录",
                    "Sign in securely without passwords using biometrics or security keys",
                )),
                pal,
                settings_group_card(
                    pal,
                    vec![settings_action_row(
                        IconName::Lock,
                        tr_str(lang, "注册新通行密钥", "Add Passkey"),
                        if self.is_registering { "..." } else { "+" },
                        pal,
                        false,
                        |this| {
                            if this.is_registering {
                                return;
                            }
                            let idx = this.next_id;
                            let label = if this.language_id.starts_with("zh") {
                                format!("本机通行密钥 #{}", idx)
                            } else {
                                format!("Desktop Passkey #{}", idx)
                            };
                            if this.is_live_backend {
                                this.is_registering = true;
                                this.pending_register_device_name = Some(label);
                                this.status_message = Some(
                                    tr_str(
                                        &this.language_id,
                                        "正在生成 P-256 密钥并向服务器注册...",
                                        "Generating P-256 passkey and registering with server...",
                                    )
                                    .to_string(),
                                );
                            } else {
                                this.is_registering = true;
                                this.add_passkey(&label, None);
                                this.is_registering = false;
                            }
                        },
                        cx,
                    )],
                ),
            ))
            .when_some(self.status_message.clone(), |el, msg| {
                el.child(
                    div()
                        .px(px(4.0))
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.success())
                        .child(msg),
                )
            })
            .child(settings_section_block(
                tr_str(lang, "已绑定密钥", "Registered Passkeys"),
                None,
                pal,
                keys_body,
            ))
            .into_any_element()
    }
}

//! Upstream Source: Telegram/SourceFiles/settings/sections/settings_passkeys.cpp

use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use zeroize::{Zeroize, Zeroizing};

use crate::components::ui::pop_last_char;
use crate::i18n::tr_str;
use crate::platform::mac::webauthn_mac::probe_os_local_auth_capability;
use crate::theme::assets::{tg_icon_rgba, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::auth::local_passkey_store::{
    default_device_passkey_name, validate_passkey_pin, LocalPasskeyMeta, PasskeyProtectionMode,
};
use crate::views::settings::settings_theme_ui::{
    settings_action_row_desc, settings_card, settings_container, settings_empty_state,
    settings_group_card, settings_info_row, settings_section_block,
};

#[derive(Debug, Clone)]
pub struct PasskeyEntry {
    pub id: u64,
    pub name: String,
    pub software_emoji_id: Option<u64>,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
    pub credential_id: Option<String>,
    pub is_available_on_this_device: bool,
    pub protection_mode: Option<PasskeyProtectionMode>,
}

/// Active editable input inside `SettingsPasskeysSections` for router keyboard/IME dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PasskeySettingsInputField {
    #[default]
    None,
    CreateName,
    CreatePin,
    CreatePinConfirm,
    RenameName,
    UpgradePin,
    UpgradePinConfirm,
}

/// Redacted registration request emitted from Settings → Passkeys to `AppShell`.
#[derive(Clone)]
pub struct PasskeyRegisterRequest {
    pub device_name: String,
    pub protection_mode: PasskeyProtectionMode,
    pub pin: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for PasskeyRegisterRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyRegisterRequest")
            .field("device_name", &self.device_name)
            .field("protection_mode", &self.protection_mode)
            .field("has_pin", &self.pin.is_some())
            .finish()
    }
}

/// Redacted legacy-key protection upgrade request emitted from Settings → Passkeys to `AppShell`.
#[derive(Clone)]
pub struct PasskeyUpgradeRequest {
    pub credential_id: String,
    pub target_mode: PasskeyProtectionMode,
    pub pin: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for PasskeyUpgradeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyUpgradeRequest")
            .field("credential_id", &self.credential_id)
            .field("target_mode", &self.target_mode)
            .field("has_pin", &self.pin.is_some())
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct SettingsPasskeysSections {
    pub passkeys: Vec<PasskeyEntry>,
    pub credential_ids_by_id: HashMap<u64, String>,
    pub pending_register_request: Option<PasskeyRegisterRequest>,
    pub pending_rename_request: Option<(String, String)>,
    pub pending_upgrade_request: Option<PasskeyUpgradeRequest>,
    pub pending_delete_credential_id: Option<String>,
    pub pending_cleanup_orphans: bool,
    pub pending_refresh: bool,
    pub is_live_backend: bool,
    pub is_registering: bool,
    pub is_busy: bool,
    pub can_register: bool,
    pub is_visible: bool,
    pub pending_sync: bool,
    pub status_message: Option<String>,
    pub status_is_error: bool,
    // Contextual account & device summary
    pub account_label: String,
    pub server_host: String,
    pub orphan_local_count: usize,
    // Guided creation form state
    pub create_form_open: bool,
    pub create_name_draft: String,
    pub create_mode: PasskeyProtectionMode,
    pub create_pin_draft: Zeroizing<String>,
    pub create_pin_confirm_draft: Zeroizing<String>,
    pub create_show_pin: bool,
    pub create_error: Option<String>,
    // Inline rename state
    pub renaming_passkey_id: Option<u64>,
    pub rename_draft: String,
    // Inline protection upgrade state (for legacy unprotected keys)
    pub upgrading_passkey_id: Option<u64>,
    pub upgrade_target_mode: PasskeyProtectionMode,
    pub upgrade_pin_draft: Zeroizing<String>,
    pub upgrade_pin_confirm_draft: Zeroizing<String>,
    pub upgrade_error: Option<String>,
    // Two-step delete confirmation state
    pub confirm_delete_id: Option<u64>,
    // Active text input & IME state
    pub active_input: PasskeySettingsInputField,
    pub ime_preedit: Option<String>,
    next_id: u64,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
}

impl SettingsPasskeysSections {
    pub fn new() -> Self {
        let default_mode = if probe_os_local_auth_capability().is_available() {
            PasskeyProtectionMode::OsDeviceAuth
        } else {
            PasskeyProtectionMode::PasskeyPin
        };
        Self {
            passkeys: vec![
                PasskeyEntry {
                    id: 1,
                    name: "MacBook Touch ID".into(),
                    software_emoji_id: Some(0x1F4BB),
                    created_at: 1700000000,
                    last_used_at: Some(1705000000),
                    credential_id: None,
                    is_available_on_this_device: true,
                    protection_mode: Some(PasskeyProtectionMode::OsDeviceAuth),
                },
                PasskeyEntry {
                    id: 2,
                    name: "YubiKey 5C NFC".into(),
                    software_emoji_id: Some(0x1F511),
                    created_at: 1701000000,
                    last_used_at: None,
                    credential_id: None,
                    is_available_on_this_device: false,
                    protection_mode: None,
                },
            ],
            credential_ids_by_id: HashMap::new(),
            pending_register_request: None,
            pending_rename_request: None,
            pending_upgrade_request: None,
            pending_delete_credential_id: None,
            pending_cleanup_orphans: false,
            pending_refresh: false,
            is_live_backend: false,
            is_registering: false,
            is_busy: false,
            can_register: true,
            is_visible: true,
            pending_sync: false,
            status_message: None,
            status_is_error: false,
            account_label: String::new(),
            server_host: String::new(),
            orphan_local_count: 0,
            create_form_open: false,
            create_name_draft: String::new(),
            create_mode: default_mode,
            create_pin_draft: Zeroizing::new(String::new()),
            create_pin_confirm_draft: Zeroizing::new(String::new()),
            create_show_pin: false,
            create_error: None,
            renaming_passkey_id: None,
            rename_draft: String::new(),
            upgrading_passkey_id: None,
            upgrade_target_mode: default_mode,
            upgrade_pin_draft: Zeroizing::new(String::new()),
            upgrade_pin_confirm_draft: Zeroizing::new(String::new()),
            upgrade_error: None,
            confirm_delete_id: None,
            active_input: PasskeySettingsInputField::None,
            ime_preedit: None,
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

    pub fn is_zh(&self) -> bool {
        self.language_id.starts_with("zh")
    }

    pub fn sync_from_server_passkeys(&mut self, rows: &[serde_json::Value]) {
        self.sync_from_server_passkeys_with_local_state(
            rows,
            &HashMap::new(),
            0,
            self.account_label.clone(),
            self.server_host.clone(),
        );
    }

    pub fn sync_from_server_passkeys_with_local_state(
        &mut self,
        rows: &[serde_json::Value],
        local_meta: &HashMap<String, (PasskeyProtectionMode, LocalPasskeyMeta)>,
        orphan_local_count: usize,
        account_label: String,
        server_host: String,
    ) {
        self.passkeys.clear();
        self.credential_ids_by_id.clear();
        self.next_id = 1;
        self.is_live_backend = true;
        self.is_registering = false;
        self.is_busy = false;
        self.orphan_local_count = orphan_local_count;
        self.account_label = account_label;
        self.server_host = server_host;
        self.confirm_delete_id = None;
        self.renaming_passkey_id = None;
        self.upgrading_passkey_id = None;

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
            let server_last_used_ms = row
                .get("last_used_at_ms")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let local_entry = if cid.is_empty() {
                None
            } else {
                local_meta.get(&cid)
            };
            let local_last_used_ms = local_entry.map(|(_, m)| m.last_used_at_ms).unwrap_or(0);
            let effective_last_used_ms = server_last_used_ms.max(local_last_used_ms);
            let last_used_at = (effective_last_used_ms > 0)
                .then_some((effective_last_used_ms / 1000) as u64);

            let id = self.next_id;
            self.next_id += 1;
            if !cid.is_empty() {
                self.credential_ids_by_id.insert(id, cid.clone());
            }
            self.passkeys.push(PasskeyEntry {
                id,
                name: device_name,
                software_emoji_id: Some(0x1F511),
                created_at,
                last_used_at,
                credential_id: (!cid.is_empty()).then_some(cid),
                is_available_on_this_device: local_entry.is_some(),
                protection_mode: local_entry.map(|(mode, _)| *mode),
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
                credential_id: None,
                is_available_on_this_device: false,
                protection_mode: None,
            };
            self.next_id += 1;
            self.passkeys.push(entry);
        }
    }

    pub fn passkey_names(&self) -> Vec<String> {
        self.passkeys.iter().map(|p| p.name.clone()).collect()
    }

    pub fn local_available_count(&self) -> usize {
        self.passkeys
            .iter()
            .filter(|p| p.is_available_on_this_device)
            .count()
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang: impl Into<String>) {
        self.language_id = lang.into();
    }

    pub fn passkeys_id(&self) -> &'static str {
        "settings_passkeys"
    }

    pub fn can_register(&self) -> bool {
        self.can_register
    }

    pub fn request_list(&self) -> &[PasskeyEntry] {
        &self.passkeys
    }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_message = Some(msg.into());
        self.status_is_error = is_error;
    }

    pub fn open_create_form(&mut self) {
        let os_avail = probe_os_local_auth_capability().is_available();
        self.create_form_open = true;
        self.create_name_draft = default_device_passkey_name(self.is_zh());
        self.create_mode = if os_avail {
            PasskeyProtectionMode::OsDeviceAuth
        } else {
            PasskeyProtectionMode::PasskeyPin
        };
        self.create_pin_draft.zeroize();
        self.create_pin_confirm_draft.zeroize();
        self.create_show_pin = false;
        self.create_error = None;
        self.renaming_passkey_id = None;
        self.upgrading_passkey_id = None;
        self.confirm_delete_id = None;
        self.active_input = PasskeySettingsInputField::CreateName;
        self.ime_preedit = None;
    }

    pub fn close_create_form(&mut self) {
        self.create_form_open = false;
        self.create_pin_draft.zeroize();
        self.create_pin_confirm_draft.zeroize();
        self.create_show_pin = false;
        self.create_error = None;
        if matches!(
            self.active_input,
            PasskeySettingsInputField::CreateName
                | PasskeySettingsInputField::CreatePin
                | PasskeySettingsInputField::CreatePinConfirm
        ) {
            self.active_input = PasskeySettingsInputField::None;
            self.ime_preedit = None;
        }
    }

    pub fn submit_create_form(&mut self) -> bool {
        if self.is_registering || self.is_busy {
            return false;
        }
        let zh = self.is_zh();
        let name = self.create_name_draft.trim().to_string();
        if name.is_empty() {
            self.create_error = Some(
                tr_str(&self.language_id, "请输入通行密钥名称", "Please enter a passkey name")
                    .to_string(),
            );
            self.active_input = PasskeySettingsInputField::CreateName;
            return false;
        }

        let os_avail = probe_os_local_auth_capability().is_available();
        let mode = if self.create_mode.requires_os_auth() && !os_avail {
            PasskeyProtectionMode::PasskeyPin
        } else {
            self.create_mode
        };

        let pin_opt = if mode.requires_pin() {
            if let Err(msg) = validate_passkey_pin(self.create_pin_draft.as_str(), zh) {
                self.create_error = Some(msg);
                self.active_input = PasskeySettingsInputField::CreatePin;
                return false;
            }
            if self.create_pin_draft.as_str() != self.create_pin_confirm_draft.as_str() {
                self.create_error = Some(
                    tr_str(
                        &self.language_id,
                        "两次输入的通行密钥 PIN 不一致",
                        "Passkey PIN confirmation does not match",
                    )
                    .to_string(),
                );
                self.active_input = PasskeySettingsInputField::CreatePinConfirm;
                return false;
            }
            Some(Zeroizing::new(self.create_pin_draft.as_str().to_string()))
        } else {
            None
        };

        self.create_error = None;
        if self.is_live_backend {
            self.is_registering = true;
            self.pending_register_request = Some(PasskeyRegisterRequest {
                device_name: name,
                protection_mode: mode,
                pin: pin_opt,
            });
            self.set_status(
                if mode.requires_os_auth() {
                    tr_str(
                        &self.language_id,
                        "等待系统身份验证（触控 ID / 系统密码）以创建通行密钥...",
                        "Waiting for system identity verification (Touch ID / OS password)...",
                    )
                } else {
                    tr_str(
                        &self.language_id,
                        "正在加密生成 P-256 通行密钥并注册到服务器...",
                        "Generating encrypted P-256 passkey and registering with server...",
                    )
                },
                false,
            );
            self.create_pin_draft.zeroize();
            self.create_pin_confirm_draft.zeroize();
            self.active_input = PasskeySettingsInputField::None;
            self.ime_preedit = None;
        } else {
            self.add_passkey(&name, None);
            self.close_create_form();
        }
        true
    }

    pub fn begin_rename(&mut self, id: u64) {
        let Some(entry) = self.passkeys.iter().find(|p| p.id == id) else {
            return;
        };
        self.renaming_passkey_id = Some(id);
        self.rename_draft = entry.name.clone();
        self.upgrading_passkey_id = None;
        self.confirm_delete_id = None;
        self.close_create_form();
        self.active_input = PasskeySettingsInputField::RenameName;
        self.ime_preedit = None;
    }

    pub fn cancel_rename(&mut self) {
        self.renaming_passkey_id = None;
        self.rename_draft.clear();
        if self.active_input == PasskeySettingsInputField::RenameName {
            self.active_input = PasskeySettingsInputField::None;
            self.ime_preedit = None;
        }
    }

    pub fn submit_rename(&mut self) -> bool {
        let Some(id) = self.renaming_passkey_id else {
            return false;
        };
        let new_name = self.rename_draft.trim().to_string();
        if new_name.is_empty() {
            self.set_status(
                tr_str(&self.language_id, "通行密钥名称不能为空", "Passkey name cannot be empty"),
                true,
            );
            return false;
        }
        if self.is_live_backend {
            if let Some(cid) = self.credential_ids_by_id.get(&id).cloned() {
                self.is_busy = true;
                self.pending_rename_request = Some((cid, new_name));
                self.set_status(
                    tr_str(&self.language_id, "正在更新通行密钥名称...", "Updating passkey name..."),
                    false,
                );
                self.cancel_rename();
                return true;
            }
        }
        let ok = self.rename_passkey(id, &new_name);
        self.cancel_rename();
        ok
    }

    pub fn begin_upgrade(&mut self, id: u64) {
        let os_avail = probe_os_local_auth_capability().is_available();
        self.upgrading_passkey_id = Some(id);
        self.upgrade_target_mode = if os_avail {
            PasskeyProtectionMode::OsDeviceAuth
        } else {
            PasskeyProtectionMode::PasskeyPin
        };
        self.upgrade_pin_draft.zeroize();
        self.upgrade_pin_confirm_draft.zeroize();
        self.upgrade_error = None;
        self.renaming_passkey_id = None;
        self.confirm_delete_id = None;
        self.close_create_form();
        self.active_input = if self.upgrade_target_mode.requires_pin() {
            PasskeySettingsInputField::UpgradePin
        } else {
            PasskeySettingsInputField::None
        };
        self.ime_preedit = None;
    }

    pub fn cancel_upgrade(&mut self) {
        self.upgrading_passkey_id = None;
        self.upgrade_pin_draft.zeroize();
        self.upgrade_pin_confirm_draft.zeroize();
        self.upgrade_error = None;
        if matches!(
            self.active_input,
            PasskeySettingsInputField::UpgradePin | PasskeySettingsInputField::UpgradePinConfirm
        ) {
            self.active_input = PasskeySettingsInputField::None;
            self.ime_preedit = None;
        }
    }

    pub fn submit_upgrade(&mut self) -> bool {
        let Some(id) = self.upgrading_passkey_id else {
            return false;
        };
        let Some(cid) = self.credential_ids_by_id.get(&id).cloned() else {
            return false;
        };
        let os_avail = probe_os_local_auth_capability().is_available();
        let mode = if self.upgrade_target_mode.requires_os_auth() && !os_avail {
            PasskeyProtectionMode::PasskeyPin
        } else {
            self.upgrade_target_mode
        };
        let pin_opt = if mode.requires_pin() {
            if let Err(msg) = validate_passkey_pin(self.upgrade_pin_draft.as_str(), self.is_zh()) {
                self.upgrade_error = Some(msg);
                self.active_input = PasskeySettingsInputField::UpgradePin;
                return false;
            }
            if self.upgrade_pin_draft.as_str() != self.upgrade_pin_confirm_draft.as_str() {
                self.upgrade_error = Some(
                    tr_str(
                        &self.language_id,
                        "两次输入的 PIN 不一致",
                        "Passkey PIN confirmation does not match",
                    )
                    .to_string(),
                );
                self.active_input = PasskeySettingsInputField::UpgradePinConfirm;
                return false;
            }
            Some(Zeroizing::new(self.upgrade_pin_draft.as_str().to_string()))
        } else {
            None
        };

        self.is_busy = true;
        self.pending_upgrade_request = Some(PasskeyUpgradeRequest {
            credential_id: cid,
            target_mode: mode,
            pin: pin_opt,
        });
        self.set_status(
            tr_str(
                &self.language_id,
                "正在升级通行密钥加密保护...",
                "Upgrading passkey protection...",
            ),
            false,
        );
        self.cancel_upgrade();
        true
    }

    pub fn active_input_text(&self) -> String {
        match self.active_input {
            PasskeySettingsInputField::None => String::new(),
            PasskeySettingsInputField::CreateName => self.create_name_draft.clone(),
            PasskeySettingsInputField::CreatePin => self.create_pin_draft.as_str().to_string(),
            PasskeySettingsInputField::CreatePinConfirm => {
                self.create_pin_confirm_draft.as_str().to_string()
            }
            PasskeySettingsInputField::RenameName => self.rename_draft.clone(),
            PasskeySettingsInputField::UpgradePin => self.upgrade_pin_draft.as_str().to_string(),
            PasskeySettingsInputField::UpgradePinConfirm => {
                self.upgrade_pin_confirm_draft.as_str().to_string()
            }
        }
    }

    pub fn push_input_text(&mut self, text: &str) {
        self.ime_preedit = None;
        match self.active_input {
            PasskeySettingsInputField::None => {}
            PasskeySettingsInputField::CreateName => {
                self.create_name_draft.push_str(text);
                self.create_error = None;
            }
            PasskeySettingsInputField::CreatePin => {
                self.create_pin_draft.push_str(text);
                self.create_error = None;
            }
            PasskeySettingsInputField::CreatePinConfirm => {
                self.create_pin_confirm_draft.push_str(text);
                self.create_error = None;
            }
            PasskeySettingsInputField::RenameName => {
                self.rename_draft.push_str(text);
            }
            PasskeySettingsInputField::UpgradePin => {
                self.upgrade_pin_draft.push_str(text);
                self.upgrade_error = None;
            }
            PasskeySettingsInputField::UpgradePinConfirm => {
                self.upgrade_pin_confirm_draft.push_str(text);
                self.upgrade_error = None;
            }
        }
    }

    pub fn clear_active_input(&mut self) {
        self.ime_preedit = None;
        match self.active_input {
            PasskeySettingsInputField::None => {}
            PasskeySettingsInputField::CreateName => self.create_name_draft.clear(),
            PasskeySettingsInputField::CreatePin => self.create_pin_draft.zeroize(),
            PasskeySettingsInputField::CreatePinConfirm => self.create_pin_confirm_draft.zeroize(),
            PasskeySettingsInputField::RenameName => self.rename_draft.clear(),
            PasskeySettingsInputField::UpgradePin => self.upgrade_pin_draft.zeroize(),
            PasskeySettingsInputField::UpgradePinConfirm => {
                self.upgrade_pin_confirm_draft.zeroize()
            }
        }
    }

    pub fn handle_non_char_key(&mut self, key: &str) -> bool {
        match key {
            "backspace" => {
                self.ime_preedit = None;
                match self.active_input {
                    PasskeySettingsInputField::None => return false,
                    PasskeySettingsInputField::CreateName => {
                        pop_last_char(&mut self.create_name_draft);
                    }
                    PasskeySettingsInputField::CreatePin => {
                        let mut s = std::mem::take(&mut *self.create_pin_draft);
                        pop_last_char(&mut s);
                        *self.create_pin_draft = s;
                    }
                    PasskeySettingsInputField::CreatePinConfirm => {
                        let mut s = std::mem::take(&mut *self.create_pin_confirm_draft);
                        pop_last_char(&mut s);
                        *self.create_pin_confirm_draft = s;
                    }
                    PasskeySettingsInputField::RenameName => {
                        pop_last_char(&mut self.rename_draft);
                    }
                    PasskeySettingsInputField::UpgradePin => {
                        let mut s = std::mem::take(&mut *self.upgrade_pin_draft);
                        pop_last_char(&mut s);
                        *self.upgrade_pin_draft = s;
                    }
                    PasskeySettingsInputField::UpgradePinConfirm => {
                        let mut s = std::mem::take(&mut *self.upgrade_pin_confirm_draft);
                        pop_last_char(&mut s);
                        *self.upgrade_pin_confirm_draft = s;
                    }
                }
                true
            }
            "enter" => match self.active_input {
                PasskeySettingsInputField::CreateName
                | PasskeySettingsInputField::CreatePin
                | PasskeySettingsInputField::CreatePinConfirm => {
                    self.submit_create_form();
                    true
                }
                PasskeySettingsInputField::RenameName => {
                    self.submit_rename();
                    true
                }
                PasskeySettingsInputField::UpgradePin
                | PasskeySettingsInputField::UpgradePinConfirm => {
                    self.submit_upgrade();
                    true
                }
                PasskeySettingsInputField::None => false,
            },
            "escape" => match self.active_input {
                PasskeySettingsInputField::CreateName
                | PasskeySettingsInputField::CreatePin
                | PasskeySettingsInputField::CreatePinConfirm => {
                    self.close_create_form();
                    true
                }
                PasskeySettingsInputField::RenameName => {
                    self.cancel_rename();
                    true
                }
                PasskeySettingsInputField::UpgradePin
                | PasskeySettingsInputField::UpgradePinConfirm => {
                    self.cancel_upgrade();
                    true
                }
                PasskeySettingsInputField::None => false,
            },
            _ => false,
        }
    }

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
            credential_id: None,
            is_available_on_this_device: true,
            protection_mode: Some(self.create_mode),
        };
        self.next_id += 1;
        self.passkeys.push(entry.clone());
        self.pending_sync = true;
        self.set_status(
            if self.is_zh() {
                format!("已注册通行密钥: {}", resolved_name)
            } else {
                format!("Registered passkey: {}", resolved_name)
            },
            false,
        );
        entry
    }

    pub fn delete_passkey(&mut self, id: u64) -> bool {
        let initial_len = self.passkeys.len();
        self.passkeys.retain(|p| p.id != id);
        let removed = self.passkeys.len() < initial_len;
        if removed {
            self.pending_sync = true;
            self.set_status(
                tr_str(&self.language_id, "已移除通行密钥", "Passkey removed"),
                false,
            );
        }
        removed
    }

    pub fn rename_passkey(&mut self, id: u64, new_name: &str) -> bool {
        if let Some(entry) = self.passkeys.iter_mut().find(|p| p.id == id) {
            entry.name = new_name.trim().to_string();
            self.pending_sync = true;
            true
        } else {
            false
        }
    }

    pub fn toggle_visibility(&mut self) {
        self.is_visible = !self.is_visible;
    }

    fn format_unix_secs(secs: u64) -> String {
        if secs == 0 {
            return String::new();
        }
        chrono::DateTime::from_timestamp(secs as i64, 0)
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    }

    fn render_input_box(
        &self,
        field: PasskeySettingsInputField,
        value: &str,
        placeholder: &str,
        is_password: bool,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let ob = pal.openbot_palette();
        let active = self.active_input == field;
        let preedit = if active {
            self.ime_preedit.as_deref()
        } else {
            None
        };
        div()
            .w_full()
            .h(px(pal.scaled_px(38.0)))
            .px(px(12.0))
            .rounded(px(8.0))
            .bg(ob.bg_canvas())
            .border_1()
            .border_color(if active {
                ob.text_primary()
            } else {
                ob.border_strong_hairline()
            })
            .cursor_text()
            .flex()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.active_input = field;
                    this.ime_preedit = None;
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                }),
            )
            .child(crate::components::ui::render_unified_single_line_input(
                value,
                preedit,
                placeholder,
                active,
                is_password,
                false,
                12.5,
                crate::components::ui::ImeAnchorKey::SettingsField,
                &pal,
            ))
    }
}

impl Default for SettingsPasskeysSections {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SettingsPasskeysSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let zh = self.is_zh();
        let os_cap = probe_os_local_auth_capability();
        let os_avail = os_cap.is_available();
        let total_count = self.passkeys.len();
        let local_count = self.local_available_count();

        let status_summary = if zh {
            format!("云端 {} 个 · 本机可用 {} 个", total_count, local_count)
        } else {
            format!("{} on server · {} on this device", total_count, local_count)
        };
        let account_summary = match (
            self.account_label.trim().is_empty(),
            self.server_host.trim().is_empty(),
        ) {
            (false, false) => format!("{} · {}", self.account_label.trim(), self.server_host.trim()),
            (false, true) => self.account_label.trim().to_string(),
            (true, false) => self.server_host.trim().to_string(),
            (true, true) => tr_str(&lang, "当前登录账号", "Current signed-in account").to_string(),
        };

        let mut overview_rows: Vec<AnyElement> = vec![
            settings_info_row(
                tr_str(&lang, "本机验证方式", "Local Verification"),
                os_cap.label_localized(zh),
                pal,
            ),
            settings_info_row(
                tr_str(&lang, "登录安全规则", "Sign-In Policy"),
                tr_str(
                    &lang,
                    "每次登录强制身份验证（严禁静默自动登录）",
                    "Always verify identity before sign-in (no silent login)",
                ),
                pal,
            ),
            settings_info_row(
                tr_str(&lang, "当前绑定状态", "Bound Passkeys"),
                &status_summary,
                pal,
            ),
            settings_info_row(
                tr_str(&lang, "账号与服务器", "Account & Server"),
                &account_summary,
                pal,
            ),
        ];
        overview_rows.push(
            div()
                .w_full()
                .px(px(16.0))
                .py(px(12.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.5)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(&lang, "如何工作与如何登录", "How Passkeys Work")),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            &lang,
                            "1. 创建时在本机生成独立 WebAuthn P-256 密钥对：私钥受系统钥匙串或 PIN (Argon2id + AEAD) 加密仅存本机，服务器只保存公钥。",
                            "1. Creating a passkey generates a device-local P-256 keypair: private keys stay encrypted on this device (OS Keychain or Argon2id+AEAD PIN); only the public key is uploaded.",
                        )),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            &lang,
                            "2. 登录时在登录窗口点击「通行密钥登录」→ 选择本机账号卡片 → 通过触控 ID / 系统密码或通行密钥 PIN 验证后才会完成登录。",
                            "2. On sign-in, click Sign in with Passkey → pick your account card → complete Touch ID / OS password or Passkey PIN verification to authenticate.",
                        )),
                )
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            &lang,
                            "3. 通行密钥与创建它的设备绑定；更换设备请先登录后为新设备单独创建通行密钥。",
                            "3. Passkeys are bound to the device where they were created. Sign in on a new device to register a separate passkey there.",
                        )),
                )
                .into_any_element(),
        );
        overview_rows.push(settings_action_row_desc(
            Some(IconName::Repost),
            tr_str(&lang, "同步云端通行密钥状态", "Sync Passkeys with Server"),
            Some(tr_str(
                &lang,
                "立即重新拉取服务器列表并核对本机加密密钥状态",
                "Refresh server passkey list and verify local keystore availability",
            )),
            tr_str(&lang, "刷新", "Refresh"),
            pal,
            false,
            |this| {
                this.pending_refresh = true;
            },
            cx,
        ));

        let mut create_rows: Vec<AnyElement> = vec![settings_action_row_desc(
            Some(IconName::Lock),
            tr_str(&lang, "创建新通行密钥", "Create New Passkey"),
            Some(tr_str(
                &lang,
                "自定义设备名称、选择保护方式并通过一次本机验证后绑定到当前账号",
                "Name this device, choose verification protection, and bind to your account",
            )),
            if self.is_registering {
                tr_str(&lang, "验证中...", "Verifying...")
            } else if self.create_form_open {
                tr_str(&lang, "收起", "Close")
            } else {
                tr_str(&lang, "开始设置", "Set Up")
            },
            pal,
            false,
            |this| {
                if this.is_registering {
                    return;
                }
                if this.create_form_open {
                    this.close_create_form();
                } else {
                    this.open_create_form();
                }
            },
            cx,
        )];

        if self.create_form_open {
            let cur_mode = if self.create_mode.requires_os_auth() && !os_avail {
                PasskeyProtectionMode::PasskeyPin
            } else {
                self.create_mode
            };
            let mode_options: Vec<(PasskeyProtectionMode, &str)> = if os_avail {
                vec![
                    (
                        PasskeyProtectionMode::OsDeviceAuth,
                        tr_str(&lang, "系统验证（推荐）", "OS Auth (Recommended)"),
                    ),
                    (
                        PasskeyProtectionMode::OsAndPin,
                        tr_str(&lang, "系统验证 + PIN", "OS Auth + PIN"),
                    ),
                    (
                        PasskeyProtectionMode::PasskeyPin,
                        tr_str(&lang, "仅 PIN 加密", "PIN Only"),
                    ),
                ]
            } else {
                vec![(
                    PasskeyProtectionMode::PasskeyPin,
                    tr_str(&lang, "通行密钥 PIN 加密（必填）", "Passkey PIN (Required)"),
                )]
            };

            let mode_desc = match cur_mode {
                PasskeyProtectionMode::OsDeviceAuth => tr_str(
                    &lang,
                    "私钥通过系统钥匙串加密保护；创建与每次登录均弹出 macOS 触控 ID / 系统密码验证窗口。",
                    "Private key sealed via OS Keychain; prompts macOS Touch ID / System Password on creation and every sign-in.",
                ),
                PasskeyProtectionMode::OsAndPin => tr_str(
                    &lang,
                    "双重本机验证：私钥同时由系统钥匙串与您的 PIN 加密，登录时需同时输入 PIN 并通过系统验证。",
                    "Dual-factor local protection: private key requires both your Passkey PIN and OS Touch ID / System Password on sign-in.",
                ),
                PasskeyProtectionMode::PasskeyPin | PasskeyProtectionMode::LegacyUnprotected => {
                    tr_str(
                        &lang,
                        "私钥使用 Argon2id + ChaCha20-Poly1305 经由您的 4 位以上 PIN 加密；每次登录必须输入正确 PIN。",
                        "Private key encrypted locally with Argon2id + ChaCha20-Poly1305 using your 4+ character PIN; required on every sign-in.",
                    )
                }
            };

            let mode_pills: Vec<Div> = mode_options
                .into_iter()
                .map(|(mode_opt, label)| {
                    let active = cur_mode == mode_opt;
                    div()
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(if active {
                            ob.surface_light()
                        } else {
                            ob.bg_canvas()
                        })
                        .border_1()
                        .border_color(if active {
                            ob.surface_light()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .text_size(px(12.0))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            ob.text_on_light()
                        } else {
                            ob.text_primary()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.create_mode = mode_opt;
                                this.create_error = None;
                                if !mode_opt.requires_pin() {
                                    this.create_pin_draft.zeroize();
                                    this.create_pin_confirm_draft.zeroize();
                                    if matches!(
                                        this.active_input,
                                        PasskeySettingsInputField::CreatePin
                                            | PasskeySettingsInputField::CreatePinConfirm
                                    ) {
                                        this.active_input = PasskeySettingsInputField::CreateName;
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .child(label.to_string())
                })
                .collect();

            create_rows.push(
                div()
                    .w_full()
                    .px(px(16.0))
                    .py(px(14.0))
                    .bg(ob.bg_control())
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(&lang, "通行密钥名称", "Passkey Name")),
                            )
                            .child(self.render_input_box(
                                PasskeySettingsInputField::CreateName,
                                &self.create_name_draft,
                                tr_str(
                                    &lang,
                                    "例如：MacBook Pro · 办公室",
                                    "e.g. MacBook Pro · Office",
                                ),
                                false,
                                pal,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(&lang, "验证保护方式", "Verification Protection")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .children(mode_pills),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(mode_desc),
                            ),
                    )
                    .when(cur_mode.requires_pin(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .child(tr_str(
                                                    &lang,
                                                    "设置通行密钥 PIN（至少 4 位）",
                                                    "Set Passkey PIN (at least 4 chars)",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_muted())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.create_show_pin =
                                                            !this.create_show_pin;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(if self.create_show_pin {
                                                    tr_str(&lang, "隐藏 PIN", "Hide PIN")
                                                } else {
                                                    tr_str(&lang, "显示 PIN", "Show PIN")
                                                }),
                                        ),
                                )
                                .child(self.render_input_box(
                                    PasskeySettingsInputField::CreatePin,
                                    self.create_pin_draft.as_str(),
                                    tr_str(&lang, "输入 4 位以上 PIN", "Enter 4+ char PIN"),
                                    !self.create_show_pin,
                                    pal,
                                    cx,
                                ))
                                .child(self.render_input_box(
                                    PasskeySettingsInputField::CreatePinConfirm,
                                    self.create_pin_confirm_draft.as_str(),
                                    tr_str(&lang, "再次输入以确认 PIN", "Confirm Passkey PIN"),
                                    !self.create_show_pin,
                                    pal,
                                    cx,
                                )),
                        )
                    })
                    .when_some(self.create_error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.danger())
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_canvas())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.close_create_form();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(&lang, "取消", "Cancel")),
                            )
                            .child(
                                div()
                                    .cursor_pointer()
                                    .px(px(14.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(ob.surface_light())
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_on_light())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.submit_create_form();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if self.is_registering {
                                        tr_str(&lang, "正在验证并创建...", "Verifying & Creating...")
                                    } else {
                                        tr_str(&lang, "验证身份并创建", "Verify & Create Passkey")
                                    }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let keys_body: AnyElement = if self.passkeys.is_empty() {
            settings_card(pal)
                .child(settings_empty_state(
                    IconName::Lock,
                    tr_str(
                        &lang,
                        "尚未绑定任何通行密钥。点击上方「创建新通行密钥」即可完成本机配置。",
                        "No passkeys registered yet. Click Create New Passkey above to set up this device.",
                    ),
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
                    let is_renaming = self.renaming_passkey_id == Some(id);
                    let is_upgrading = self.upgrading_passkey_id == Some(id);
                    let is_confirming_delete = self.confirm_delete_id == Some(id);
                    let is_local = pk.is_available_on_this_device;
                    let mode_opt = pk.protection_mode;
                    let is_legacy = mode_opt.is_some_and(|m| m.is_legacy());

                    let created_lbl = Self::format_unix_secs(pk.created_at);
                    let used_lbl = pk
                        .last_used_at
                        .map(Self::format_unix_secs)
                        .filter(|s| !s.is_empty());
                    let fp_lbl = pk
                        .credential_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|cid| {
                            let chars: Vec<char> = cid.chars().collect();
                            if chars.len() > 12 {
                                let head: String = chars[..7].iter().collect();
                                let tail: String = chars[chars.len() - 4..].iter().collect();
                                format!("{head}…{tail}")
                            } else {
                                cid.to_string()
                            }
                        });

                    let mut meta_parts: Vec<String> = vec!["ES256 (P-256)".to_string()];
                    if !created_lbl.is_empty() {
                        meta_parts.push(if zh {
                            format!("创建于 {created_lbl}")
                        } else {
                            format!("Created {created_lbl}")
                        });
                    }
                    meta_parts.push(match used_lbl {
                        Some(ts) => {
                            if zh {
                                format!("最近使用 {ts}")
                            } else {
                                format!("Last used {ts}")
                            }
                        }
                        None => tr_str(&lang, "尚未使用", "Never used").to_string(),
                    });
                    if let Some(fp) = fp_lbl {
                        meta_parts.push(format!("ID: {fp}"));
                    }
                    let meta_line = meta_parts.join(" · ");

                    div()
                        .w_full()
                        .px(px(16.0))
                        .py(px(13.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(tg_icon_rgba(
                                                    IconName::Verified,
                                                    15.0,
                                                    if is_local {
                                                        ob.success()
                                                    } else {
                                                        ob.text_muted()
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(pal.scaled_px(13.5)))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(pk.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .px(px(7.0))
                                                        .py(px(2.0))
                                                        .rounded(px(999.0))
                                                        .bg(if is_local {
                                                            TdesktopThemePalette::rgba_with_alpha(
                                                                pal.success,
                                                                0.16,
                                                            )
                                                        } else {
                                                            ob.bg_control_active()
                                                        })
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(if is_local {
                                                            ob.success()
                                                        } else {
                                                            ob.text_muted()
                                                        })
                                                        .child(if is_local {
                                                            tr_str(&lang, "本机可用", "This device")
                                                        } else {
                                                            tr_str(&lang, "其他设备", "Another device")
                                                        }),
                                                )
                                                .when_some(mode_opt, |el, mode| {
                                                    let fg = if mode.is_legacy() {
                                                        rgb(0xD97706)
                                                    } else {
                                                        rgb(pal.accent)
                                                    };
                                                    let bg = if mode.is_legacy() {
                                                        TdesktopThemePalette::rgba_with_alpha(
                                                            0xD97706, 0.16,
                                                        )
                                                    } else {
                                                        TdesktopThemePalette::rgba_with_alpha(
                                                            pal.accent, 0.14,
                                                        )
                                                    };
                                                    el.child(
                                                        div()
                                                            .px(px(7.0))
                                                            .py(px(2.0))
                                                            .rounded(px(999.0))
                                                            .bg(bg)
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(fg)
                                                            .child(mode.badge_localized(zh)),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(pal.scaled_px(11.5)))
                                                .text_color(ob.text_muted())
                                                .child(meta_line),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(is_local && is_legacy && !is_upgrading, |el| {
                                            el.child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                                        0xD97706, 0.16,
                                                    ))
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0xD97706))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.begin_upgrade(id);
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "升级保护", "Upgrade")),
                                            )
                                        })
                                        .when(!is_renaming, |el| {
                                            el.child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.bg_control_active())
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_primary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.begin_rename(id);
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "重命名", "Rename")),
                                            )
                                        })
                                        .when(!is_confirming_delete, |el| {
                                            el.child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.bg_control_active())
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.danger())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.confirm_delete_id = Some(id);
                                                            this.renaming_passkey_id = None;
                                                            this.upgrading_passkey_id = None;
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "移除", "Remove")),
                                            )
                                        }),
                                ),
                        )
                        .when(is_renaming, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .p(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(ob.bg_control())
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(div().flex_1().min_w(px(0.0)).child(
                                        self.render_input_box(
                                            PasskeySettingsInputField::RenameName,
                                            &self.rename_draft,
                                            tr_str(&lang, "输入新名称", "New passkey name"),
                                            false,
                                            pal,
                                            cx,
                                        ),
                                    ))
                                    .child(
                                        div()
                                            .cursor_pointer()
                                            .px(px(11.0))
                                            .py(px(7.0))
                                            .rounded(px(7.0))
                                            .bg(ob.surface_light())
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_on_light())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.submit_rename();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(&lang, "保存", "Save")),
                                    )
                                    .child(
                                        div()
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_canvas())
                                            .text_size(px(12.0))
                                            .text_color(ob.text_muted())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.cancel_rename();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(&lang, "取消", "Cancel")),
                                    ),
                            )
                        })
                        .when(is_upgrading, |el| {
                            let upg_mode = if self.upgrade_target_mode.requires_os_auth() && !os_avail
                            {
                                PasskeyProtectionMode::PasskeyPin
                            } else {
                                self.upgrade_target_mode
                            };
                            el.child(
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(ob.bg_control())
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_primary())
                                            .child(if upg_mode.requires_os_auth() {
                                                tr_str(
                                                    &lang,
                                                    "升级为系统钥匙串加密保护（点击确认后将触发触控 ID / 系统密码验证）",
                                                    "Upgrade to OS Keychain encryption (prompts Touch ID / OS password)",
                                                )
                                            } else {
                                                tr_str(
                                                    &lang,
                                                    "设置 4 位以上通行密钥 PIN 将旧版私钥加密升级",
                                                    "Set a 4+ char Passkey PIN to encrypt this legacy passkey",
                                                )
                                            }),
                                    )
                                    .when(upg_mode.requires_pin(), |pel| {
                                        pel.child(self.render_input_box(
                                            PasskeySettingsInputField::UpgradePin,
                                            self.upgrade_pin_draft.as_str(),
                                            tr_str(&lang, "设置 4 位以上 PIN", "Enter 4+ char PIN"),
                                            true,
                                            pal,
                                            cx,
                                        ))
                                        .child(self.render_input_box(
                                            PasskeySettingsInputField::UpgradePinConfirm,
                                            self.upgrade_pin_confirm_draft.as_str(),
                                            tr_str(&lang, "确认 PIN", "Confirm PIN"),
                                            true,
                                            pal,
                                            cx,
                                        ))
                                    })
                                    .when_some(self.upgrade_error.clone(), |eel, err| {
                                        eel.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.danger())
                                                .child(err),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .justify_end()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(6.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.bg_canvas())
                                                    .text_size(px(12.0))
                                                    .text_color(ob.text_muted())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.cancel_upgrade();
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "取消", "Cancel")),
                                            )
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(12.0))
                                                    .py(px(6.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.surface_light())
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_on_light())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.submit_upgrade();
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "确认升级", "Confirm Upgrade")),
                                            ),
                                    ),
                            )
                        })
                        .when(is_confirming_delete, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .p(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.10))
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        pal.danger, 0.28,
                                    ))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(12.0))
                                            .text_color(ob.danger())
                                            .child(tr_str(
                                                &lang,
                                                "确定要移除此通行密钥？移除后该设备将无法再用此密钥免密登录。",
                                                "Remove this passkey? This device will no longer be able to sign in with it.",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.bg_canvas())
                                                    .text_size(px(11.5))
                                                    .text_color(ob.text_primary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.confirm_delete_id = None;
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "取消", "Cancel")),
                                            )
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.danger())
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.confirm_delete_id = None;
                                                            if let Some(cid) =
                                                                this.credential_ids_by_id
                                                                    .get(&id)
                                                                    .cloned()
                                                            {
                                                                this.is_busy = true;
                                                                this.pending_delete_credential_id =
                                                                    Some(cid);
                                                                this.set_status(
                                                                    tr_str(
                                                                        &this.language_id,
                                                                        "正在从服务器移除通行密钥...",
                                                                        "Removing passkey from server...",
                                                                    ),
                                                                    false,
                                                                );
                                                            } else {
                                                                this.delete_passkey(id);
                                                            }
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(&lang, "确认移除", "Delete")),
                                            ),
                                    ),
                            )
                        })
                        .into_any_element()
                })
                .collect();
            settings_group_card(pal, rows)
        };

        settings_container(pal)
            .child(settings_section_block(
                tr_str(&lang, "通行密钥概览与说明", "Passkey Overview & Guide"),
                Some(tr_str(
                    &lang,
                    "基于 WebAuthn (ES256 / P-256) 与本机身份验证的规范免密登录",
                    "Standardized WebAuthn (ES256 / P-256) sign-in protected by local user verification",
                )),
                pal,
                settings_group_card(pal, overview_rows),
            ))
            .child(settings_section_block(
                tr_str(&lang, "创建通行密钥", "Create Passkey"),
                None,
                pal,
                settings_group_card(pal, create_rows),
            ))
            .when_some(self.status_message.clone(), |el, msg| {
                let is_err = self.status_is_error;
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(if is_err {
                            TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12)
                        } else {
                            TdesktopThemePalette::rgba_with_alpha(pal.success, 0.12)
                        })
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(if is_err { ob.danger() } else { ob.success() })
                        .child(msg),
                )
            })
            .when(self.orphan_local_count > 0, |el| {
                let n = self.orphan_local_count;
                let msg = if zh {
                    format!("检测到 {} 个本机残留通行密钥已在云端被删除，可一键清理。", n)
                } else {
                    format!(
                        "{} stale local passkey(s) no longer exist on the server.",
                        n
                    )
                };
                el.child(settings_group_card(
                    pal,
                    vec![settings_action_row_desc(
                        Some(IconName::DeleteTrash),
                        tr_str(&lang, "清理本机失效密钥", "Clean Up Stale Local Keys"),
                        Some(&msg),
                        tr_str(&lang, "清理", "Clean Up"),
                        pal,
                        true,
                        |this| {
                            this.pending_cleanup_orphans = true;
                        },
                        cx,
                    )],
                ))
            })
            .child(settings_section_block(
                tr_str(&lang, "已绑定的通行密钥", "Registered Passkeys"),
                Some(tr_str(
                    &lang,
                    "绿色标记「本机可用」表示当前电脑持有对应加密私钥；「其他设备」仅可在此远程吊销。",
                    "Keys marked 'This device' can sign in here; keys on other devices can be revoked remotely.",
                )),
                pal,
                keys_body,
            ))
            .into_any_element()
    }
}

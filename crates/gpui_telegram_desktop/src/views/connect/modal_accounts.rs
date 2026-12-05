//! Multi-Account Manager live actions (switch/activate, rename, revoke-with-fallback) and
//! Well-Known URL / `magpie://import` / OpenCode `auth.json` import flows for
//! [`ConnectProviderModal`] (`OC-F28`).

use std::collections::BTreeMap;

use gpui::{ClipboardItem, Context, WeakEntity};
use gpui_telegram_client::{ConnectExternalRequest, ConnectKeyRequest, PatchCredentialRequest};
use opencode_core::ConnectEvent;
use serde_json::json;

use crate::i18n::tr_str;

use super::accounts::{normalize_wellknown_url_input, parse_import_input, ImportPayloadPreview};
use super::catalog::{ConnectCatalogTab, ConnectModalTab};
use super::modal::{ConnectInputField, ConnectModalEvent, ConnectProviderModal};

impl ConnectProviderModal {
    // --- Multi-Account Manager Live Actions (Switch / Rename / Revoke-with-Fallback / + Add) ---

    pub fn switch_activate_account(&mut self, credential_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.error_banner = Some("Integrations client not connected".to_string());
            cx.notify();
            return;
        };
        self.accounts.busy_credential_id = Some(credential_id.clone());
        self.error_banner = None;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.activate_credential(&credential_id).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(updated) => {
                    this.accounts.apply_activated(updated);
                    this.status_banner = Some(
                        tr_str(&this.language_id, "已切换当前激活账号", "Switched active account")
                            .to_string(),
                    );
                    this.pending_event = Some(ConnectModalEvent::CredentialsChanged);
                    this.refresh_catalog(cx);
                    cx.notify();
                }
                Err(err) => {
                    this.accounts.busy_credential_id = None;
                    this.error_banner = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn submit_rename_account(&mut self, cx: &mut Context<Self>) {
        let Some(cid) = self.accounts.renaming_credential_id.clone() else {
            return;
        };
        let label = self.accounts.rename_draft.trim().to_string();
        if label.is_empty() {
            self.error_banner = Some(
                tr_str(&self.language_id, "账号名称不能为空", "Account name cannot be empty")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            self.error_banner = Some("Integrations client not connected".to_string());
            cx.notify();
            return;
        };
        self.accounts.busy_credential_id = Some(cid.clone());
        self.error_banner = None;
        let req = PatchCredentialRequest {
            label: Some(label),
            ..Default::default()
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.patch_credential(&cid, &req).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(updated) => {
                    this.accounts.apply_renamed(updated);
                    this.active_input = ConnectInputField::None;
                    this.status_banner = Some(
                        tr_str(&this.language_id, "账号名称已更新", "Account renamed").to_string(),
                    );
                    this.pending_event = Some(ConnectModalEvent::CredentialsChanged);
                    cx.notify();
                }
                Err(err) => {
                    this.accounts.busy_credential_id = None;
                    this.error_banner = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn confirm_and_remove_account(&mut self, cx: &mut Context<Self>) {
        let Some(cid) = self.accounts.confirm_remove_account() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            self.error_banner = Some("Integrations client not connected".to_string());
            cx.notify();
            return;
        };
        self.accounts.busy_credential_id = Some(cid.clone());
        self.error_banner = None;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.delete_credential(&cid).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(resp) => {
                    let fallback = this.accounts.apply_delete_result(&resp);
                    if let Some(ref fb_id) = fallback {
                        if resp.fallback_active_credential_id.is_none() {
                            this.switch_activate_account(fb_id.clone(), cx);
                        }
                    }
                    this.status_banner = Some(if fallback.is_some() {
                        tr_str(
                            &this.language_id,
                            "已撤销账号并自动切换到备用账号",
                            "Account revoked and switched to fallback account",
                        )
                        .to_string()
                    } else {
                        tr_str(&this.language_id, "账号已撤销移除", "Account revoked & removed")
                            .to_string()
                    });
                    this.pending_event = Some(ConnectModalEvent::CredentialsChanged);
                    this.refresh_catalog(cx);
                    cx.notify();
                }
                Err(err) => {
                    this.accounts.busy_credential_id = None;
                    this.error_banner = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Jumps from Multi-Account Manager `+ Add account` directly to the Providers tab.
    pub fn start_add_account(&mut self, integration_id: Option<String>, cx: &mut Context<Self>) {
        self.active_tab = ConnectModalTab::Providers;
        self.selected_provider_id = integration_id;
        self.selected_method_id = None;
        self.error_banner = None;
        let effects = self.machine.step(ConnectEvent::NavigateBack);
        self.execute_effects(effects, cx);
        cx.notify();
    }

    // --- Well-Known URL (/.well-known/opencode), magpie://import & auth.json ---

    pub fn submit_wellknown_origin(&mut self, cx: &mut Context<Self>) {
        let origin = match normalize_wellknown_url_input(&self.wellknown_url_draft) {
            Ok(url) => url,
            Err(err) => {
                self.error_banner = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            self.error_banner = Some("Integrations client not connected".to_string());
            cx.notify();
            return;
        };
        self.wellknown_loading = true;
        self.error_banner = None;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.register_wellknown(&origin).await;
            let _ = weak.update(app, |this, cx| {
                this.wellknown_loading = false;
                match res {
                    Ok(registered) => {
                        let new_id = registered.integration.id.clone();
                        this.wellknown_url_draft.clear();
                        this.status_banner = Some(format!(
                            "{}: {}",
                            tr_str(
                                &this.language_id,
                                "已发现组织配置 (/.well-known/opencode)",
                                "Discovered organization (/.well-known/opencode)"
                            ),
                            registered.integration.name
                        ));
                        this.selected_provider_id = Some(new_id);
                        this.active_tab = ConnectModalTab::Providers;
                        this.catalog_tab = ConnectCatalogTab::All;
                        this.refresh_catalog(cx);
                    }
                    Err(err) => {
                        this.error_banner = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_import_payload(&mut self, cx: &mut Context<Self>) {
        let preview = match parse_import_input(&self.import_payload_draft) {
            Ok(p) => p,
            Err(err) => {
                self.error_banner = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            self.error_banner = Some("Integrations client not connected".to_string());
            cx.notify();
            return;
        };
        self.import_loading = true;
        self.error_banner = None;

        match preview {
            ImportPayloadPreview::MagpieImportLink(spec) => {
                let provider_id = spec.id.clone();
                let label = Some(spec.name.clone());
                let mut metadata = BTreeMap::new();
                if let Some(ref url) = spec.chat_url {
                    metadata.insert("base_url".to_string(), json!(url));
                }
                if !spec.models.is_empty() {
                    metadata.insert("models".to_string(), json!(spec.models));
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                    let res = if let Some(key) = spec.api_key.filter(|k| !k.trim().is_empty()) {
                        let req = ConnectKeyRequest {
                            key,
                            method_id: Some("key".to_string()),
                            label,
                            fields: BTreeMap::new(),
                            metadata,
                            activate: Some(true),
                        };
                        client.connect_key(&provider_id, &req).await
                    } else {
                        let req = ConnectExternalRequest {
                            method_id: Some("external".to_string()),
                            label,
                            fields: BTreeMap::new(),
                            metadata,
                            activate: Some(true),
                            base_url: spec.chat_url,
                            discover: Some(true),
                        };
                        client.connect_external(&provider_id, &req).await
                    };
                    let _ = weak.update(app, |this, cx| {
                        this.import_loading = false;
                        match res {
                            Ok(cred) => {
                                this.import_payload_draft.clear();
                                this.accounts.apply_activated(cred);
                                this.status_banner = Some(
                                    tr_str(
                                        &this.language_id,
                                        "已通过 magpie://import 链接导入凭据",
                                        "Imported provider credential via magpie://import link",
                                    )
                                    .to_string(),
                                );
                                this.pending_event = Some(ConnectModalEvent::CredentialsChanged);
                                this.refresh_catalog(cx);
                            }
                            Err(err) => {
                                this.error_banner = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            ImportPayloadPreview::OpenCodeCredentialsJson {
                format_label,
                payload,
                ..
            } => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                    let res = client.import_credentials(&payload).await;
                    let _ = weak.update(app, |this, cx| {
                        this.import_loading = false;
                        match res {
                            Ok(resp) => {
                                this.import_payload_draft.clear();
                                this.status_banner = Some(format!(
                                    "{format_label}: {} imported, {} skipped",
                                    resp.imported_count, resp.skipped_count
                                ));
                                this.pending_event = Some(ConnectModalEvent::CredentialsChanged);
                                this.refresh_catalog(cx);
                            }
                            Err(err) => {
                                this.error_banner = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    pub fn export_credentials_to_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.export_credentials().await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(exported) => {
                    if let Ok(pretty) = serde_json::to_string_pretty(&exported) {
                        cx.write_to_clipboard(ClipboardItem::new_string(pretty.clone()));
                        this.status_banner = Some(format!(
                            "{} ({})",
                            tr_str(
                                &this.language_id,
                                "已复制 Fabushi 凭据 JSON (兼容 OpenCode 格式) 到剪贴板",
                                "Copied Fabushi Credentials JSON (OpenCode compat) to clipboard"
                            ),
                            exported.credentials.len()
                        ));
                        this.pending_event = Some(ConnectModalEvent::CopyText(pretty));
                    }
                    cx.notify();
                }
                Err(err) => {
                    this.error_banner = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

}

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::settings_theme_ui::{
    settings_card, settings_container, settings_empty_state,
};
use crate::views::settings::settings_type::SettingsSectionType;
use gpui::prelude::FluentBuilder;
use gpui::*;

/// Duration of the Settings rail search highlight reveal flash in milliseconds.
pub const SETTINGS_REVEAL_FLASH_MS: u64 = 1_800;

/// Active reveal flash highlight target triggered when jumping from Settings search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRevealFlash {
    pub entry_id: String,
    pub section: SettingsSectionType,
    pub started_at_ms: u64,
    pub flash_until_ms: u64,
}

impl SettingsRevealFlash {
    /// Creates a reveal flash window lasting `SETTINGS_REVEAL_FLASH_MS` (`1_800` ms).
    pub fn new(entry_id: impl Into<String>, section: SettingsSectionType, now_ms: u64) -> Self {
        Self {
            entry_id: entry_id.into(),
            section,
            started_at_ms: now_ms,
            flash_until_ms: now_ms.saturating_add(SETTINGS_REVEAL_FLASH_MS),
        }
    }

    /// Returns `true` while the reveal flash highlight is active at `now_ms`.
    pub const fn is_active(&self, now_ms: u64) -> bool {
        now_ms < self.flash_until_ms
    }
}

/// Offline / remote-unavailable state displayed instead of a blank Settings panel (`OC-F35`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsServerUnavailableState {
    pub endpoint: String,
    pub reason: String,
    pub retry_count: u32,
    pub is_retrying: bool,
}

impl SettingsServerUnavailableState {
    pub fn new(endpoint: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            reason: reason.into(),
            retry_count: 0,
            is_retrying: false,
        }
    }
}

/// Standalone fallback panel rendered when a remote Fabushi settings endpoint is unreachable.
pub struct SettingsServerUnavailable {
    pub state: SettingsServerUnavailableState,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
}

impl SettingsServerUnavailable {
    pub fn new(
        endpoint: impl Into<String>,
        reason: impl Into<String>,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
    ) -> Self {
        Self {
            state: SettingsServerUnavailableState::new(endpoint, reason),
            palette,
            language_id: language_id.into(),
        }
    }
}

/// Renders the remote-unavailable Settings fallback card with an actionable `Retry` button.
pub fn render_settings_server_unavailable<V: 'static>(
    state: &SettingsServerUnavailableState,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    on_retry: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let reason = if state.reason.trim().is_empty() {
        tr_str(
            lang,
            "无法连接发布士服务，请检查网络后重试。",
            "Fabushi server is temporarily unreachable. Please check your connection and retry.",
        )
        .to_string()
    } else {
        state.reason.clone()
    };
    settings_card(pal)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang,
                            "远程设置服务暂不可用",
                            "Settings Server Unavailable",
                        )),
                )
                .child(div().text_xs().text_color(ob.text_muted()).child(reason))
                .when(!state.endpoint.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(ob.text_secondary())
                            .child(state.endpoint.clone()),
                    )
                })
                .child(
                    div().pt(px(4.0)).flex().items_center().child(
                        div()
                            .id("settings-server-unavailable-retry-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.surface_light())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    on_retry(this, cx);
                                }),
                            )
                            .child(if state.is_retrying {
                                tr_str(lang, "正在重试...", "Retrying...")
                            } else {
                                tr_str(lang, "重试", "Retry")
                            }),
                    ),
                ),
        )
        .into_any_element()
}

#[derive(Debug, Clone)]
pub struct SearchResultItem {
    pub id: String,
    pub title: String,
    pub section: SettingsSectionType,
    pub subtitle: String,
    pub keywords: Vec<String>,
}

pub struct SettingsSearch {
    pub query: String,
    pub ime_preedit: Option<String>,
    pub all_entries: Vec<SearchResultItem>,
    pub results: Vec<SearchResultItem>,
    pub recent_entry_ids: Vec<String>,
    pub selected_index: usize,
    pub is_visible: bool,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_selected_section: Option<SettingsSectionType>,
    pub reveal_flash: Option<SettingsRevealFlash>,
    pub server_unavailable: Option<SettingsServerUnavailableState>,
}

impl SettingsSearch {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            ime_preedit: None,
            all_entries: Vec::new(),
            results: Vec::new(),
            recent_entry_ids: Vec::new(),
            selected_index: 0,
            is_visible: true,
            palette: TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 14, 12),
            language_id: "en".into(),
            pending_selected_section: None,
            reveal_flash: None,
            server_unavailable: None,
        }
    }

    pub fn with_default_entries() -> Self {
        let mut inst = Self::new();
        inst.init_search_index();
        inst.rebuild_results();
        inst
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        let mut inst = Self::with_default_entries();
        inst.palette = palette;
        inst.language_id = language_id.into();
        inst
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }
    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }
    pub fn take_selected_section(&mut self) -> Option<SettingsSectionType> {
        self.pending_selected_section.take()
    }
    pub fn search_query(&self) -> &str {
        self.query.as_str()
    }

    /// Filters settings by `query`, clearing any stale reveal flash when no entries match.
    pub fn filter_settings(&mut self, query: &str) -> &[SearchResultItem] {
        self.set_query(query);
        &self.results
    }

    /// Triggers a `1_800` ms highlight reveal flash on the selected settings entry.
    pub fn trigger_reveal_flash(
        &mut self,
        entry_id: impl Into<String>,
        section: SettingsSectionType,
        now_ms: u64,
    ) {
        self.reveal_flash = Some(SettingsRevealFlash::new(entry_id, section, now_ms));
    }

    /// Clears any active reveal flash immediately.
    pub fn clear_reveal_flash(&mut self) {
        self.reveal_flash = None;
    }

    /// Returns `true` iff `entry_id` is currently highlighted by an active reveal flash.
    pub fn is_entry_flashing(&self, entry_id: &str, now_ms: u64) -> bool {
        self.reveal_flash
            .as_ref()
            .is_some_and(|flash| flash.entry_id == entry_id && flash.is_active(now_ms))
    }

    /// Expires the reveal flash once `now_ms >= flash_until_ms`.
    pub fn tick_reveal_flash(&mut self, now_ms: u64) -> bool {
        if let Some(ref flash) = self.reveal_flash {
            if !flash.is_active(now_ms) {
                self.reveal_flash = None;
                return true;
            }
        }
        false
    }

    /// Marks the remote settings server as unavailable so a Retry panel renders instead of a blank view.
    pub fn set_server_unavailable(
        &mut self,
        endpoint: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.server_unavailable = Some(SettingsServerUnavailableState::new(endpoint, reason));
    }

    /// Clears the remote-unavailable banner after reconnection succeeds.
    pub fn clear_server_unavailable(&mut self) {
        self.server_unavailable = None;
    }

    /// Handles the `Retry` action on the `SettingsServerUnavailable` fallback panel.
    pub fn on_retry(&mut self) -> bool {
        if let Some(ref mut st) = self.server_unavailable {
            st.retry_count = st.retry_count.saturating_add(1);
            st.is_retrying = true;
            return true;
        }
        false
    }

    pub fn init_search_index(&mut self) {
        let rows: [(&str, &str, SettingsSectionType, &str, &[&str]); 23] = [
            (
                "ai_providers_magpie",
                "Providers",
                SettingsSectionType::AiProviders,
                "Settings > Providers",
                &[
                    "ai",
                    "magpie",
                    "provider",
                    "providers",
                    "subscription",
                    "model",
                    "api",
                    "key",
                    "deepseek",
                    "kimi",
                    "moonshot",
                    "zhipu",
                    "glm",
                    "qwen",
                    "openai",
                    "chatgpt",
                    "anthropic",
                    "claude",
                    "gemini",
                    "grok",
                    "opencode",
                    "cursor",
                    "cline",
                    "ollama",
                    "codex",
                    "masking",
                    "routing",
                    "服务商",
                    "供应商",
                    "模型",
                    "订阅",
                    "密钥",
                    "脱敏",
                    "路由",
                ],
            ),
            (
                "browser_settings",
                "Browser",
                SettingsSectionType::Browser,
                "Settings > Browser",
                &[
                    "browser",
                    "chromium",
                    "cef",
                    "engine",
                    "cookies",
                    "import",
                    "history",
                    "permissions",
                    "search",
                    "links",
                    "浏览器",
                    "引擎",
                    "导入",
                    "历史",
                    "权限",
                    "搜索引擎",
                    "链接",
                ],
            ),
            (
                "account_name",
                "Edit Name",
                SettingsSectionType::Information,
                "Account > Edit Profile",
                &[
                    "first",
                    "last",
                    "name",
                    "profile",
                    "编辑资料",
                    "姓名",
                    "昵称",
                    "个人资料",
                    "手机号",
                    "phone",
                ],
            ),
            (
                "account_username",
                "Username",
                SettingsSectionType::Information,
                "Account > Edit Profile",
                &["username", "handle", "用户名", "账号"],
            ),
            (
                "account_bio",
                "Bio",
                SettingsSectionType::Information,
                "Account > Edit Profile",
                &["bio", "about", "status", "简介", "签名", "个人简介"],
            ),
            (
                "notif_sounds",
                "Notifications & Sounds",
                SettingsSectionType::Notifications,
                "Settings > Notifications",
                &[
                    "sound",
                    "alert",
                    "ringtone",
                    "quiet",
                    "badge",
                    "通知",
                    "声音",
                    "消息提醒",
                    "免打扰",
                    "角标",
                ],
            ),
            (
                "privacy_2fa",
                "Two-Step Verification",
                SettingsSectionType::PrivacySecurity,
                "Settings > Privacy",
                &[
                    "password",
                    "2fa",
                    "security",
                    "cloud",
                    "privacy",
                    "隐私",
                    "安全",
                    "两步验证",
                    "云密码",
                ],
            ),
            (
                "privacy_blocked",
                "Blocked Users",
                SettingsSectionType::BlockedPeers,
                "Settings > Privacy > Blocked",
                &[
                    "block",
                    "blocked",
                    "blacklist",
                    "ban",
                    "黑名单",
                    "已屏蔽",
                    "屏蔽",
                    "拉黑",
                ],
            ),
            (
                "privacy_sessions",
                "Active Sessions & Devices",
                SettingsSectionType::ActiveSessions,
                "Settings > Privacy > Devices",
                &[
                    "session",
                    "device",
                    "terminate",
                    "login",
                    "活跃会话",
                    "设备",
                    "在线设备",
                    "登录",
                ],
            ),
            (
                "privacy_passcode",
                "Local Passcode Lock",
                SettingsSectionType::LocalPasscode,
                "Settings > Privacy",
                &[
                    "lock",
                    "passcode",
                    "pin",
                    "autolock",
                    "本地密码",
                    "锁屏",
                    "密码锁",
                    "自动锁定",
                ],
            ),
            (
                "privacy_ttl",
                "Auto-Delete Messages (Global TTL)",
                SettingsSectionType::GlobalTtl,
                "Settings > Privacy > Auto-Delete",
                &[
                    "ttl",
                    "autodelete",
                    "auto-delete",
                    "timer",
                    "自动删除",
                    "定时销毁",
                    "阅后即焚",
                ],
            ),
            (
                "privacy_passkeys",
                "Passkeys",
                SettingsSectionType::Passkeys,
                "Settings > Privacy",
                &[
                    "fido",
                    "webauthn",
                    "biometric",
                    "touch id",
                    "pin",
                    "passkey",
                    "通行密钥",
                    "通行密证",
                    "免密",
                    "触控",
                    "生物识别",
                    "指纹",
                ],
            ),
            (
                "privacy_websites",
                "Connected Websites",
                SettingsSectionType::Websites,
                "Settings > Privacy > Websites",
                &[
                    "website",
                    "bot",
                    "oauth",
                    "connected",
                    "授权网站",
                    "网站登录",
                ],
            ),
            (
                "chat_theme",
                "Chat Appearance & Theme",
                SettingsSectionType::Chat,
                "Settings > Chat Settings",
                &[
                    "theme",
                    "dark",
                    "night",
                    "font",
                    "wallpaper",
                    "enter",
                    "聊天设置",
                    "主题",
                    "深色",
                    "夜间",
                    "字体",
                    "壁纸",
                    "回车发送",
                ],
            ),
            (
                "folders_manage",
                "Chat Folders",
                SettingsSectionType::Folders,
                "Settings > Folders",
                &["folder", "filter", "tab", "聊天文件夹", "分组", "标签"],
            ),
            (
                "advanced_main",
                "Advanced & Connection",
                SettingsSectionType::Advanced,
                "Settings > Advanced",
                &[
                    "advanced",
                    "proxy",
                    "socks5",
                    "download",
                    "export",
                    "opengl",
                    "高级设置",
                    "代理",
                    "连接",
                    "下载",
                    "导出",
                    "硬件加速",
                ],
            ),
            (
                "storage_cache",
                "Local Storage & Cache",
                SettingsSectionType::LocalStorage,
                "Settings > Advanced > Storage",
                &[
                    "cache",
                    "storage",
                    "disk",
                    "clear",
                    "本地存储",
                    "缓存",
                    "清理",
                    "磁盘空间",
                ],
            ),
            (
                "power_saving",
                "Power Saving & Battery",
                SettingsSectionType::PowerSaving,
                "Settings > Advanced > Power Saving",
                &[
                    "power",
                    "battery",
                    "autoplay",
                    "animation",
                    "省电",
                    "电池",
                    "自动播放",
                    "动画",
                ],
            ),
            (
                "shortcuts_keys",
                "Keyboard Shortcuts",
                SettingsSectionType::Shortcuts,
                "Settings > Shortcuts",
                &["shortcut", "hotkey", "keyboard", "快捷键", "热键", "键盘"],
            ),
            (
                "fabushi_billing",
                "Subscription & Billing",
                SettingsSectionType::Billing,
                "Account > Subscription & Billing",
                &[
                    "billing",
                    "premium",
                    "subscription",
                    "plans",
                    "go",
                    "go plus",
                    "go teams",
                    "credits",
                    "balance",
                    "topup",
                    "wallet",
                    "invoice",
                    "receipt",
                    "api key",
                    "fb_sk",
                    "budget",
                    "redeem",
                    "auto-recharge",
                    "extra usage",
                    "stars",
                    "订阅",
                    "账单",
                    "会员",
                    "高级会员",
                    "额度",
                    "余额",
                    "充值",
                    "钱包",
                    "发票",
                    "密钥",
                    "预算",
                    "兑换码",
                    "星币",
                ],
            ),
            (
                "calls_device",
                "Call Audio & Video Settings",
                SettingsSectionType::Calls,
                "Settings > Calls",
                &[
                    "microphone",
                    "mic",
                    "speakers",
                    "camera",
                    "volume",
                    "p2p",
                    "通话",
                    "音视频",
                    "麦克风",
                    "扬声器",
                    "摄像头",
                ],
            ),
            (
                "business_tools",
                "Business Tools",
                SettingsSectionType::Business,
                "Settings > Business",
                &[
                    "business",
                    "hours",
                    "greeting",
                    "quick reply",
                    "商业",
                    "企业",
                    "快捷回复",
                    "营业时间",
                ],
            ),
            (
                "lang_picker",
                "Language",
                SettingsSectionType::Language,
                "Settings > Language",
                &[
                    "language",
                    "english",
                    "chinese",
                    "locale",
                    "语言",
                    "中文",
                    "英文",
                    "多语言",
                ],
            ),
        ];
        self.all_entries = rows
            .into_iter()
            .map(|(id, title, section, subtitle, kw)| SearchResultItem {
                id: id.into(),
                title: title.into(),
                section,
                subtitle: subtitle.into(),
                keywords: kw.iter().map(|s| (*s).to_string()).collect(),
            })
            .collect();
    }

    fn localized_labels<'a>(item: &'a SearchResultItem, lang: &str) -> (&'a str, &'a str) {
        if !lang.starts_with("zh") {
            return (&item.title, &item.subtitle);
        }
        match item.id.as_str() {
            "ai_providers_magpie" => ("服务商", "设置 > 服务商"),
            "browser_settings" => ("浏览器与内置引擎", "设置 > 浏览器"),
            "account_name" => ("编辑姓名与手机号", "账号 > 编辑资料"),
            "account_username" => ("用户名 (@Username)", "账号 > 编辑资料"),
            "account_bio" => ("个人简介 (Bio)", "账号 > 编辑资料"),
            "notif_sounds" => ("通知与声音", "设置 > 通知与声音"),
            "privacy_2fa" => ("两步验证与隐私安全", "设置 > 隐私与安全"),
            "privacy_blocked" => ("黑名单 (已屏蔽用户)", "设置 > 隐私与安全 > 黑名单"),
            "privacy_sessions" => ("活跃会话与登录设备", "设置 > 隐私与安全 > 活跃会话"),
            "privacy_passcode" => ("本地密码锁", "设置 > 隐私与安全 > 本地密码"),
            "privacy_ttl" => ("全局自动删除消息", "设置 > 隐私与安全 > 自动删除"),
            "privacy_passkeys" => ("通行密钥 (Passkeys)", "设置 > 隐私与安全"),
            "privacy_websites" => ("已授权网站", "设置 > 隐私与安全"),
            "chat_theme" => ("聊天外观、主题与回车发送", "设置 > 聊天设置"),
            "folders_manage" => ("聊天文件夹与分组", "设置 > 聊天文件夹"),
            "advanced_main" => ("高级设置、代理与导出", "设置 > 高级设置"),
            "storage_cache" => ("本地存储与缓存清理", "设置 > 高级设置 > 本地存储"),
            "power_saving" => ("省电模式与动画控制", "设置 > 高级设置 > 省电模式"),
            "shortcuts_keys" => ("键盘快捷键", "设置 > 快捷键"),
            "fabushi_billing" => ("订阅与账单", "账号 > 订阅与账单"),
            "calls_device" => ("音视频通话与设备设置", "设置 > 通话设置"),
            "business_tools" => ("商业版工具", "设置 > 商业版"),
            "lang_picker" => ("界面语言 (Language)", "设置 > 语言"),
            _ => (&item.title, &item.subtitle),
        }
    }

    pub fn index_item(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        section: SettingsSectionType,
    ) {
        let title_str = title.into();
        let keywords: Vec<String> = title_str
            .split_whitespace()
            .map(|w| w.to_lowercase())
            .collect();
        self.all_entries.push(SearchResultItem {
            id: id.into(),
            title: title_str,
            section,
            subtitle: subtitle.into(),
            keywords,
        });
    }

    pub fn search(&mut self, query: &str) -> Vec<SearchResultItem> {
        self.set_query(query);
        self.results.clone()
    }
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.rebuild_results();
    }

    pub fn handle_key_input(&mut self, key: &str) {
        if key == "backspace" {
            self.query.pop();
        } else if key == "escape" {
            self.query.clear();
            self.reveal_flash = None;
        } else if key == "down" {
            self.select_next();
            return;
        } else if key == "up" {
            self.select_prev();
            return;
        } else if key == "enter" {
            if let Some(sel) = self.selected_entry().cloned() {
                self.pending_selected_section = Some(sel.section);
                self.bump_recent_entry(&sel.id);
                self.trigger_reveal_flash(sel.id, sel.section, 0);
            }
            return;
        } else if key.chars().count() == 1 {
            self.query.push_str(key);
        }
        self.rebuild_results();
    }

    pub fn rebuild_results(&mut self) {
        let q = self.query.trim().to_lowercase();
        self.results = if q.is_empty() {
            self.all_entries.clone()
        } else {
            let mut scored: Vec<(u8, usize, SearchResultItem)> = self
                .all_entries
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    let (zh_title, zh_sub) = Self::localized_labels(item, "zh-CN");
                    let t_en = item.title.to_lowercase();
                    let t_zh = zh_title.to_lowercase();
                    let rank = if t_en.starts_with(&q) || t_zh.starts_with(&q) {
                        0
                    } else if t_en.contains(&q) || t_zh.contains(&q) {
                        1
                    } else if item.subtitle.to_lowercase().contains(&q)
                        || zh_sub.to_lowercase().contains(&q)
                        || item.keywords.iter().any(|k| k.to_lowercase().contains(&q))
                    {
                        2
                    } else {
                        3
                    };
                    (rank < 3).then_some((rank, idx, item.clone()))
                })
                .collect();
            scored.sort_by_key(|(rank, idx, _)| (*rank, *idx));
            scored.into_iter().map(|(_, _, item)| item).collect()
        };
        if self.results.is_empty() {
            self.reveal_flash = None;
        } else if let Some(ref flash) = self.reveal_flash {
            if !self.results.iter().any(|r| r.id == flash.entry_id) {
                self.reveal_flash = None;
            }
        }
        self.selected_index = 0;
    }

    pub fn bump_recent_entry(&mut self, entry_id: &str) {
        self.recent_entry_ids.retain(|id| id != entry_id);
        self.recent_entry_ids.insert(0, entry_id.to_string());
        if self.recent_entry_ids.len() > 10 {
            self.recent_entry_ids.truncate(10);
        }
    }

    pub fn select_next(&mut self) {
        if !self.results.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.results.len();
        }
    }
    pub fn select_prev(&mut self) {
        if !self.results.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.results.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }
    pub fn selected_entry(&self) -> Option<&SearchResultItem> {
        self.results.get(self.selected_index)
    }
    pub fn toggle_visibility(&mut self) {
        self.is_visible = !self.is_visible;
    }
}

impl Default for SettingsSearch {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SettingsSearch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let sel_idx = self.selected_index;
        let query_empty = self.query.is_empty();
        let hover_row = ob.hover();
        let hover_chip = ob.bg_control_hover();
        let flashed_entry_id = self.reveal_flash.as_ref().map(|f| f.entry_id.clone());

        if let Some(unavailable) = self.server_unavailable.clone() {
            return settings_container(pal)
                .child(render_settings_server_unavailable(
                    &unavailable,
                    pal,
                    &lang,
                    cx,
                    |this, cx| {
                        this.on_retry();
                        cx.notify();
                    },
                ))
                .into_any_element();
        }

        settings_container(pal)
            .child(
                div()
                    .cursor_text()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(tg_icon_rgba(IconName::Search, 14.0, ob.text_muted()))
                            .child(crate::components::ui::render_unified_single_line_input(
                                &self.query,
                                self.ime_preedit.as_deref(),
                                tr_str(&lang, "搜索设置...", "Search settings..."),
                                true,
                                false,
                                false,
                                13.5,
                                crate::components::ui::ImeAnchorKey::SettingsField,
                                &pal,
                            )),
                    )
                    .when(!query_empty, |el| {
                        el.child(
                            div()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.set_query("");
                                        this.clear_reveal_flash();
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::Close, 13.0, ob.text_muted())),
                        )
                    }),
            )
            .child(
                div().flex().flex_row().flex_wrap().gap(px(6.0)).children(
                    [
                        ("", tr_str(&lang, "全部", "All")),
                        ("privacy", tr_str(&lang, "隐私", "privacy")),
                        ("theme", tr_str(&lang, "主题", "theme")),
                        ("storage", tr_str(&lang, "存储", "storage")),
                        ("billing", tr_str(&lang, "订阅与账单", "billing")),
                        ("mic", tr_str(&lang, "通话", "mic")),
                        ("language", tr_str(&lang, "语言", "language")),
                    ]
                    .into_iter()
                    .map(|(q, lbl)| {
                        let active = self.query == q;
                        let active_bg = ob.surface_light();
                        div()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded_full()
                            .bg(if active { active_bg } else { ob.bg_surface() })
                            .border_1()
                            .border_color(if active {
                                active_bg
                            } else {
                                ob.frame_card_border()
                            })
                            .hover(move |s| s.bg(if active { active_bg } else { hover_chip }))
                            .text_xs()
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active {
                                ob.text_on_light()
                            } else {
                                ob.text_secondary()
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.set_query(q);
                                    cx.notify();
                                }),
                            )
                            .child(lbl.to_string())
                    }),
                ),
            )
            .child(if self.results.is_empty() {
                settings_empty_state(
                    IconName::Search,
                    tr_str(&lang, "无匹配设置项", "No matching settings found."),
                    pal,
                )
                .into_any_element()
            } else {
                settings_card(pal)
                    .children(self.results.iter().enumerate().map(|(idx, res)| {
                        let is_sel = idx == sel_idx;
                        let is_flashing = flashed_entry_id.as_deref() == Some(res.id.as_str());
                        let sec = res.section;
                        let rid = res.id.clone();
                        let (disp_title, disp_sub) = Self::localized_labels(res, &lang);
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .when(is_sel, |el| el.bg(ob.bg_control_hover()))
                            .when(is_flashing, |el| {
                                el.border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        pal.accent, 0.75,
                                    ))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                            })
                            .hover(move |s| s.bg(hover_row))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_index = idx;
                                    this.pending_selected_section = Some(sec);
                                    this.bump_recent_entry(&rid);
                                    this.trigger_reveal_flash(rid.clone(), sec, 0);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(disp_title.to_string()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ob.text_muted())
                                    .child(disp_sub.to_string()),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }
}

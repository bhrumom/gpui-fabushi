//! Two-view Site Information state machine & connection security classification matching OpenCode (`site.luau`).

use crate::engine::address::host_display;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteConnectionKind {
    Secure,
    Insecure,
    Local,
    File,
    Workspace,
}

impl SiteConnectionKind {
    pub fn classify(url: &str) -> Option<Self> {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("https://") {
            return Some(Self::Secure);
        }
        if lower.starts_with("file://") {
            return Some(Self::File);
        }
        if lower.starts_with("workspace://") || lower.starts_with("oc-preview://") || lower.starts_with("artifact://") {
            return Some(Self::Workspace);
        }
        if lower.starts_with("http://") {
            if let Some(parts) = host_display(trimmed) {
                let bare_host = if parts.host.starts_with('[') {
                    parts.host.split(']').next().map_or("", |s| &parts.host[..=s.len()])
                } else {
                    parts.host.split(':').next().unwrap_or(&parts.host)
                };
                if browser_policy::loopback_host(bare_host) {
                    return Some(Self::Local);
                }
            }
            return Some(Self::Insecure);
        }
        None
    }

    pub fn is_web(self) -> bool {
        matches!(self, Self::Secure | Self::Insecure | Self::Local)
    }

    pub fn title(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Secure, true) => "连接安全",
            (Self::Secure, false) => "Connection is secure",
            (Self::Insecure, true) => "连接不安全",
            (Self::Insecure, false) => "Connection is not secure",
            (Self::Local, true) => "本地连接",
            (Self::Local, false) => "Local connection",
            (Self::File, true) => "本地文件",
            (Self::File, false) => "Local file",
            (Self::Workspace, true) => "工作区预览",
            (Self::Workspace, false) => "Workspace preview",
        }
    }

    pub fn description(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Secure, true) => "你与此站点之间的数据传输已通过 HTTPS 加密。",
            (Self::Secure, false) => "Information sent to this site is encrypted via HTTPS.",
            (Self::Insecure, true) => "不要在此站点输入密码或银行卡等敏感信息。",
            (Self::Insecure, false) => "Do not enter sensitive information like passwords on this site.",
            (Self::Local, true) => "此页面由本机回环地址提供服务。",
            (Self::Local, false) => "This page is served locally from your machine.",
            (Self::File, true) => "正在查看来自本地磁盘的文件。",
            (Self::File, false) => "Viewing a file from local disk.",
            (Self::Workspace, true) => "在隔离的工作区上下文中预览文件。",
            (Self::Workspace, false) => "Previewing in an isolated workspace context.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteInfoStatus {
    Closed,
    Loading,
    Ready { cookies: usize },
    Failed,
    Clearing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteInfoState {
    pub status: SiteInfoStatus,
    pub attempt: u64,
    pub detailed: bool,
    pub last_clear_failed: bool,
}

impl Default for SiteInfoState {
    fn default() -> Self {
        Self {
            status: SiteInfoStatus::Closed,
            attempt: 0,
            detailed: false,
            last_clear_failed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteInfoEvent {
    Opened,
    Closed,
    SetDetailed(bool),
    Retry,
    LoadSucceeded { attempt: u64, cookies: usize },
    LoadFailed { attempt: u64 },
    ClearCookiesClicked,
    ClearCacheClicked,
    ClearSucceeded { attempt: u64 },
    ClearFailed { attempt: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteInfoEffect {
    LoadCookies { attempt: u64 },
    ClearCookies { attempt: u64 },
    ClearCache { attempt: u64 },
    NotifyClearFailed,
}

impl SiteInfoState {
    pub fn is_open(&self) -> bool {
        self.status != SiteInfoStatus::Closed
    }

    pub fn step(&mut self, event: SiteInfoEvent) -> Vec<SiteInfoEffect> {
        match event {
            SiteInfoEvent::Opened => {
                self.detailed = false;
                self.last_clear_failed = false;
                if matches!(self.status, SiteInfoStatus::Loading | SiteInfoStatus::Clearing) {
                    return Vec::new();
                }
                self.attempt = self.attempt.saturating_add(1);
                self.status = SiteInfoStatus::Loading;
                vec![SiteInfoEffect::LoadCookies { attempt: self.attempt }]
            }
            SiteInfoEvent::Closed => {
                self.status = SiteInfoStatus::Closed;
                self.detailed = false;
                Vec::new()
            }
            SiteInfoEvent::SetDetailed(detailed) => {
                self.detailed = detailed;
                Vec::new()
            }
            SiteInfoEvent::Retry => {
                if self.status == SiteInfoStatus::Failed {
                    self.attempt = self.attempt.saturating_add(1);
                    self.status = SiteInfoStatus::Loading;
                    vec![SiteInfoEffect::LoadCookies { attempt: self.attempt }]
                } else {
                    Vec::new()
                }
            }
            SiteInfoEvent::LoadSucceeded { attempt, cookies } => {
                if self.status == SiteInfoStatus::Loading && attempt == self.attempt {
                    self.status = SiteInfoStatus::Ready { cookies };
                }
                Vec::new()
            }
            SiteInfoEvent::LoadFailed { attempt } => {
                if self.status == SiteInfoStatus::Loading && attempt == self.attempt {
                    self.status = SiteInfoStatus::Failed;
                }
                Vec::new()
            }
            SiteInfoEvent::ClearCookiesClicked => {
                if matches!(self.status, SiteInfoStatus::Ready { .. }) {
                    self.attempt = self.attempt.saturating_add(1);
                    self.status = SiteInfoStatus::Clearing;
                    self.last_clear_failed = false;
                    vec![SiteInfoEffect::ClearCookies { attempt: self.attempt }]
                } else {
                    Vec::new()
                }
            }
            SiteInfoEvent::ClearCacheClicked => {
                if matches!(self.status, SiteInfoStatus::Ready { .. }) {
                    self.attempt = self.attempt.saturating_add(1);
                    self.status = SiteInfoStatus::Clearing;
                    self.last_clear_failed = false;
                    vec![SiteInfoEffect::ClearCache { attempt: self.attempt }]
                } else {
                    Vec::new()
                }
            }
            SiteInfoEvent::ClearSucceeded { attempt } => {
                if self.status == SiteInfoStatus::Clearing && attempt == self.attempt {
                    self.attempt = self.attempt.saturating_add(1);
                    self.status = SiteInfoStatus::Loading;
                    vec![SiteInfoEffect::LoadCookies { attempt: self.attempt }]
                } else {
                    Vec::new()
                }
            }
            SiteInfoEvent::ClearFailed { attempt } => {
                if self.status == SiteInfoStatus::Clearing && attempt == self.attempt {
                    self.last_clear_failed = true;
                    self.attempt = self.attempt.saturating_add(1);
                    self.status = SiteInfoStatus::Loading;
                    vec![
                        SiteInfoEffect::NotifyClearFailed,
                        SiteInfoEffect::LoadCookies { attempt: self.attempt },
                    ]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

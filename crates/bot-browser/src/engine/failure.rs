//! Plain-language load error and refusal classification matching OpenCode (`failure.luau`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadFailureKind {
    Unreachable,
    Offline,
    Slow,
    Insecure,
    Redirects,
    Blocked,
    Crashed,
    Unavailable,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadFailureInfo {
    pub kind: LoadFailureKind,
    pub reload: bool,
    pub code: Option<String>,
}

impl LoadFailureInfo {
    /// Classifies a Chromium `ERR_*` string, `page_crashed`, refusal code, or bare 3-digit HTTP status.
    /// Never echoes remote site text into the developer error code.
    pub fn classify(error_text: &str) -> Self {
        let trimmed = error_text.trim();
        if trimmed == "browser.restore.outside" || trimmed == "browser.restore.refused" {
            return Self { kind: LoadFailureKind::Unavailable, reload: false, code: None };
        }
        if trimmed == "browser.artifact.missing" {
            return Self { kind: LoadFailureKind::Unavailable, reload: true, code: None };
        }
        if trimmed == "page_crashed" {
            return Self { kind: LoadFailureKind::Crashed, reload: true, code: None };
        }
        if let Some(status) = extract_http_status(trimmed) {
            return Self { kind: LoadFailureKind::Generic, reload: true, code: Some(status) };
        }
        let code = extract_chromium_err_code(trimmed);
        let kind = code.as_deref().map(classify_chromium_code).unwrap_or(LoadFailureKind::Generic);
        Self { kind, reload: true, code }
    }

    pub fn title(&self, is_zh: bool) -> &'static str {
        match (self.kind, is_zh) {
            (LoadFailureKind::Unreachable, true) => "无法访问此页面",
            (LoadFailureKind::Unreachable, false) => "This site can't be reached",
            (LoadFailureKind::Offline, true) => "无网络连接",
            (LoadFailureKind::Offline, false) => "No internet connection",
            (LoadFailureKind::Slow, true) => "连接超时",
            (LoadFailureKind::Slow, false) => "Page took too long to respond",
            (LoadFailureKind::Insecure, true) => "此连接不是私密连接",
            (LoadFailureKind::Insecure, false) => "Connection is not private",
            (LoadFailureKind::Redirects, true) => "重定向次数过多",
            (LoadFailureKind::Redirects, false) => "Too many redirects",
            (LoadFailureKind::Blocked, true) => "页面已被拦截",
            (LoadFailureKind::Blocked, false) => "Page was blocked",
            (LoadFailureKind::Crashed, true) => "页面发生崩溃",
            (LoadFailureKind::Crashed, false) => "This page crashed",
            (LoadFailureKind::Unavailable, true) => "页面不可用",
            (LoadFailureKind::Unavailable, false) => "Page unavailable",
            (LoadFailureKind::Generic, true) => "无法加载此页面",
            (LoadFailureKind::Generic, false) => "Couldn't load this page",
        }
    }

    pub fn description(&self, is_zh: bool) -> &'static str {
        match (self.kind, is_zh) {
            (LoadFailureKind::Unreachable, true) => "请检查网址拼写是否正确，或确认该服务器当前正在运行。",
            (LoadFailureKind::Unreachable, false) => "Check the address for typos or make sure the server is running.",
            (LoadFailureKind::Offline, true) => "请检查你的网络或代理设置后重试。",
            (LoadFailureKind::Offline, false) => "Check your network or proxy connection and try again.",
            (LoadFailureKind::Slow, true) => "目标服务器响应时间过长，请稍后重新加载。",
            (LoadFailureKind::Slow, false) => "The server took too long to respond. Try reloading the page.",
            (LoadFailureKind::Insecure, true) => "该站点的安全证书无效或不受信任。",
            (LoadFailureKind::Insecure, false) => "The site's security certificate could not be verified.",
            (LoadFailureKind::Redirects, true) => "站点重定向循环，请尝试清除该站点 Cookie 后重试。",
            (LoadFailureKind::Redirects, false) => "This site redirected too many times. Try clearing its cookies.",
            (LoadFailureKind::Blocked, true) => "浏览器安全策略或目标站点阻止了此页面加载。",
            (LoadFailureKind::Blocked, false) => "This page was blocked by browser security policy or the site.",
            (LoadFailureKind::Crashed, true) => "渲染进程意外退出，点击重新加载以恢复页面。",
            (LoadFailureKind::Crashed, false) => "The page process stopped unexpectedly. Reload to restore it.",
            (LoadFailureKind::Unavailable, true) => "此页面地址当前不在允许范围内或已失效。",
            (LoadFailureKind::Unavailable, false) => "This page is no longer available in this workspace.",
            (LoadFailureKind::Generic, true) => "加载页面时遇到错误，请稍后重试。",
            (LoadFailureKind::Generic, false) => "Something went wrong while loading this page. Try reloading.",
        }
    }
}

pub fn refusal_message(code: &str, is_zh: bool) -> &'static str {
    match (code, is_zh) {
        ("browser.address.credentials", true) => "出于安全原因，不支持包含用户名或密码的网址，请移除凭据后重试。",
        ("browser.address.credentials", false) => "URLs with an embedded username or password are not supported.",
        ("browser.address.home", true) => "出于安全策略，不支持将主目录作为本地文件预览根目录。",
        ("browser.address.home", false) => "Local file previews are disabled when the workspace is your home folder.",
        ("browser.address.broad_workspace", true) => "当前目录范围过宽，无法直接预览本地文件。",
        ("browser.address.broad_workspace", false) => "Local file previews are disabled because the folder scope is too broad.",
        ("browser.address.workspace", true) => "仅支持打开 HTTP/HTTPS 网页及工作区允许范围内的文件。",
        ("browser.address.workspace", false) => "Only HTTP, HTTPS, and allowed workspace preview URLs are supported.",
        ("browser.proxy.required", true) => "此远程隔离标签页需要活动代理连接。",
        ("browser.proxy.required", false) => "This remote tab is paused until its proxy connection is active.",
        (_, true) => "内置浏览器仅支持打开 HTTP 和 HTTPS 网页地址。",
        (_, false) => "Only HTTP and HTTPS web addresses are supported in the built-in browser.",
    }
}

fn extract_http_status(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_digit() && bytes[1].is_ascii_digit() && bytes[2].is_ascii_digit() {
        if bytes.len() == 3 || !bytes[3].is_ascii_digit() {
            return Some(text[..3].to_owned());
        }
    }
    None
}

fn extract_chromium_err_code(text: &str) -> Option<String> {
    let start = text.find("ERR_")?;
    let rest = &text[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        .unwrap_or(rest.len());
    (end > 4).then(|| rest[..end].to_owned())
}

fn classify_chromium_code(code: &str) -> LoadFailureKind {
    if code.starts_with("ERR_CERT_")
        || code.starts_with("ERR_SSL_")
        || code.starts_with("ERR_INSECURE_RESPONSE")
        || code.starts_with("ERR_BAD_SSL_")
    {
        return LoadFailureKind::Insecure;
    }
    if matches!(
        code,
        "ERR_TIMED_OUT" | "ERR_CONNECTION_TIMED_OUT" | "ERR_DNS_TIMED_OUT"
    ) {
        return LoadFailureKind::Slow;
    }
    if matches!(
        code,
        "ERR_INTERNET_DISCONNECTED"
            | "ERR_NETWORK_CHANGED"
            | "ERR_NETWORK_ACCESS_DENIED"
            | "ERR_PROXY_CONNECTION_FAILED"
    ) {
        return LoadFailureKind::Offline;
    }
    if code == "ERR_TOO_MANY_REDIRECTS" {
        return LoadFailureKind::Redirects;
    }
    if code.starts_with("ERR_BLOCKED_BY_")
        || code.starts_with("ERR_UNSAFE_")
        || code.starts_with("ERR_DISALLOWED_URL_SCHEME")
        || code.starts_with("ERR_UNKNOWN_URL_SCHEME")
        || code.starts_with("ERR_ACCESS_DENIED")
    {
        return LoadFailureKind::Blocked;
    }
    if code.starts_with("ERR_NAME_NOT_RESOLVED")
        || code.starts_with("ERR_NAME_RESOLUTION_FAILED")
        || code.starts_with("ERR_CONNECTION_")
        || code.starts_with("ERR_ADDRESS_")
        || code.starts_with("ERR_TUNNEL_CONNECTION_FAILED")
        || code.starts_with("ERR_SOCKS_CONNECTION_")
        || code.starts_with("ERR_INVALID_URL")
    {
        return LoadFailureKind::Unreachable;
    }
    LoadFailureKind::Generic
}

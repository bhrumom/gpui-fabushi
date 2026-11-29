/**
 * Fabushi Desktop-aligned OAuth 2.1 Login & Consent HTML templates and
 * transparent legacy-origin HTML upgrader for Cloudflare Connect Gateway.
 *
 * Visual spec mirrors `crates/gpui_telegram_desktop/src/views/auth/auth_wizard_view.rs`,
 * `auth_wizard_tabs_render.rs`, and `theme/palette_presets.rs` (436px card, 74x74 #1E6BFF
 * rounded robot badge, Night/Day theme + ZH/EN pills, segmented tabs, crisp SVG QR codes).
 */

export function escapeHtml(raw) {
  return String(raw ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#x27;");
}

export function unescapeHtml(raw) {
  return String(raw ?? "")
    .replace(/&#x27;/gi, "'")
    .replace(/&#39;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&gt;/g, ">")
    .replace(/&lt;/g, "<")
    .replace(/&amp;/g, "&");
}

export const FABUSHI_ROBOT_SVG = `<svg width="38" height="38" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v3"/><circle cx="12" cy="2.5" r="1" fill="#FFFFFF" stroke="none"/><rect x="4" y="6.5" width="16" height="12.5" rx="4"/><circle cx="9.2" cy="12.5" r="1.4" fill="#FFFFFF" stroke="none"/><circle cx="14.8" cy="12.5" r="1.4" fill="#FFFFFF" stroke="none"/><path d="M9.5 16h5"/><path d="M2.2 11.5v2.5"/><path d="M21.8 11.5v2.5"/></svg>`;

export const FABUSHI_OAUTH_CSS = `
<style>
  :root {
    color-scheme: dark light;
    --bg: #121212;
    --card: #1a1a1d;
    --card-border: rgba(255, 255, 255, 0.10);
    --card-shadow: 0 20px 56px rgba(0, 0, 0, 0.45);
    --surface: #222226;
    --surface-hover: #2c2c30;
    --pill-active: #2e2e34;
    --pill-shadow: 0 2px 6px rgba(0, 0, 0, 0.30);
    --input-bg: #161619;
    --input-border: rgba(255, 255, 255, 0.12);
    --fg: #f5f5f5;
    --muted: #a3a3a8;
    --accent: #1e6bff;
    --accent-hover: #1884fc;
    --alipay: #1677ff;
    --alipay-hover: #1065e8;
    --danger: #ff6463;
    --danger-bg: rgba(255, 100, 99, 0.12);
    --danger-border: rgba(255, 100, 99, 0.36);
    --ok: #00ba69;
    --mono: #6ca6ff;
  }
  @media (prefers-color-scheme: light) {
    :root:not([data-theme="dark"]) {
      --bg: #f3f4f6;
      --card: #ffffff;
      --card-border: rgba(28, 28, 30, 0.08);
      --card-shadow: 0 18px 48px rgba(15, 23, 42, 0.10);
      --surface: #f2f3f5;
      --surface-hover: #e7e9ee;
      --pill-active: #ffffff;
      --pill-shadow: 0 2px 6px rgba(15, 23, 42, 0.08);
      --input-bg: #f7f8fa;
      --input-border: rgba(28, 28, 30, 0.12);
      --fg: #1c1c1e;
      --muted: #6e6e73;
      --accent: #1e6bff;
      --accent-hover: #155ce0;
      --danger: #e53935;
      --danger-bg: rgba(229, 57, 53, 0.09);
      --danger-border: rgba(229, 57, 53, 0.32);
      --mono: #1e6bff;
    }
  }
  :root[data-theme="light"] {
    --bg: #f3f4f6;
    --card: #ffffff;
    --card-border: rgba(28, 28, 30, 0.08);
    --card-shadow: 0 18px 48px rgba(15, 23, 42, 0.10);
    --surface: #f2f3f5;
    --surface-hover: #e7e9ee;
    --pill-active: #ffffff;
    --pill-shadow: 0 2px 6px rgba(15, 23, 42, 0.08);
    --input-bg: #f7f8fa;
    --input-border: rgba(28, 28, 30, 0.12);
    --fg: #1c1c1e;
    --muted: #6e6e73;
    --accent: #1e6bff;
    --accent-hover: #155ce0;
    --danger: #e53935;
    --danger-bg: rgba(229, 57, 53, 0.09);
    --danger-border: rgba(229, 57, 53, 0.32);
    --mono: #1e6bff;
  }
  * { box-sizing: border-box; }
  html, body { height: 100%; margin: 0; }
  body {
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Segoe UI", Roboto, "Microsoft YaHei", sans-serif;
    background: var(--bg);
    color: var(--fg);
    display: flex;
    min-height: 100vh;
    align-items: center;
    justify-content: center;
    padding: 20px;
    -webkit-font-smoothing: antialiased;
  }
  .fb-card {
    width: 100%;
    max-width: 436px;
    background: var(--card);
    border: 1px solid var(--card-border);
    border-radius: 16px;
    padding: 26px 32px 30px;
    box-shadow: var(--card-shadow);
    display: flex;
    flex-direction: column;
    align-items: center;
  }
  .fb-card--wide { max-width: 500px; align-items: stretch; }
  .fb-top {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 18px;
  }
  .fb-brand {
    font-size: 12px;
    font-weight: 500;
    color: var(--muted);
    letter-spacing: 0.01em;
  }
  .fb-top-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .fb-pill-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 5px 10px;
    border-radius: 999px;
    background: var(--surface);
    border: 1px solid var(--card-border);
    color: var(--fg);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    transition: background 0.15s ease;
  }
  .fb-pill-btn:hover { background: var(--surface-hover); }
  .fb-hero {
    width: 74px;
    height: 74px;
    border-radius: 20px;
    background: var(--accent);
    box-shadow: 0 8px 20px rgba(30, 107, 255, 0.30);
    display: flex;
    align-items: center;
    justify-content: center;
    margin: 2px auto 14px;
  }
  .fb-hero--sm { width: 52px; height: 52px; border-radius: 14px; margin: 0 auto 12px; }
  .fb-hero--sm svg { width: 28px; height: 28px; }
  .fb-title {
    margin: 0 0 8px;
    font-size: 19px;
    font-weight: 650;
    text-align: center;
    letter-spacing: -0.01em;
  }
  .fb-client-bar {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    padding: 7px 12px;
    border-radius: 10px;
    background: var(--surface);
    border: 1px solid var(--card-border);
    font-size: 12.5px;
    color: var(--muted);
    margin-bottom: 14px;
  }
  .fb-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--ok);
    flex-shrink: 0;
  }
  .fb-client-name { color: var(--fg); font-weight: 600; }
  .fb-tabs {
    width: 100%;
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 3px;
    padding: 3px;
    border-radius: 10px;
    background: var(--surface);
    border: 1px solid var(--card-border);
    margin-bottom: 14px;
  }
  .fb-tabs--two { grid-template-columns: repeat(2, 1fr); }
  .fb-tab {
    height: 32px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: var(--muted);
    font-size: 12.5px;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.15s ease;
    white-space: nowrap;
  }
  .fb-tab:hover { color: var(--fg); }
  .fb-tab.is-active {
    background: var(--pill-active);
    color: var(--fg);
    font-weight: 600;
    box-shadow: var(--pill-shadow);
  }
  .fb-err {
    width: 100%;
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 9px 11px;
    border-radius: 10px;
    background: var(--danger-bg);
    border: 1px solid var(--danger-border);
    color: var(--danger);
    font-size: 12.5px;
    line-height: 1.45;
    margin-bottom: 12px;
  }
  .fb-err[hidden] { display: none; }
  .fb-panel { width: 100%; }
  .fb-panel[hidden] { display: none; }
  .fb-field {
    position: relative;
    margin-bottom: 10px;
  }
  .fb-input {
    width: 100%;
    height: 42px;
    padding: 0 38px 0 14px;
    border-radius: 10px;
    border: 1px solid var(--input-border);
    background: var(--input-bg);
    color: var(--fg);
    font-size: 13.5px;
    outline: none;
    transition: border-color 0.15s ease, box-shadow 0.15s ease;
  }
  .fb-input::placeholder { color: var(--muted); }
  .fb-input:focus {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px rgba(30, 107, 255, 0.18);
  }
  .fb-input-icon {
    position: absolute;
    right: 11px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: none;
    padding: 4px;
    cursor: default;
  }
  .fb-input-icon--btn { cursor: pointer; border-radius: 6px; }
  .fb-input-icon--btn:hover { color: var(--fg); background: var(--surface); }
  .fb-tfa-link {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    background: none;
    border: none;
    padding: 2px 0;
    margin: 2px 0 8px;
    color: var(--muted);
    font-size: 12px;
    cursor: pointer;
  }
  .fb-tfa-link:hover { color: var(--fg); }
  .fb-btn {
    width: 100%;
    height: 42px;
    border: none;
    border-radius: 10px;
    background: var(--accent);
    color: #ffffff;
    font-size: 14px;
    font-weight: 600;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    text-decoration: none;
    transition: background 0.15s ease, opacity 0.15s ease;
    margin-top: 6px;
  }
  .fb-btn:hover { background: var(--accent-hover); }
  .fb-btn:disabled, .fb-btn.is-disabled { opacity: 0.58; cursor: not-allowed; pointer-events: none; }
  .fb-btn--alipay { background: var(--alipay); }
  .fb-btn--alipay:hover { background: var(--alipay-hover); }
  .fb-btn--sec {
    background: var(--surface);
    color: var(--fg);
    border: 1px solid var(--card-border);
    height: 38px;
    font-size: 13px;
    font-weight: 500;
  }
  .fb-btn--sec:hover { background: var(--surface-hover); }
  .fb-qr-wrap {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
  }
  .fb-qr-card {
    width: 204px;
    height: 204px;
    border-radius: 14px;
    background: #ffffff;
    border: 1px solid rgba(0, 0, 0, 0.08);
    box-shadow: 0 6px 18px rgba(0, 0, 0, 0.14);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 10px;
    margin: 4px auto 12px;
    overflow: hidden;
  }
  .fb-qr-card svg { width: 184px; height: 184px; display: block; }
  .qr-placeholder {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .alipay-badge-lg {
    width: 44px;
    height: 44px;
    border-radius: 12px;
    background: #1677ff;
    color: #fff;
    font-size: 22px;
    font-weight: 700;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .fb-qr-hint {
    font-size: 12.5px;
    color: var(--muted);
    line-height: 1.5;
    margin: 0 0 12px;
  }
  .fb-foot {
    margin-top: 16px;
    font-size: 11px;
    color: var(--muted);
    text-align: center;
    word-break: break-all;
    opacity: 0.85;
  }
  /* Consent & legacy compatibility classes */
  .card { width:100%; max-width:500px; background:var(--card); border:1px solid var(--card-border); border-radius:16px; padding:26px 30px; box-shadow:var(--card-shadow); }
  .badge { display:inline-flex; align-items:center; gap:6px; background:rgba(30,107,255,.14); color:#6ca6ff; border:1px solid rgba(30,107,255,.32); padding:4px 10px; border-radius:999px; font-size:12px; font-weight:600; }
  h1 { font-size:19px; font-weight:650; margin:12px 0 6px; letter-spacing:-0.01em; }
  .sub { color:var(--muted); font-size:13px; margin:0 0 16px; line-height:1.55; }
  .err { background:var(--danger-bg); border:1px solid var(--danger-border); color:var(--danger); border-radius:10px; padding:10px 12px; font-size:13px; margin-bottom:14px; }
  .box { border:1px solid var(--card-border); border-radius:12px; padding:12px 14px; margin-top:12px; background:var(--surface); }
  .chk { display:flex; align-items:flex-start; gap:10px; padding:8px 0; border-bottom:1px solid var(--card-border); font-size:13px; cursor:pointer; }
  .chk:last-child { border-bottom:none; padding-bottom:2px; }
  .chk input { margin-top:2px; accent-color:var(--accent); }
  .mono { font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:11.5px; color:var(--mono); word-break:break-all; }
  .btn-row { display:flex; gap:10px; margin-top:18px; }
  .btn-sec { flex:1; height:42px; padding:0 16px; border:1px solid var(--card-border); border-radius:10px; background:var(--surface); color:var(--fg); font-size:14px; font-weight:600; cursor:pointer; }
  .btn-sec:hover { background:var(--surface-hover); }
  .btn-pri { flex:2; height:42px; padding:0 16px; border:none; border-radius:10px; background:var(--accent); color:#fff; font-size:14px; font-weight:600; cursor:pointer; }
  .btn-pri:hover { background:var(--accent-hover); }
</style>
`;

export function renderDesktopOAuthLoginHtml({
  txId,
  csrfToken,
  pairToken = "",
  clientName = "MCP Client",
  clientId = "",
  errorMsg = "",
}) {
  const txEsc = escapeHtml(txId);
  const csrfEsc = escapeHtml(csrfToken);
  const pairEsc = escapeHtml(pairToken);
  const clientNameEsc = escapeHtml(clientName);
  const clientIdEsc = escapeHtml(clientId);
  const errEsc = escapeHtml(errorMsg);
  const hasPair = Boolean(pairToken);

  const tabsHtml = hasPair
    ? `<div class="fb-tabs" role="tablist">
        <button type="button" class="fb-tab is-active" role="tab" aria-selected="true" data-fb-tab="password" data-i18n="tabPwd">密码登录</button>
        <button type="button" class="fb-tab" role="tab" aria-selected="false" data-fb-tab="alipay" data-i18n="tabAlipay">支付宝扫码</button>
        <button type="button" class="fb-tab" role="tab" aria-selected="false" data-fb-tab="qr" data-i18n="tabQr">客户端扫码</button>
      </div>`
    : "";

  const alipayAndQrPanels = hasPair
    ? `
      <div class="fb-panel" data-fb-panel="alipay" hidden>
        <div class="fb-qr-wrap">
          <div id="fb-alipay-qr" class="fb-qr-card"><div class="qr-placeholder"><span class="alipay-badge-lg">支</span></div></div>
          <p id="fb-alipay-status" class="fb-qr-hint" data-i18n="alipayWait">请使用手机支付宝 App 扫码登录</p>
          <a id="fb-alipay-open" class="fb-btn fb-btn--alipay is-disabled" href="#" target="_blank" rel="noopener noreferrer" data-i18n="alipayOpen">在浏览器打开支付宝授权</a>
          <button id="fb-alipay-refresh" type="button" class="fb-btn fb-btn--sec" data-i18n="alipayRefresh">刷新二维码</button>
        </div>
      </div>

      <div class="fb-panel" data-fb-panel="qr" hidden>
        <div class="fb-qr-wrap">
          <div id="fb-app-qr" class="fb-qr-card"><div class="qr-placeholder"><span class="alipay-badge-lg" style="background:#1E6BFF">F</span></div></div>
          <p id="fb-app-status" class="fb-qr-hint" data-i18n="qrHint">在已登录的 Fabushi 桌面/手机端扫描二维码或确认配对码</p>
          <form id="fb-qr-form" method="post" action="/oauth/authorize/login" style="width:100%;">
            <input type="hidden" name="tx_id" value="${txEsc}" />
            <input type="hidden" name="csrf_token" value="${csrfEsc}" />
            <input type="hidden" name="pair_token" value="${pairEsc}" />
            <button type="submit" class="fb-btn" data-i18n="qrConfirmBtn">我已在 Fabushi 确认</button>
          </form>
          <button id="fb-app-copy" type="button" class="fb-btn fb-btn--sec" data-i18n="qrCopy">复制配对链接</button>
        </div>
      </div>`
    : "";

  return `<!DOCTYPE html>
<html lang="zh-CN" data-fabushi-oauth-ui="v2">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Fabushi 登录 / Sign In</title>
  ${FABUSHI_OAUTH_CSS}
</head>
<body>
  <main id="fb-oauth-root" class="fb-card" data-tx-id="${txEsc}" data-csrf-token="${csrfEsc}" data-pair-token="${pairEsc}">
    <div class="fb-top">
      <span class="fb-brand">Fabushi • Official MCP</span>
      <div class="fb-top-actions">
        <button id="fb-theme-btn" type="button" class="fb-pill-btn" aria-label="Toggle theme">
          <svg id="fb-icon-sun" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>
          <svg id="fb-icon-moon" style="display:none" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>
          <span id="fb-theme-label">日间</span>
        </button>
        <button id="fb-lang-btn" type="button" class="fb-pill-btn">EN</button>
      </div>
    </div>

    <div class="fb-hero">${FABUSHI_ROBOT_SVG}</div>
    <h1 class="fb-title" data-i18n="pwdTitle">登录 Fabushi 账号</h1>

    <div class="fb-client-bar" title="${clientIdEsc}">
      <span class="fb-dot"></span>
      <span data-i18n="badge">授权给</span>
      <span class="fb-client-name">${clientNameEsc}</span>
    </div>

    ${tabsHtml}

    <div id="fb-error-box" class="fb-err" role="alert"${errorMsg ? "" : " hidden"}>
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" style="flex-shrink:0;margin-top:2px" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="m15 9-6 6M9 9l6 6"/></svg>
      <span id="fb-error-text">${errEsc}</span>
    </div>

    <div class="fb-panel" data-fb-panel="password">
      <form id="fb-login-form" method="post" action="/oauth/authorize/login" novalidate>
        <input type="hidden" name="tx_id" value="${txEsc}" />
        <input type="hidden" name="csrf_token" value="${csrfEsc}" />
        <input id="fb-password-hidden" type="hidden" name="password" value="" disabled />
        <input id="fb-verifier-hidden" type="hidden" name="auth_verifier_b64" value="" disabled />

        <div class="fb-field">
          <input id="fb-username" class="fb-input" type="text" name="username" required autocomplete="username" placeholder="用户名或邮箱" data-i18n-ph="userPh" />
          <span class="fb-input-icon" aria-hidden="true">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="8" r="4"/><path d="M4 20a8 8 0 0 1 16 0"/></svg>
          </span>
        </div>

        <div class="fb-field">
          <input id="fb-password-visible" class="fb-input" type="password" name="password" required autocomplete="current-password" placeholder="密码" data-i18n-ph="pwdPh" />
          <button id="fb-pwd-eye" class="fb-input-icon fb-input-icon--btn" type="button" aria-label="Show password" aria-pressed="false">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>
          </button>
        </div>

        <button id="fb-tfa-toggle" type="button" class="fb-tfa-link" data-i18n="tfaToggleShow">填写两步验证云密码（如已开启）</button>
        <div id="fb-tfa-wrap" class="fb-field" hidden>
          <input class="fb-input" type="password" name="cloud_password" autocomplete="off" placeholder="两步验证云密码" data-i18n-ph="tfaPh" />
          <span class="fb-input-icon" aria-hidden="true">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="11" width="16" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/></svg>
          </span>
        </div>

        <button id="fb-submit-btn" type="submit" class="fb-btn">
          <span id="fb-submit-label" data-i18n="submitIdle">登录并继续</span>
        </button>
      </form>
    </div>

    ${alipayAndQrPanels}

    ${clientId ? `<div class="fb-foot">Client ID: ${clientIdEsc}</div>` : ""}
  </main>
  <script defer src="/oauth/assets/oauth-ui.js"></script>
</body>
</html>`;
}

function extractHiddenValue(html, name) {
  const re = new RegExp(`name=["']${name}["']\\s+value=["']([^"']*)["']`, "i");
  const m = html.match(re);
  return m ? unescapeHtml(m[1]) : "";
}

/**
 * Extracts OAuth transaction context from legacy gpui_telegram_server (v1.6.x)
 * login HTML so Cloudflare Workers can upgrade it to the desktop-aligned UI
 * with client-side Split-Key V2 derivation and Alipay/App QR login.
 */
export function extractLegacyLoginContext(rawHtml) {
  if (typeof rawHtml !== "string") return null;
  if (rawHtml.includes('data-fabushi-oauth-ui="v2"')) return null;
  if (!rawHtml.includes('action="/oauth/authorize/login"')) return null;

  const txId = extractHiddenValue(rawHtml, "tx_id");
  const csrfToken = extractHiddenValue(rawHtml, "csrf_token");
  if (!txId || !csrfToken) return null;

  const pairToken = extractHiddenValue(rawHtml, "pair_token");
  const h1Match = rawHtml.match(/<h1>\s*登录以授权\s*([\s\S]*?)<\/h1>/i);
  const clientName = h1Match ? unescapeHtml(h1Match[1].trim()) : "MCP Client";

  const subMatch = rawHtml.match(/<p class="sub">[\s\S]*?<span class="mono">([\s\S]*?)<\/span>/i);
  const clientId = subMatch ? unescapeHtml(subMatch[1].trim()) : "";

  const errMatch = rawHtml.match(/<div class="err">([\s\S]*?)<\/div>/i);
  const errorMsg = errMatch ? unescapeHtml(errMatch[1].trim()) : "";

  return { txId, csrfToken, pairToken, clientName, clientId, errorMsg };
}

/**
 * Upgrades legacy OAuth login/consent/error HTML returned by older origin servers
 * while leaving already-upgraded (`data-fabushi-oauth-ui="v2"`) pages intact.
 */
export function upgradeLegacyOAuthHtml(rawHtml, publicHost) {
  if (typeof rawHtml !== "string" || !rawHtml) return rawHtml;
  const httpsHtml = publicHost
    ? rawHtml.split(`http://${publicHost}`).join(`https://${publicHost}`)
    : rawHtml;

  if (httpsHtml.includes('data-fabushi-oauth-ui="v2"')) {
    return httpsHtml;
  }

  const loginCtx = extractLegacyLoginContext(httpsHtml);
  if (loginCtx) {
    return renderDesktopOAuthLoginHtml(loginCtx);
  }

  // Upgrade legacy Consent / Error HTML styling cleanly without altering any form inputs.
  if (
    httpsHtml.includes('action="/oauth/authorize/approve"') ||
    httpsHtml.includes("Fabushi OAuth Error")
  ) {
    let upgraded = httpsHtml.replace(/<style>[\s\S]*?<\/style>/i, FABUSHI_OAUTH_CSS.trim());
    upgraded = upgraded.replace(
      /<div class="card">/i,
      `<div class="card"><div class="fb-hero fb-hero--sm">${FABUSHI_ROBOT_SVG}</div>`,
    );
    return upgraded;
  }

  return httpsHtml;
}

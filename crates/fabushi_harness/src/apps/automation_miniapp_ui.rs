//! Pure-Rust generator for interactive Apple-Shortcuts-inspired Automation Plugin Mini-App UIs
//! (`ui/web/index.html`) wired directly to the `fabushi.host.v1` `workflow.trigger` bridge.
//!
//! Output is 100% self-contained (zero external URLs/CDNs, zero dynamic code execution, strict
//! HTML/JS escaping, BiDi-sanitized) so packaged `.zip` plugins pass `archive_normalize` and
//! Stage-1 `run_preflight_fapp` with zero blockers or warnings.

use serde_json::{Value, json};

use super::archive_automations::PluginAutomationSpec;
use crate::scheduler::ScheduleSpec;

fn strip_bidi_and_controls(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            !browser_policy::is_bidi_control(c)
                && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}')
                && (!c.is_control() || matches!(c, '\n' | '\t'))
        })
        .collect()
}

fn escape_html(raw: &str) -> String {
    let clean = strip_bidi_and_controls(raw);
    let mut out = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_json_for_script(val: &Value) -> String {
    serde_json::to_string(val)
        .unwrap_or_else(|_| "null".to_string())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn format_schedule_summary(schedule: Option<&ScheduleSpec>) -> String {
    match schedule {
        Some(ScheduleSpec::Cron { expression, timezone }) => {
            let expr = strip_bidi_and_controls(expression.trim());
            match timezone.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(tz) => format!("Cron: {expr} ({})", strip_bidi_and_controls(tz)),
                None => format!("Cron: {expr}"),
            }
        }
        Some(ScheduleSpec::Interval { every_ms, .. }) => {
            let secs = (*every_ms / 1_000).max(1);
            if secs % 3600 == 0 {
                format!("每 {} 小时", secs / 3600)
            } else if secs % 60 == 0 {
                format!("每 {} 分钟", secs / 60)
            } else {
                format!("每 {secs} 秒")
            }
        }
        Some(ScheduleSpec::OnceAt { run_at_ms }) => format!("单次定时 @ {run_at_ms}"),
        None => "手动一键运行 / Manual".to_string(),
    }
}

/// Synthesizes a responsive, CSP-safe, zero-external-dependency Mini-App HTML page (`ui/web/index.html`)
/// for an automation plugin, wired to the real `fabushi.host.v1` `workflow.trigger` host bridge.
pub fn synthesize_automation_miniapp_html(
    name: &str,
    description: &str,
    version: &str,
    app_id: &str,
    companion_bot_username: Option<&str>,
    automations: &[PluginAutomationSpec],
) -> Vec<u8> {
    let clean_name = strip_bidi_and_controls(name.trim());
    let display_name = if clean_name.is_empty() { "Fabushi Automation".to_string() } else { clean_name };
    let display_desc = strip_bidi_and_controls(description.trim());
    let display_ver = strip_bidi_and_controls(version.trim());
    let ver_str = if display_ver.is_empty() { "0.1.0" } else { &display_ver };
    let clean_app_id = strip_bidi_and_controls(app_id.trim());
    let clean_bot = companion_bot_username
        .map(|s| strip_bidi_and_controls(s.trim().trim_start_matches('@').trim()))
        .filter(|s| !s.is_empty());

    let any_zero_token =
        automations.is_empty() || automations.iter().any(|a| a.mode.is_strictly_zero_token());
    let primary_schedule = automations
        .first()
        .map(|a| format_schedule_summary(a.schedule.as_ref()))
        .unwrap_or_else(|| "手动一键运行 / Manual".to_string());

    let title_html = escape_html(&display_name);
    let desc_html = escape_html(&display_desc);
    let ver_html = escape_html(ver_str);
    let app_id_html = escape_html(&clean_app_id);
    let sched_html = escape_html(&primary_schedule);
    let bot_badge_html = clean_bot
        .as_deref()
        .map(|b| format!("<span class=\"pill pill-bot\">🤖 @{}</span>", escape_html(b)))
        .unwrap_or_default();
    let mode_badge_html = if any_zero_token {
        "<span class=\"pill pill-zero\">⚡ 0-Token</span>"
    } else {
        "<span class=\"pill pill-ai\">✨ AI Automation</span>"
    };
    let selector_class = if automations.len() > 1 { "field-group" } else { "field-group hidden" };

    let auto_items: Vec<Value> = automations
        .iter()
        .map(|a| {
            json!({
                "id": strip_bidi_and_controls(&a.id),
                "name": strip_bidi_and_controls(&a.name),
                "description": strip_bidi_and_controls(&a.description),
                "zeroToken": a.mode.is_strictly_zero_token(),
                "schedule": format_schedule_summary(a.schedule.as_ref()),
                "defaultParams": a.default_params,
            })
        })
        .collect();
    let config_json = escape_json_for_script(&json!({
        "appId": clean_app_id,
        "name": display_name,
        "version": ver_str,
        "companionBot": clean_bot,
        "automations": auto_items,
    }));

    format!(
        r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>{title_html}</title>
<style>
:root {{ color-scheme: light dark; --bg: #f5f5f7; --card: #fff; --card-muted: #f2f2f5; --border: rgba(15,23,42,.10); --fg: #111827; --muted: #6b7280; --accent-a: #ff6b4a; --accent-b: #f59e0b; --cta-bg: #111827; --cta-fg: #fff; --ok: #15803d; --warn: #b45309; --err: #b91c1c; }}
@media (prefers-color-scheme: dark) {{ :root {{ --bg: #141416; --card: #1e1e22; --card-muted: #27272c; --border: rgba(255,255,255,.11); --fg: #f5f5f7; --muted: #a1a1aa; --cta-bg: #f5f5f7; --cta-fg: #111113; --ok: #4ade80; --warn: #fbbf24; --err: #f87171; }} }}
* {{ box-sizing: border-box; }}
html, body {{ margin: 0; padding: 0; min-height: 100vh; background: var(--bg); color: var(--fg); font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Segoe UI", sans-serif; -webkit-font-smoothing: antialiased; }}
body {{ display: flex; justify-content: center; padding: 18px 14px 28px; }}
.shell {{ width: 100%; max-width: 560px; display: flex; flex-direction: column; gap: 12px; }}
.card {{ background: var(--card); border: 1px solid var(--border); border-radius: 18px; padding: 16px; box-shadow: 0 8px 24px rgba(0,0,0,.06); }}
.hero {{ display: flex; align-items: flex-start; gap: 14px; }}
.tile {{ width: 52px; height: 52px; border-radius: 14px; flex-shrink: 0; display: flex; align-items: center; justify-content: center; font-size: 24px; background: linear-gradient(155deg, var(--accent-a), var(--accent-b)); color: #fff; box-shadow: 0 6px 16px rgba(245,158,11,.25); }}
.hero-meta {{ flex: 1; min-width: 0; }}
.hero-meta h1 {{ margin: 0 0 4px; font-size: 18px; line-height: 1.25; letter-spacing: -.01em; }}
.hero-meta p {{ margin: 0 0 10px; font-size: 13px; color: var(--muted); line-height: 1.45; }}
.pills {{ display: flex; flex-wrap: wrap; gap: 6px; }}
.pill {{ display: inline-flex; align-items: center; gap: 4px; font-size: 11px; font-weight: 600; padding: 3px 9px; border-radius: 999px; background: var(--card-muted); border: 1px solid var(--border); color: var(--fg); }}
.pill-zero {{ color: var(--ok); }} .pill-bot {{ color: var(--accent-a); }}
.section-title {{ margin: 0 0 10px; font-size: 12px; font-weight: 600; text-transform: uppercase; letter-spacing: .04em; color: var(--muted); }}
.field-group {{ display: flex; flex-direction: column; gap: 6px; margin-bottom: 10px; }}
.field-group:last-child {{ margin-bottom: 0; }} .hidden {{ display: none !important; }}
label {{ font-size: 12px; font-weight: 600; color: var(--fg); }}
input, select, textarea {{ width: 100%; border-radius: 11px; border: 1px solid var(--border); background: var(--card-muted); color: var(--fg); padding: 9px 11px; font-size: 13px; font-family: inherit; outline: none; }}
textarea {{ min-height: 72px; resize: vertical; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px; }}
.actions {{ display: grid; grid-template-columns: 1.5fr 1fr; gap: 10px; margin-top: 12px; }}
button {{ border-radius: 12px; border: 1px solid var(--border); padding: 11px 14px; font-size: 14px; font-weight: 600; cursor: pointer; font-family: inherit; background: var(--card-muted); color: var(--fg); transition: opacity .14s ease, transform .08s ease; }}
button:active {{ transform: scale(.98); }} button:disabled {{ opacity: .55; cursor: not-allowed; }}
button.primary {{ background: var(--cta-bg); color: var(--cta-fg); border-color: transparent; }}
.status-head {{ display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-bottom: 6px; }}
.status-badge {{ font-size: 12px; font-weight: 600; color: var(--muted); }}
.status-badge.ok {{ color: var(--ok); }} .status-badge.warn {{ color: var(--warn); }} .status-badge.err {{ color: var(--err); }}
.status-time {{ font-size: 11px; color: var(--muted); }}
pre.output {{ margin: 0; padding: 10px 12px; border-radius: 11px; background: var(--card-muted); border: 1px solid var(--border); font-size: 12px; line-height: 1.45; white-space: pre-wrap; word-break: break-word; color: var(--fg); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }}
.footer {{ display: flex; justify-content: space-between; gap: 8px; padding: 0 4px; font-size: 11px; color: var(--muted); }}
</style>
</head>
<body>
<main class="shell">
  <section class="card"><div class="hero"><div class="tile" aria-hidden="true">⚡</div><div class="hero-meta">
    <h1>{title_html}</h1><p>{desc_html}</p>
    <div class="pills"><span class="pill">v{ver_html}</span>{mode_badge_html}<span id="scheduleBadge" class="pill">🕒 {sched_html}</span>{bot_badge_html}</div>
  </div></div></section>
  <section class="card">
    <div class="section-title">运行参数与操作 / Parameters &amp; Actions</div>
    <div id="selectorWrap" class="{selector_class}"><label for="automationSelect">选择自动化 / Automation</label><select id="automationSelect"></select></div>
    <div id="paramFields"></div>
    <div class="field-group"><label for="extraParamsJson">附加 JSON 参数（可选）/ Extra JSON Inputs</label><textarea id="extraParamsJson" placeholder='{{}}'></textarea></div>
    <div class="actions"><button id="runBtn" class="primary" type="button">▶ 一键运行 / Run</button><button id="dryRunBtn" type="button">试跑 / Dry-Run</button></div>
  </section>
  <section class="card" aria-live="polite">
    <div class="status-head"><span id="statusBadge" class="status-badge">就绪 / Ready</span><span id="statusTime" class="status-time"></span></div>
    <pre id="statusOutput" class="output">点击「▶ 一键运行 / Run」通过 Fabushi 宿主安全触发自动化。</pre>
  </section>
  <footer class="footer"><span>Fabushi Mini-App · fabushi.host.v1</span><span>{app_id_html}</span></footer>
</main>
<script>
(function () {{
  var CONFIG = {config_json}, APP_ID = String(CONFIG.appId || ""), AUTOMATIONS = Array.isArray(CONFIG.automations) ? CONFIG.automations : [];
  var selectEl = document.getElementById("automationSelect"), paramFieldsEl = document.getElementById("paramFields");
  var extraJsonEl = document.getElementById("extraParamsJson"), scheduleBadge = document.getElementById("scheduleBadge");
  var runBtn = document.getElementById("runBtn"), dryRunBtn = document.getElementById("dryRunBtn");
  var statusBadge = document.getElementById("statusBadge"), statusTime = document.getElementById("statusTime"), statusOutput = document.getElementById("statusOutput");
  var pending = Object.create(null), rpcSeq = 1;
  var lastRunState = {{ status: "idle", workflowId: AUTOMATIONS[0] ? AUTOMATIONS[0].id : "" }};

  function handleInbound(raw) {{
    var msg = raw;
    if (typeof raw === "string") {{ try {{ msg = JSON.parse(raw); }} catch (_e) {{ return; }} }}
    if (!msg || typeof msg !== "object" || msg.protocol !== "fabushi.host.v1") {{ return; }}
    var entry = msg.id ? pending[msg.id] : null;
    if (!entry) {{ return; }}
    delete pending[msg.id]; clearTimeout(entry.timer);
    if (msg.ok) {{ entry.resolve(msg.result); }}
    else {{ var errObj = msg.error || {{}}; var e = new Error(errObj.message || "Host RPC error"); e.code = errObj.code; e.kind = errObj.kind; entry.reject(e); }}
  }}
  window.addEventListener("message", function (ev) {{ handleInbound(ev && ev.data); }});
  window.addEventListener("fabushi:hostMessage", function (ev) {{ handleInbound(ev && ev.detail); }});
  window.__FABUSHI_HOST_ON_MESSAGE__ = handleInbound;
  var prevReceive = window.__fabushiHostReceive;
  window.__fabushiHostReceive = function (p) {{ if (typeof prevReceive === "function") {{ try {{ prevReceive(p); }} catch (_e) {{}} }} handleInbound(p); }};

  function invokeHost(method, params) {{
    if (window.fabushi && typeof window.fabushi.invoke === "function") {{ return Promise.resolve(window.fabushi.invoke(method, params)); }}
    var id = "auto_" + String(Date.now()) + "_" + String(rpcSeq++);
    var req = {{ jsonrpc: "2.0", protocol: "fabushi.host.v1", id: id, appId: APP_ID, method: method, params: params }};
    if (typeof window.__FABUSHI_HOST_BRIDGE__ === "function") {{
      return Promise.resolve(window.__FABUSHI_HOST_BRIDGE__(req)).then(function (resp) {{
        if (resp && resp.ok) {{ return resp.result; }}
        throw new Error((resp && resp.error && resp.error.message) || "Host bridge rejected request");
      }});
    }}
    var hasWk = !!(window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fabushiHost);
    var hasNative = !!(window.FabushiNativeBridge && typeof window.FabushiNativeBridge.postMessage === "function");
    var hasParent = !!(window.parent && window.parent !== window);
    if (!hasWk && !hasNative && !hasParent) {{ return Promise.reject(new Error("当前预览模式未挂载 Fabushi 宿主桥接 (fabushi.host.v1)")); }}
    return new Promise(function (resolve, reject) {{
      var timeoutMs = 15000, startedAt = Date.now(), wakeGraceUsed = false;
      var entry = {{ resolve: resolve, reject: reject, timer: null }};
      function onTimeout() {{
        if (!pending[id]) {{ return; }}
        var elapsedMs = Date.now() - startedAt;
        if (!wakeGraceUsed && elapsedMs > timeoutMs + 4000) {{
          wakeGraceUsed = true;
          entry.timer = setTimeout(onTimeout, 8000);
          return;
        }}
        delete pending[id];
        var timeoutErr = new Error("Host RPC timeout: " + String(method || "workflow.trigger"));
        timeoutErr.code = -32008;
        timeoutErr.kind = "TIMEOUT";
        reject(timeoutErr);
      }}
      entry.timer = setTimeout(onTimeout, timeoutMs);
      pending[id] = entry;
      try {{
        if (hasWk) {{ window.webkit.messageHandlers.fabushiHost.postMessage(JSON.stringify(req)); }}
        else if (hasNative) {{ window.FabushiNativeBridge.postMessage(JSON.stringify(req)); }}
        else {{ window.parent.postMessage(req, "*"); }}
      }} catch (err) {{ clearTimeout(entry.timer); delete pending[id]; reject(err); }}
    }});
  }}

  function setStatus(kind, label, detail) {{
    statusBadge.className = "status-badge" + (kind ? " " + kind : "");
    statusBadge.textContent = label; statusTime.textContent = new Date().toLocaleTimeString();
    statusOutput.textContent = detail; lastRunState.status = kind || "idle"; lastRunState.label = label;
  }}

  function activeAutomation() {{
    return AUTOMATIONS[Number(selectEl.value || 0)] || AUTOMATIONS[0] || {{ id: "", name: CONFIG.name, schedule: "", defaultParams: null }};
  }}

  function renderParamFields() {{
    while (paramFieldsEl.firstChild) {{ paramFieldsEl.removeChild(paramFieldsEl.firstChild); }}
    var cur = activeAutomation(); lastRunState.workflowId = cur.id || "";
    if (cur.schedule) {{ scheduleBadge.textContent = "🕒 " + cur.schedule; }}
    var dp = cur.defaultParams;
    if (!dp || typeof dp !== "object" || Array.isArray(dp)) {{ return; }}
    Object.keys(dp).forEach(function (k, i) {{
      var grp = document.createElement("div"); grp.className = "field-group";
      var lbl = document.createElement("label"), inputId = "param_" + String(i);
      lbl.setAttribute("for", inputId); lbl.textContent = k;
      var inp = document.createElement("input"); inp.id = inputId; inp.type = "text"; inp.setAttribute("data-param-key", k);
      var rv = dp[k]; inp.value = (rv === null || rv === undefined) ? "" : (typeof rv === "string" ? rv : JSON.stringify(rv));
      grp.appendChild(lbl); grp.appendChild(inp); paramFieldsEl.appendChild(grp);
    }});
  }}

  AUTOMATIONS.forEach(function (a, i) {{
    var opt = document.createElement("option"); opt.value = String(i); opt.textContent = a.name || a.id; selectEl.appendChild(opt);
  }});
  selectEl.addEventListener("change", renderParamFields); renderParamFields();

  function collectInputs() {{
    var out = {{}}, nodes = paramFieldsEl.querySelectorAll("input[data-param-key]");
    for (var i = 0; i < nodes.length; i++) {{ out[nodes[i].getAttribute("data-param-key")] = nodes[i].value; }}
    var rawExtra = (extraJsonEl.value || "").trim();
    if (rawExtra) {{
      var parsed = JSON.parse(rawExtra);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {{ throw new Error("附加参数必须为 JSON 对象"); }}
      Object.keys(parsed).forEach(function (k) {{ out[k] = parsed[k]; }});
    }}
    return out;
  }}

  function triggerRun(dryRun) {{
    var cur = activeAutomation();
    if (!cur.id) {{ setStatus("err", "缺少自动化 ID", "该插件未声明可触发的 workflowId。"); return; }}
    var inputs;
    try {{ inputs = collectInputs(); }} catch (err) {{ setStatus("err", "参数格式错误", err && err.message ? err.message : String(err)); return; }}
    runBtn.disabled = true; dryRunBtn.disabled = true;
    setStatus("warn", dryRun ? "试跑中 / Dry-Running..." : "运行中 / Running...", "workflow.trigger -> " + cur.id);
    invokeHost("workflow.trigger", {{ workflowId: cur.id, dryRun: !!dryRun, inputs: inputs }})
      .then(function (res) {{ setStatus("ok", dryRun ? "试跑已提交 / Dry-Run Queued" : "已触发运行 / Triggered", JSON.stringify(res || {{ ok: true }}, null, 2)); }})
      .catch(function (err) {{
        var msg = (err && err.message) ? err.message : String(err);
        var isApproval = err && (err.kind === "APPROVAL_REQUIRED" || err.code === -32003);
        setStatus(isApproval ? "warn" : "err", isApproval ? "等待审批 / Approval Required" : "触发失败 / Failed", msg);
      }})
      .then(function () {{ runBtn.disabled = false; dryRunBtn.disabled = false; }});
  }}

  runBtn.addEventListener("click", function () {{ triggerRun(false); }});
  dryRunBtn.addEventListener("click", function () {{ triggerRun(true); }});
  if (window.FabushiMiniApp && typeof window.FabushiMiniApp.setStateProvider === "function") {{
    window.FabushiMiniApp.setStateProvider(function () {{ return lastRunState; }});
    if (typeof window.FabushiMiniApp.notifyReady === "function") {{ window.FabushiMiniApp.notifyReady(); }}
  }}
}})();
</script>
</body>
</html>
"##
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_miniapp_html_includes_sleep_drift_rpc_wake_grace_guard() {
        let bytes = synthesize_automation_miniapp_html(
            "Nightly Sync",
            "Runs scheduled background workflow",
            "1.0.0",
            "com.fabushi.nightly-sync",
            None,
            &[],
        );
        let html = String::from_utf8(bytes).expect("valid utf-8 html");
        assert!(html.contains("var timeoutMs = 15000, startedAt = Date.now(), wakeGraceUsed = false;"));
        assert!(html.contains("if (!wakeGraceUsed && elapsedMs > timeoutMs + 4000)"));
        assert!(html.contains("entry.timer = setTimeout(onTimeout, 8000);"));
        assert!(html.contains("Host RPC timeout: "));
        assert!(html.contains("timeoutErr.code = -32008;"));
        assert!(html.contains("timeoutErr.kind = \"TIMEOUT\";"));
        assert!(!html.contains("eval("));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
    }
}


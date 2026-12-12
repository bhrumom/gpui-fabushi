//! Per-tick engine work outside `handle`: deferred isolated-context loads, inspector picks and
//! `ClearSite` cookie deletions (moved verbatim from `engine.rs` to stay under its 1,500-line cap).

use std::sync::atomic::Ordering;

use cef::{ImplBrowser, ImplBrowserHost};
use serde_json::{Value, json};

use super::EngineManager;
use crate::handlers::{CdpPending, PendingPick};
use crate::wire::{EngineMsg, PickedElement};

/// Hard cap on internal CDP replies while resolving a user-picked element.
pub(crate) const MAX_PICK_CDP_BYTES: usize = 256 * 1024;

/// Read-only, privacy-safe JS function invoked via `Runtime.callFunctionOn` on a user-picked DOM
/// node to extract semantic role, accessible name, visible text, CSS selector, and bounding rect.
/// Password / OTP / payment input values are never read.
const PICK_INSPECT_JS: &str = r##"function() {
  try {
    const raw = this;
    const collapse = (s) => String(s || "").replace(/\s+/g, " ").trim();
    const clip = (s, max) => {
      const t = collapse(s);
      if (!t) return "";
      return t.length > max ? t.slice(0, max - 1).trimEnd() + "…" : t;
    };
    let textNodeHint = "";
    let el = raw;
    if (el && el.nodeType === 3) {
      textNodeHint = clip(el.nodeValue, 160);
      el = el.parentElement;
    } else if (el && el.nodeType === 9) {
      el = el.documentElement || el.body;
    }
    if (!el || el.nodeType !== 1) return null;

    const tagOf = (n) => String(n && n.tagName ? n.tagName : "").toLowerCase();
    const isDecorativeChild = (n) => {
      const t = tagOf(n);
      if (["svg", "path", "g", "circle", "rect", "line", "polyline", "polygon", "ellipse", "use", "defs", "symbol", "i"].includes(t)) {
        return true;
      }
      if (t === "img") {
        return !collapse(n.getAttribute("alt")) && !collapse(n.getAttribute("aria-label")) && !collapse(n.getAttribute("title"));
      }
      if (t === "span" || t === "div") {
        return !collapse(n.innerText || n.textContent) && !collapse(n.getAttribute("aria-label"));
      }
      return false;
    };
    const interactiveSel = 'button, a[href], [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], label, summary';
    if (isDecorativeChild(el) && typeof el.closest === "function") {
      const owner = el.closest(interactiveSel);
      if (owner && owner !== el) {
        el = owner;
      }
    }

    const tag = tagOf(el);
    const inputType = tag === "input" ? String(el.getAttribute("type") || el.type || "text").toLowerCase() : "";
    const autoComplete = String(el.getAttribute("autocomplete") || "").toLowerCase();
    const isPassword = inputType === "password" || autoComplete.includes("password") || autoComplete.includes("one-time-code") || autoComplete.startsWith("cc-");

    const explicitRole = collapse(el.getAttribute("role")).toLowerCase();
    let role = explicitRole && !["presentation", "none", "generic"].includes(explicitRole) ? explicitRole : "";
    if (!role) {
      if (tag === "button" || (tag === "input" && ["button", "submit", "reset"].includes(inputType))) role = "button";
      else if (tag === "a" && el.hasAttribute("href")) role = "link";
      else if (tag === "input" && isPassword) role = "password";
      else if (tag === "input" && inputType === "checkbox") role = "checkbox";
      else if (tag === "input" && inputType === "radio") role = "radio";
      else if (tag === "input" && inputType === "search") role = "searchbox";
      else if (tag === "input" && inputType === "file") role = "file_input";
      else if (tag === "input" || tag === "textarea" || el.isContentEditable) role = "textbox";
      else if (tag === "select") role = "combobox";
      else if (/^h[1-6]$/.test(tag)) role = "heading";
      else if (tag === "img" || tag === "svg" || tag === "picture") role = "img";
      else if (tag === "video") role = "video";
      else if (tag === "audio") role = "audio";
      else if (tag === "nav") role = "navigation";
      else if (tag === "form") role = "form";
      else if (tag === "table") role = "table";
      else if (tag === "dialog") role = "dialog";
      else if (tag === "li") role = "listitem";
      else if (tag === "ul" || tag === "ol") role = "list";
      else if (tag === "label") role = "label";
      else if (["p", "span", "strong", "em", "code", "blockquote"].includes(tag)) role = "text";
      else role = tag || "element";
    } else if (isPassword) {
      role = "password";
    }

    const labelTextForInput = (node) => {
      try {
        if (node.labels && node.labels.length > 0) {
          const parts = [];
          for (let i = 0; i < node.labels.length; i++) {
            const t = clip(node.labels[i].innerText || node.labels[i].textContent, 80);
            if (t) parts.push(t);
          }
          if (parts.length) return clip(parts.join(" "), 100);
        }
        const id = node.getAttribute("id");
        if (id && typeof CSS !== "undefined" && CSS.escape) {
          const lbl = document.querySelector('label[for="' + CSS.escape(id) + '"]');
          if (lbl) {
            const t = clip(lbl.innerText || lbl.textContent, 100);
            if (t) return t;
          }
        }
        const parentLabel = typeof node.closest === "function" ? node.closest("label") : null;
        if (parentLabel) {
          const clone = parentLabel.cloneNode(true);
          if (clone.querySelectorAll) {
            clone.querySelectorAll("input, textarea, select").forEach((c) => c.remove());
          }
          const t = clip(clone.textContent, 100);
          if (t) return t;
        }
      } catch {}
      return "";
    };

    const labelledByText = () => {
      const ids = collapse(el.getAttribute("aria-labelledby"));
      if (!ids) return "";
      const parts = [];
      for (const id of ids.split(" ")) {
        if (!id) continue;
        const ref = document.getElementById(id);
        if (ref) {
          const t = clip(ref.innerText || ref.textContent, 80);
          if (t) parts.push(t);
        }
      }
      return clip(parts.join(" "), 120);
    };

    const compactMultilineText = (rawText, maxLen) => {
      const lines = String(rawText || "")
        .split(/\r?\n/)
        .map((l) => collapse(l))
        .filter(Boolean);
      if (!lines.length) return "";
      if (lines.length === 1) return clip(lines[0], maxLen);
      let acc = lines[0];
      for (let i = 1; i < lines.length && acc.length < maxLen - 6; i++) {
        const candidate = acc + " · " + lines[i];
        if (candidate.length > maxLen) {
          return clip(acc, maxLen);
        }
        acc = candidate;
      }
      return clip(acc, maxLen);
    };

    const ariaLabel = clip(el.getAttribute("aria-label"), 120);
    const labelledBy = labelledByText();
    const titleAttr = clip(el.getAttribute("title"), 120);
    const altAttr = clip(el.getAttribute("alt"), 120);
    const placeholderAttr = clip(el.getAttribute("placeholder"), 120);
    const associatedLabel = (tag === "input" || tag === "textarea" || tag === "select") ? labelTextForInput(el) : "";

    let svgTitle = "";
    if (tag === "svg" && el.querySelector) {
      const tNode = el.querySelector("title");
      if (tNode) svgTitle = clip(tNode.textContent, 100);
    }

    let rawVisibleText = "";
    if (tag === "input" || tag === "textarea") {
      if (tag === "input" && ["button", "submit", "reset"].includes(inputType)) {
        rawVisibleText = clip(el.value, 120);
      } else if (!isPassword) {
        const val = clip(el.value, 80);
        rawVisibleText = val || placeholderAttr;
      } else {
        rawVisibleText = placeholderAttr;
      }
    } else if (tag === "select") {
      try {
        const opt = el.options && el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null;
        rawVisibleText = clip(opt ? opt.text : "", 100);
      } catch {}
    } else {
      rawVisibleText = compactMultilineText(el.innerText || el.textContent || textNodeHint, 160);
    }

    let name = ariaLabel || labelledBy || associatedLabel || altAttr || svgTitle || placeholderAttr || titleAttr || "";
    if (!name && tag === "input" && ["button", "submit", "reset"].includes(inputType)) {
      name = clip(el.value, 120);
    }
    if (!name && rawVisibleText) {
      name = clip(rawVisibleText, 100);
    }
    if (!name && tag === "img") {
      const src = collapse(el.getAttribute("src"));
      if (src && !src.startsWith("data:")) {
        try {
          const u = new URL(src, location.href);
          const seg = decodeURIComponent(u.pathname.split("/").filter(Boolean).pop() || "");
          if (seg && seg.length <= 48) name = seg;
        } catch {}
      }
    }
    if (!name && (tag === "input" || tag === "textarea" || tag === "select")) {
      const attrName = collapse(el.getAttribute("name"));
      if (attrName && attrName.length <= 40 && /^[a-zA-Z0-9_\-\u4e00-\u9fff ]+$/.test(attrName)) {
        name = attrName;
      }
    }

    const esc = (s) => (typeof CSS !== "undefined" && CSS.escape) ? CSS.escape(s) : String(s).replace(/([^\w-])/g, "\\$1");
    const isUnique = (sel) => {
      try { return document.querySelectorAll(sel).length === 1; } catch { return false; }
    };
    const attrSel = (k) => {
      const v = collapse(el.getAttribute(k));
      if (!v || v.length > 80) return "";
      const escaped = v.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
      const s = tag + '[' + k + '="' + escaped + '"]';
      return isUnique(s) ? s : "";
    };
    let selector = "";
    const idAttr = collapse(el.getAttribute("id"));
    if (idAttr && !/\s/.test(idAttr) && idAttr.length <= 80) {
      const s = "#" + esc(idAttr);
      if (isUnique(s)) selector = s;
    }
    if (!selector) selector = attrSel("data-testid") || attrSel("data-test") || attrSel("name") || attrSel("aria-label") || attrSel("placeholder");
    if (!selector) {
      const segs = [];
      let cur = el;
      for (let d = 0; d < 4 && cur && cur.nodeType === 1; d++) {
        const ct = tagOf(cur);
        if (!ct || ct === "html" || ct === "body") {
          if (segs.length === 0 && ct) segs.unshift(ct);
          break;
        }
        const cid = collapse(cur.getAttribute("id"));
        if (cid && !/\s/.test(cid) && cid.length <= 64) {
          segs.unshift("#" + esc(cid));
          break;
        }
        let seg = ct;
        let idx = 1;
        let sameTag = 0;
        const p = cur.parentElement;
        if (p) {
          for (let i = 0; i < p.children.length; i++) {
            const sib = p.children[i];
            if (tagOf(sib) === ct) {
              sameTag++;
              if (sib === cur) idx = sameTag;
            }
          }
        }
        if (sameTag > 1) seg += ":nth-of-type(" + idx + ")";
        segs.unshift(seg);
        const joined = segs.join(" > ");
        if (isUnique(joined)) {
          selector = joined;
          break;
        }
        cur = p;
      }
      if (!selector) selector = segs.join(" > ") || tag || "element";
    }

    const r = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
    const rect = [
      Number.isFinite(r.x) ? Math.round(r.x) : 0,
      Number.isFinite(r.y) ? Math.round(r.y) : 0,
      Number.isFinite(r.width) ? Math.round(r.width) : 0,
      Number.isFinite(r.height) ? Math.round(r.height) : 0,
    ];

    return {
      tag,
      role,
      name: name || null,
      text: rawVisibleText || null,
      selector,
      rect,
    };
  } catch {
    return null;
  }
}"##;

fn cdp_msg_with_session(id: i32, method: &str, params: Value, session_id: Option<&str>) -> String {
    let mut msg = json!({ "id": id, "method": method, "params": params });
    if let Some(sid) = session_id {
        msg["sessionId"] = Value::String(sid.to_owned());
    }
    msg.to_string()
}

/// Step 1 of element pick resolution: resolve `backendNodeId` into a V8 `RemoteObject`.
pub(crate) fn pick_resolve_request(id: i32, backend_node_id: i64, session_id: Option<&str>) -> String {
    cdp_msg_with_session(
        id,
        "DOM.resolveNode",
        json!({ "backendNodeId": backend_node_id, "objectGroup": "fabushi-pick" }),
        session_id,
    )
}

/// Step 2 of element pick resolution: inspect the resolved DOM node inside the renderer.
pub(crate) fn pick_call_function_request(id: i32, object_id: &str, session_id: Option<&str>) -> String {
    cdp_msg_with_session(
        id,
        "Runtime.callFunctionOn",
        json!({
            "objectId": object_id,
            "functionDeclaration": PICK_INSPECT_JS,
            "returnByValue": true,
            "silent": true,
        }),
        session_id,
    )
}

/// Releases the temporary `RemoteObject` created by `DOM.resolveNode`.
pub(crate) fn pick_release_object_request(id: i32, object_id: &str, session_id: Option<&str>) -> String {
    cdp_msg_with_session(
        id,
        "Runtime.releaseObject",
        json!({ "objectId": object_id }),
        session_id,
    )
}

/// Fallback step when `DOM.resolveNode` or `Runtime.callFunctionOn` is unavailable.
pub(crate) fn pick_describe_request(id: i32, backend_node_id: i64, session_id: Option<&str>) -> String {
    cdp_msg_with_session(
        id,
        "DOM.describeNode",
        json!({ "backendNodeId": backend_node_id, "depth": 1 }),
        session_id,
    )
}

fn clean_opt_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let s = raw?;
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let count = collapsed.chars().count();
    if count <= max_chars {
        Some(collapsed)
    } else {
        let mut clipped: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        clipped = clipped.trim_end().to_owned();
        clipped.push('…');
        Some(clipped)
    }
}

fn build_human_label(role: Option<&str>, name: Option<&str>, text: Option<&str>) -> String {
    let primary = name.or(text).map(str::trim).filter(|s| !s.is_empty());
    let role_clean = role
        .map(str::trim)
        .filter(|r| !r.is_empty() && !matches!(*r, "div" | "span" | "generic" | "element"));
    match (role_clean, primary) {
        (Some(r), Some(p)) => format!("{r}: {p}"),
        (None, Some(p)) => p.to_owned(),
        (Some(r), None) => r.to_owned(),
        (None, None) => "element".to_owned(),
    }
}

/// Fallback `PickedElement` when DOM metadata cannot be inspected (never uses raw `node#id` in `label`).
pub(crate) fn fallback_picked_element(tab_id: u64, eref: &str, backend_node_id: i64) -> PickedElement {
    PickedElement {
        tab_id,
        eref: eref.to_owned(),
        backend_node_id,
        selector: String::new(),
        label: "element".to_owned(),
        role: None,
        name: None,
        text: None,
        rect: [0.0; 4],
    }
}

/// Parses the JSON reply from `Runtime.callFunctionOn(PICK_INSPECT_JS)` into a `PickedElement`.
pub(crate) fn parse_picked_element_from_js(
    tab_id: u64,
    eref: &str,
    backend_node_id: i64,
    reply: Option<&Value>,
) -> Option<PickedElement> {
    let val = reply?.get("result")?.get("value")?;
    let obj = val.as_object()?;
    let role = clean_opt_text(obj.get("role").and_then(Value::as_str), 32)
        .or_else(|| clean_opt_text(obj.get("tag").and_then(Value::as_str), 32));
    let name = clean_opt_text(obj.get("name").and_then(Value::as_str), 120);
    let text = clean_opt_text(obj.get("text").and_then(Value::as_str), 160);
    let selector = clean_opt_text(obj.get("selector").and_then(Value::as_str), 180)
        .unwrap_or_default();
    let mut rect = [0.0f32; 4];
    if let Some(arr) = obj.get("rect").and_then(Value::as_array) {
        for (i, v) in arr.iter().take(4).enumerate() {
            if let Some(n) = v.as_f64() && n.is_finite() {
                rect[i] = n as f32;
            }
        }
    }
    let label = build_human_label(role.as_deref(), name.as_deref(), text.as_deref());
    Some(PickedElement {
        tab_id,
        eref: eref.to_owned(),
        backend_node_id,
        selector,
        label,
        role,
        name,
        text,
        rect,
    })
}

fn describe_attr<'a>(attrs: &'a [Value], target: &str) -> Option<&'a str> {
    let mut i = 0;
    while i + 1 < attrs.len() {
        if attrs[i].as_str().is_some_and(|k| k.eq_ignore_ascii_case(target)) {
            return attrs[i + 1].as_str();
        }
        i += 2;
    }
    None
}

/// Parses a `DOM.describeNode` reply into a clean `PickedElement` fallback.
pub(crate) fn parse_picked_element_from_describe(
    tab_id: u64,
    eref: &str,
    backend_node_id: i64,
    reply: Option<&Value>,
) -> PickedElement {
    let Some(node) = reply.and_then(|v| v.get("node")).and_then(Value::as_object) else {
        return fallback_picked_element(tab_id, eref, backend_node_id);
    };
    let tag = node
        .get("localName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| node.get("nodeName").and_then(Value::as_str))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let attrs = node.get("attributes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let input_type = describe_attr(attrs, "type").map(str::to_ascii_lowercase).unwrap_or_default();
    let is_password = tag == "input" && input_type == "password";

    let explicit_role = clean_opt_text(describe_attr(attrs, "role"), 32)
        .map(|s| s.to_ascii_lowercase())
        .filter(|r| !matches!(r.as_str(), "presentation" | "none" | "generic"));
    let inferred_role = explicit_role.or_else(|| {
        let r = match tag.as_str() {
            "button" => "button",
            "a" => "link",
            "input" if is_password => "password",
            "input" if matches!(input_type.as_str(), "button" | "submit" | "reset") => "button",
            "input" if input_type == "checkbox" => "checkbox",
            "input" if input_type == "radio" => "radio",
            "input" if input_type == "search" => "searchbox",
            "input" if input_type == "file" => "file_input",
            "input" | "textarea" => "textbox",
            "select" => "combobox",
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
            "img" | "svg" | "picture" => "img",
            "video" => "video",
            "audio" => "audio",
            "nav" => "navigation",
            "form" => "form",
            "table" => "table",
            "dialog" => "dialog",
            "li" => "listitem",
            "p" | "span" | "label" => "text",
            "" => return None,
            other => other,
        };
        Some(r.to_owned())
    });

    let child_text = node
        .get("children")
        .and_then(Value::as_array)
        .map(|children| {
            children
                .iter()
                .filter(|c| c.get("nodeType").and_then(Value::as_i64) == Some(3))
                .filter_map(|c| c.get("nodeValue").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        });
    let text = clean_opt_text(child_text.as_deref(), 160)
        .or_else(|| {
            if tag == "input" && matches!(input_type.as_str(), "button" | "submit" | "reset") {
                clean_opt_text(describe_attr(attrs, "value"), 120)
            } else {
                None
            }
        })
        .or_else(|| clean_opt_text(describe_attr(attrs, "placeholder"), 120));

    let name = clean_opt_text(describe_attr(attrs, "aria-label"), 120)
        .or_else(|| clean_opt_text(describe_attr(attrs, "alt"), 120))
        .or_else(|| clean_opt_text(describe_attr(attrs, "placeholder"), 120))
        .or_else(|| clean_opt_text(describe_attr(attrs, "title"), 120))
        .or_else(|| text.clone())
        .or_else(|| clean_opt_text(describe_attr(attrs, "name"), 60));

    let selector = if let Some(id) = clean_opt_text(describe_attr(attrs, "id"), 80)
        .filter(|s| !s.contains(char::is_whitespace))
    {
        format!("#{id}")
    } else if !tag.is_empty() {
        tag
    } else {
        String::new()
    };

    let label = build_human_label(inferred_role.as_deref(), name.as_deref(), text.as_deref());
    PickedElement {
        tab_id,
        eref: eref.to_owned(),
        backend_node_id,
        selector,
        label,
        role: inferred_role,
        name,
        text,
        rect: [0.0; 4],
    }
}

impl EngineManager {
    pub fn poll_picks(&mut self) {
        let mut release_passkeys = false;
        let mut passkey_unrestricted_tabs: Vec<u64> = Vec::new();
        for (&tab_id, t) in &self.tabs {
            crate::cdp_ledger::flush_outbox(&t.cdp_ledger, &t.host);
            let (cb_retry_msgs, cb_released_url) = t.clipboard_gate.pump_first_load_hold();
            for raw in cb_retry_msgs {
                if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                    t.clipboard_gate.on_root_attach_send_failed();
                }
            }
            if let Some(url) = cb_released_url
                && let Some(frame) = t.browser.main_frame()
            {
                t.deferred_initial.store(false, Ordering::Release);
                t.prompts.set_pending_top_url(Some(url.clone()));
                cef::ImplFrame::load_url(&frame, Some(&cef::CefString::from(url.as_str())));
            }
            let (pk_retry_msgs, pk_failed_native) = t.passkeys.pump_timeout_or_retry();
            for raw in pk_retry_msgs {
                if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                    t.passkeys.on_enforce_send_failed();
                }
            }
            if pk_failed_native {
                passkey_unrestricted_tabs.push(tab_id);
                release_passkeys = true;
            } else if !self.passkey_held.is_empty()
                && t.passkeys.agent_gate() != crate::passkeys::AgentGate::Wait
            {
                release_passkeys = true;
            }
            crate::input_guard::pump(
                tab_id,
                &t.input_guard,
                &t.browser,
                &t.host,
                t.is_popup,
                t.isolated,
                t.preview.is_some(),
                &t.snap,
                &t.prompts,
                &self.permissions,
                &t.cdp_ledger,
                &t.emulation_scale,
                &t.cdp_id_map,
                &self.next_cdp_id,
                &self.out_tx,
            );
        }
        for tab_id in passkey_unrestricted_tabs {
            let _ = self.out_tx.send(EngineMsg::Refused {
                tab_id,
                reason: "browser.passkeys.unrestricted".to_owned(),
            });
        }
        if release_passkeys {
            self.release_passkey_held();
        }
        for outcome in self.contexts.drain_ready_loads() {
            match outcome {
                crate::context::DeferredOutcome::Load { tab_id, generation, url } => {
                    if self.tabs.get(&tab_id).is_some_and(|t| t.generation == generation)
                        && self.contexts.is_tab_ready(tab_id)
                        && !self.gate_remote_sign_in_nav(tab_id, &url)
                    {
                        self.load_released_tab_url(tab_id, generation, url);
                    }
                }
                crate::context::DeferredOutcome::Refuse { tab_id, generation, reason } => {
                    if self.tabs.get(&tab_id).is_some_and(|t| t.generation == generation) {
                        self.close_and_refuse_tab(tab_id, reason);
                    }
                }
            }
        }
        let mut ready: Vec<(u64, PendingPick)> = Vec::new();
        let mut clears = Vec::new();
        for (&tab_id, tab) in &self.tabs {
            for pick in tab.internal_picked.lock().unwrap().drain(..) {
                ready.push((tab_id, pick));
            }
            for clear in tab.pending_clears.lock().unwrap().drain(..) {
                clears.push(clear);
            }
        }
        self.poll_cookie_mirror();
        for clear in clears {
            if let Some(tab) = self.tabs.get(&clear.tab_id) {
                if !self.contexts.is_tab_ready(clear.tab_id) {
                    let reason = self.contexts.not_ready_reason(clear.tab_id);
                    let _ = self.out_tx.send(EngineMsg::CdpResponse {
                        tab_id: clear.tab_id,
                        request_id: clear.request_id,
                        ok: false,
                        result: json!({ "message": reason }),
                    });
                    continue;
                }
                for (name, domain, path) in clear.cookies {
                    self.send_internal_cdp(
                        &tab.host,
                        "Network.deleteCookies",
                        json!({ "name": name, "domain": domain, "path": path }),
                    );
                }
                self.send_internal_cdp(
                    &tab.host,
                    "Storage.clearDataForOrigin",
                    json!({
                        "origin": clear.origin,
                        "storageTypes": "local_storage,indexeddb,service_workers,cache_storage,file_systems,shader_cache",
                    }),
                );
                tab.browser.reload();
                let _ = self.out_tx.send(EngineMsg::CdpResponse {
                    tab_id: clear.tab_id,
                    request_id: clear.request_id,
                    ok: true,
                    result: json!({}),
                });
            } else {
                self.reply_tab_not_found(clear.tab_id, clear.request_id);
            }
        }
        for (tab_id, pick) in ready {
            let backend_id = pick.backend_node_id;
            let session_id = pick.session_id;
            let eref = format!("@e{}", self.next_eref);
            self.next_eref += 1;
            let Some(tab) = self.tabs.get(&tab_id) else {
                continue;
            };
            // Turn off inspect mode immediately and highlight the chosen node cleanly without
            // DevTools' noisy CSS-class box tooltip.
            self.send_internal_cdp(
                &tab.host,
                "Overlay.setInspectMode",
                json!({ "mode": "none", "highlightConfig": {} }),
            );
            if let Some(sid) = session_id.as_deref() {
                let disable_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let disable_msg = cdp_msg_with_session(
                    disable_id,
                    "Overlay.setInspectMode",
                    json!({ "mode": "none", "highlightConfig": {} }),
                    Some(sid),
                );
                let _ = tab.host.send_dev_tools_message(Some(disable_msg.as_bytes()));
                let dom_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let dom_msg = cdp_msg_with_session(dom_id, "DOM.enable", json!({}), Some(sid));
                let _ = tab.host.send_dev_tools_message(Some(dom_msg.as_bytes()));
            }
            let hl_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let hl_msg = cdp_msg_with_session(
                hl_id,
                "Overlay.highlightNode",
                json!({
                    "backendNodeId": backend_id,
                    "highlightConfig": {
                        "showInfo": false,
                        "contentColor": { "r": 56, "g": 189, "b": 248, "a": 0.24 },
                        "borderColor": { "r": 56, "g": 189, "b": 248, "a": 0.90 }
                    }
                }),
                session_id.as_deref(),
            );
            let _ = tab.host.send_dev_tools_message(Some(hl_msg.as_bytes()));

            // Notify UI immediately that inspect mode turned off while node metadata resolves.
            let _ = self.out_tx.send(EngineMsg::InspectState {
                tab_id,
                active: false,
                picked: None,
            });

            let resolve_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let resolve_msg = pick_resolve_request(resolve_id, backend_id, session_id.as_deref());
            tab.cdp_id_map.lock().unwrap().insert(
                resolve_id,
                CdpPending::PickResolve {
                    eref: eref.clone(),
                    backend_node_id: backend_id,
                    session_id,
                },
            );
            if tab.host.send_dev_tools_message(Some(resolve_msg.as_bytes())) != 1 {
                tab.cdp_id_map.lock().unwrap().remove(&resolve_id);
                let _ = self.out_tx.send(EngineMsg::InspectState {
                    tab_id,
                    active: false,
                    picked: Some(fallback_picked_element(tab_id, &eref, backend_id)),
                });
            }
        }
    }

    pub(super) fn handle_clear_site(&mut self, tab_id: u64, request_id: u64) {
        let Some(t) = self.tabs.get(&tab_id) else {
            self.reply_tab_not_found(tab_id, request_id);
            return;
        };
        if !self.contexts.is_tab_ready(tab_id) {
            let reason = self.contexts.not_ready_reason(tab_id);
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": reason }),
            });
            return;
        }
        let url = t.snap.lock().unwrap().url.clone();
        let Some(origin) = browser_policy::destination_origin(&url) else {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: true,
                result: json!({}),
            });
            return;
        };
        let msg_id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
        t.cdp_id_map
            .lock()
            .unwrap()
            .insert(msg_id, CdpPending::ClearSite { request_id, origin });
        let raw = json!({
            "id": msg_id,
            "method": "Network.getCookies",
            "params": { "urls": [url] },
        })
        .to_string();
        if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
            t.cdp_id_map.lock().unwrap().remove(&msg_id);
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": "send_dev_tools_message rejected" }),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_js_inspect_reply_for_button() {
        let reply = json!({
            "result": {
                "type": "object",
                "value": {
                    "tag": "button",
                    "role": "button",
                    "name": "使用 Google 账户继续",
                    "text": "使用 Google 账户继续",
                    "selector": "button[data-provider=\"google\"]",
                    "rect": [120, 240, 320, 44]
                }
            }
        });
        let el = parse_picked_element_from_js(7, "@e1", 50, Some(&reply)).unwrap();
        assert_eq!(el.tab_id, 7);
        assert_eq!(el.eref, "@e1");
        assert_eq!(el.backend_node_id, 50);
        assert_eq!(el.role.as_deref(), Some("button"));
        assert_eq!(el.name.as_deref(), Some("使用 Google 账户继续"));
        assert_eq!(el.text.as_deref(), Some("使用 Google 账户继续"));
        assert_eq!(el.selector, "button[data-provider=\"google\"]");
        assert_eq!(el.label, "button: 使用 Google 账户继续");
        assert_eq!(el.rect, [120.0, 240.0, 320.0, 44.0]);
    }

    #[test]
    fn parses_describe_node_fallback_without_raw_node_placeholder() {
        let reply = json!({
            "node": {
                "localName": "input",
                "attributes": ["type", "email", "placeholder", "电子邮箱地址", "id", "email-input"]
            }
        });
        let el = parse_picked_element_from_describe(3, "@e2", 88, Some(&reply));
        assert_eq!(el.role.as_deref(), Some("textbox"));
        assert_eq!(el.name.as_deref(), Some("电子邮箱地址"));
        assert_eq!(el.text.as_deref(), Some("电子邮箱地址"));
        assert_eq!(el.selector, "#email-input");
        assert!(!el.label.contains("node#") && !el.label.contains("node #"));
    }

    #[test]
    fn describe_node_never_reads_password_value() {
        let reply = json!({
            "node": {
                "localName": "input",
                "attributes": ["type", "password", "value", "SuperSecret123!", "placeholder", "请输入密码"]
            }
        });
        let el = parse_picked_element_from_describe(3, "@e3", 99, Some(&reply));
        assert_eq!(el.role.as_deref(), Some("password"));
        assert_eq!(el.name.as_deref(), Some("请输入密码"));
        assert_eq!(el.text.as_deref(), Some("请输入密码"));
        assert!(!el.label.contains("SuperSecret123!"));
    }
}

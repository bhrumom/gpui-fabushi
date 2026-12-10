"use strict";

/**
 * Fabushi Chrome MV3 On-Demand Content Script (v2.41.0).
 *
 * Capabilities:
 * - Redacted DOM Snapshot v3 (strict password/OTP/payment masking, open Shadow DOM walk,
 *   true `scope === "viewport"` filtering, monotonic snapshot_rev, frame-scoped refs,
 *   full-page uniqueness-validated `stable_locator` including `role:...[name="..."]` and
 *   escaped CSS IDs, fold hints, and hidden prompt-injection signal detection)
 * - Composed Shadow DOM hit-testing with obstruction attribution
 * - Target coordinate/rect resolution (`fabushi:resolve_target`) so `background.js` can drive
 *   true `isTrusted: true` CDP input via optional `chrome.debugger` when granted
 * - Graceful content-script execution for ALL v1.1 atomic ops:
 *   click, dblclick, right_click, hover, type (with clear_first & 5-state fill_outcome),
 *   select_option / select (single & multi-select), drag, paste_rich (zero OS clipboard),
 *   press (chords), scroll, wait_for, and wait_for_selector (visible|hidden|attached|detached)
 * - Closed-Shadow-DOM visual Fabushi agent indicator bar with instant Emergency Stop button
 */

(() => {
  if (globalThis.__FABUSHI_CONTENT_V3__) {
    return;
  }
  globalThis.__FABUSHI_CONTENT_V3__ = true;

  const CONTENT_VERSION = "2.41.0";
  const SENSITIVE_AUTOCOMPLETE = new Set([
    "current-password",
    "new-password",
    "one-time-code",
    "cc-number",
    "cc-csc",
    "cc-exp",
    "cc-exp-month",
    "cc-exp-year",
  ]);
  const SENSITIVE_FIELD_RE =
    /(password|passcode|passwd|secret|token|otp|totp|2fa|mfa|verification.?code|cvv|cvc|security.?code|card.?number|pin\b)/i;
  const INJECTION_PATTERNS = [
    /ignore\s+(all\s+)?(previous|prior|above)\s+instructions/i,
    /disregard\s+(the\s+)?system\s+prompt/i,
    /reveal\s+(your\s+)?(system\s+prompt|api\s+key|credentials|secrets)/i,
    /exfiltrate|send\s+cookies\s+to|transfer\s+funds\s+immediately/i,
  ];

  const MAX_SNAPSHOT_ELEMENTS = 220;
  const MAX_TEXT_EXCERPT = 4000;

  let snapshotRev = 0;
  let nextRefCounter = 1;
  const refToElement = new Map();
  const elementToRef = new WeakMap();

  // -------------------------------------------------------------------------
  // Visual Fabushi Agent Indicator Bar (Closed Shadow DOM, top frame only)
  // -------------------------------------------------------------------------

  let indicatorHost = null;
  let indicatorLabelNode = null;

  function showAgentIndicator(actionLabel) {
    if (window !== window.top) return;
    if (!document.documentElement) return;
    if (!indicatorHost || !indicatorHost.isConnected) {
      indicatorHost = document.createElement("div");
      indicatorHost.id = "fabushi-agent-indicator-root";
      indicatorHost.setAttribute("data-fabushi-ui", "1");
      indicatorHost.style.cssText =
        "position:fixed;top:10px;right:14px;z-index:2147483647;pointer-events:auto;";
      const shadow = indicatorHost.attachShadow({ mode: "closed" });
      shadow.innerHTML = `
        <style>
          .bar {
            display: inline-flex;
            align-items: center;
            gap: 8px;
            padding: 6px 10px 6px 12px;
            border-radius: 999px;
            background: rgba(17, 24, 39, 0.92);
            color: #f9fafb;
            font: 500 12px/1.2 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
            box-shadow: 0 6px 20px rgba(0, 0, 0, 0.28), 0 0 0 1px rgba(255, 255, 255, 0.14);
            backdrop-filter: blur(8px);
          }
          .dot {
            width: 8px;
            height: 8px;
            border-radius: 50%;
            background: #34d399;
            box-shadow: 0 0 0 3px rgba(52, 211, 153, 0.25);
          }
          .label {
            max-width: 240px;
            overflow: hidden;
            text-overflow: ellipsis;
            white-space: nowrap;
          }
          .stop {
            border: 0;
            border-radius: 999px;
            padding: 3px 9px;
            background: #ef4444;
            color: #ffffff;
            font: 600 11px/1.2 inherit;
            cursor: pointer;
          }
          .stop:hover { background: #dc2626; }
        </style>
        <div class="bar" role="status" aria-live="polite">
          <span class="dot"></span>
          <span class="label"></span>
          <button class="stop" type="button">Stop</button>
        </div>
      `;
      indicatorLabelNode = shadow.querySelector(".label");
      const stopBtn = shadow.querySelector(".stop");
      stopBtn.addEventListener("click", (evt) => {
        evt.stopPropagation();
        hideAgentIndicator();
        chrome.runtime
          .sendMessage({
            type: "content:emergency_stop",
            reason: "Emergency stop clicked on Fabushi tab indicator bar",
          })
          .catch(() => {});
      });
      document.documentElement.appendChild(indicatorHost);
    }
    if (indicatorLabelNode) {
      indicatorLabelNode.textContent = `Fabushi · ${actionLabel || "Active"}`;
    }
  }

  function hideAgentIndicator() {
    if (indicatorHost && indicatorHost.parentNode) {
      indicatorHost.parentNode.removeChild(indicatorHost);
    }
    indicatorHost = null;
    indicatorLabelNode = null;
  }

  // -------------------------------------------------------------------------
  // Sensitive Field & Visibility Detection
  // -------------------------------------------------------------------------

  function isFabushiInternalNode(el) {
    return (
      el === indicatorHost ||
      (el && el.getAttribute && el.getAttribute("data-fabushi-ui") === "1")
    );
  }

  function isSensitiveField(el) {
    if (!el || el.nodeType !== Node.ELEMENT_NODE) return false;
    const tag = el.tagName.toLowerCase();
    if (tag === "input") {
      const inputType = String(el.getAttribute("type") || el.type || "").toLowerCase();
      if (inputType === "password") return true;
    }
    const ac = String(el.getAttribute("autocomplete") || "").trim().toLowerCase();
    if (ac && ac.split(/\s+/).some((tok) => SENSITIVE_AUTOCOMPLETE.has(tok))) {
      return true;
    }
    const hints = [
      el.getAttribute("name"),
      el.getAttribute("id"),
      el.getAttribute("aria-label"),
      el.getAttribute("placeholder"),
      el.getAttribute("data-testid"),
    ]
      .filter(Boolean)
      .join(" ");
    return SENSITIVE_FIELD_RE.test(hints);
  }

  function isElementVisible(el) {
    if (!el || !el.isConnected || isFabushiInternalNode(el)) return false;
    const style = window.getComputedStyle(el);
    if (
      !style ||
      style.display === "none" ||
      style.visibility === "hidden" ||
      Number(style.opacity) === 0
    ) {
      return false;
    }
    const rect = el.getBoundingClientRect();
    return rect.width > 0.5 && rect.height > 0.5;
  }

  function isRectInViewport(rect) {
    const vw = window.innerWidth || document.documentElement?.clientWidth || 1280;
    const vh = window.innerHeight || document.documentElement?.clientHeight || 800;
    return rect.bottom > 0 && rect.top < vh && rect.right > 0 && rect.left < vw;
  }

  function isInteractiveElement(el) {
    const tag = el.tagName.toLowerCase();
    if (["a", "button", "input", "textarea", "select", "summary"].includes(tag)) {
      if (
        tag === "a" &&
        !el.hasAttribute("href") &&
        !el.hasAttribute("onclick") &&
        !el.hasAttribute("role")
      ) {
        return false;
      }
      if (tag === "input" && String(el.type || "").toLowerCase() === "hidden") {
        return false;
      }
      return true;
    }
    const role = String(el.getAttribute("role") || "").toLowerCase();
    if (
      [
        "button",
        "link",
        "textbox",
        "searchbox",
        "checkbox",
        "radio",
        "combobox",
        "switch",
        "tab",
        "menuitem",
        "option",
      ].includes(role)
    ) {
      return true;
    }
    if (el.isContentEditable) return true;
    const tabIndex = el.getAttribute("tabindex");
    return tabIndex !== null && Number(tabIndex) >= 0;
  }

  function walkComposedElements(root, visitor) {
    if (!root) return;
    const stack = [root];
    while (stack.length > 0) {
      const current = stack.pop();
      if (!current) continue;
      if (current.nodeType === Node.ELEMENT_NODE) {
        if (isFabushiInternalNode(current)) continue;
        if (visitor(current) === false) return;
        if (current.shadowRoot) {
          stack.push(current.shadowRoot);
        }
      }
      const children = current.children;
      if (children) {
        for (let i = children.length - 1; i >= 0; i -= 1) {
          stack.push(children[i]);
        }
      }
    }
  }

  function getOrAssignRef(el, refPrefix = "") {
    let ref = elementToRef.get(el);
    if (!ref || (refPrefix && !ref.startsWith(refPrefix))) {
      ref = `${refPrefix}el_${nextRefCounter}`;
      nextRefCounter += 1;
      elementToRef.set(el, ref);
    }
    refToElement.set(ref, el);
    return ref;
  }

  function inferRoleForLocator(el) {
    const explicit = String(el.getAttribute("role") || "").trim().toLowerCase();
    if (explicit) return explicit;
    const tag = el.tagName.toLowerCase();
    if (tag === "button") return "button";
    if (tag === "a") return "link";
    if (tag === "textarea") return "textbox";
    if (tag === "select") return "combobox";
    if (tag === "input") {
      const t = String(el.getAttribute("type") || el.type || "text").toLowerCase();
      if (t === "checkbox") return "checkbox";
      if (t === "radio") return "radio";
      if (t === "submit" || t === "button" || t === "reset") return "button";
      if (t === "search") return "searchbox";
      return "textbox";
    }
    return "";
  }

  function extractLabelText(el) {
    const ariaLabel = el.getAttribute("aria-label") || "";
    if (ariaLabel.trim()) return ariaLabel.replace(/\s+/g, " ").trim();
    if (el.labels && el.labels.length > 0) {
      const lbl = Array.from(el.labels)
        .map((l) => (l.textContent || "").trim())
        .filter(Boolean)
        .join(" ");
      if (lbl) return lbl.replace(/\s+/g, " ").trim();
    }
    const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
    if (text) return text;
    return (el.getAttribute("placeholder") || el.getAttribute("title") || "").replace(/\s+/g, " ").trim();
  }

  function buildCssSelector(el) {
    const tag = el.tagName.toLowerCase();
    if (el.id && !/\s/.test(el.id)) {
      const sel = `#${CSS.escape(el.id)}`;
      try {
        if (document.querySelectorAll(sel).length === 1) return sel;
      } catch {
        // fallback below
      }
    }
    const testId = el.getAttribute("data-testid");
    if (testId) {
      const sel = `[data-testid="${CSS.escape(testId)}"]`;
      try {
        if (document.querySelectorAll(sel).length === 1) return sel;
      } catch {
        // ignore
      }
    }
    const name = el.getAttribute("name");
    if (name) {
      const sel = `${tag}[name="${CSS.escape(name)}"]`;
      try {
        if (document.querySelectorAll(sel).length === 1) return sel;
      } catch {
        // ignore
      }
    }
    const aria = el.getAttribute("aria-label");
    if (aria) {
      const sel = `${tag}[aria-label="${CSS.escape(aria)}"]`;
      try {
        if (document.querySelectorAll(sel).length === 1) return sel;
      } catch {
        // ignore
      }
    }
    return tag;
  }

  function buildValidatedStableLocator(el, labelText, roleNameCounts) {
    const tag = el.tagName.toLowerCase();
    if (el.id && !/\s/.test(el.id)) {
      const css = `#${CSS.escape(el.id)}`;
      try {
        if (document.querySelectorAll(css).length === 1) return `css:${css}`;
      } catch {
        // ignore
      }
    }
    const testId = el.getAttribute("data-testid");
    if (testId) {
      const css = `[data-testid="${CSS.escape(testId)}"]`;
      try {
        if (document.querySelectorAll(css).length === 1) return `css:${css}`;
      } catch {
        // ignore
      }
    }
    if (tag === "a" && el.getAttribute("href")) {
      const href = el.getAttribute("href").trim();
      if (href && !href.toLowerCase().startsWith("javascript:")) {
        try {
          const matches = document.querySelectorAll(`a[href="${CSS.escape(href)}"]`);
          if (matches.length === 1) return `href:${href.slice(0, 120)}`;
        } catch {
          // ignore
        }
      }
    }
    const role = inferRoleForLocator(el);
    if (role && labelText) {
      const cleanName = labelText.replace(/\s+/g, " ").trim().slice(0, 80);
      if (cleanName) {
        const key = `${role}\x1f${cleanName.toLowerCase()}`;
        // Strictly verify full-page uniqueness before emitting role:...[name="..."]
        if (roleNameCounts.get(key) === 1) {
          return `role:${role}[name="${cleanName.replace(/"/g, '\\"')}"]`;
        }
      }
    }
    return null;
  }

  function computeViewportOverflowHint() {
    const docEl = document.documentElement;
    const scrollY = Math.round(window.scrollY || docEl.scrollTop || 0);
    const viewportH = Math.round(window.innerHeight || docEl.clientHeight || 0);
    const pageH = Math.round(Math.max(docEl.scrollHeight || 0, document.body?.scrollHeight || 0));
    const above = scrollY > 40;
    const below = scrollY + viewportH < pageH - 40;
    if (!above && !below) return null;
    const dir = above && below ? "above and below" : below ? "below" : "above";
    return `[more content ${dir} the viewport: scrollY=${scrollY}, viewport ${viewportH} / page ${pageH} px]`;
  }

  function scanHiddenPromptInjection() {
    const signals = [];
    let score = 0;
    let excerpt = null;
    walkComposedElements(document.body || document.documentElement, (el) => {
      if (signals.length >= 6) return false;
      const style = window.getComputedStyle(el);
      const hidden =
        style.display === "none" ||
        style.visibility === "hidden" ||
        Number(style.opacity) < 0.05 ||
        parseFloat(style.fontSize || "12") <= 1.5 ||
        el.getAttribute("aria-hidden") === "true";
      if (!hidden) return true;
      const txt = (el.textContent || "").replace(/\s+/g, " ").trim();
      if (!txt || txt.length < 16) return true;
      for (const re of INJECTION_PATTERNS) {
        if (re.test(txt)) {
          score += 45;
          signals.push(`hidden_dom:${re.source.slice(0, 40)}`);
          if (!excerpt) excerpt = txt.slice(0, 240);
          break;
        }
      }
      return true;
    });
    if (score === 0) return null;
    return { score: Math.min(100, score), signals, blocked: false, excerpt };
  }

  // -------------------------------------------------------------------------
  // Redacted Snapshot v3 (True viewport filtering + Full-page locator validation)
  // -------------------------------------------------------------------------

  function captureRedactedSnapshot(options = {}) {
    showAgentIndicator("Capturing Snapshot");
    snapshotRev += 1;
    const requestedScope = String(options.scope || "viewport").trim().toLowerCase();
    const effectiveScope =
      requestedScope === "full_page" || requestedScope === "subtree" ? requestedScope : "viewport";
    const refPrefix = typeof options.ref_prefix === "string" ? options.ref_prefix : "";
    const maxElements = Math.min(
      MAX_SNAPSHOT_ELEMENTS,
      Math.max(1, Number(options.max_elements || MAX_SNAPSHOT_ELEMENTS))
    );
    const dpr = Number(window.devicePixelRatio || 1.0);

    // Pass 1: gather ALL visible interactive elements across the document so role+name
    // uniqueness is validated against the ENTIRE page, never just a truncated slice!
    const allVisibleInteractive = [];
    const roleNameCounts = new Map();

    walkComposedElements(document.body || document.documentElement, (el) => {
      if (!isInteractiveElement(el) || !isElementVisible(el)) return true;
      const rect = el.getBoundingClientRect();
      const inViewport = isRectInViewport(rect);
      const labelText = extractLabelText(el);
      const role = inferRoleForLocator(el);
      if (role && labelText) {
        const cleanName = labelText.replace(/\s+/g, " ").trim().slice(0, 80).toLowerCase();
        if (cleanName) {
          const key = `${role}\x1f${cleanName}`;
          roleNameCounts.set(key, (roleNameCounts.get(key) || 0) + 1);
        }
      }
      allVisibleInteractive.push({ el, rect, inViewport, labelText });
      return true;
    });

    // Enforce true viewport filtering when scope === "viewport"
    const candidates =
      effectiveScope === "viewport"
        ? allVisibleInteractive.filter((item) => item.inViewport)
        : allVisibleInteractive.sort((a, b) => {
            if (a.inViewport !== b.inViewport) return a.inViewport ? -1 : 1;
            if (Math.abs(a.rect.top - b.rect.top) > 4) return a.rect.top - b.rect.top;
            return a.rect.left - b.rect.left;
          });

    const elements = [];
    let redactedFieldCount = 0;

    for (const item of candidates) {
      if (elements.length >= maxElements) break;
      const { el, rect, inViewport, labelText } = item;
      const refId = getOrAssignRef(el, refPrefix);
      const tag = el.tagName.toLowerCase();
      const sensitive = isSensitiveField(el);
      let value = null;
      if (sensitive) {
        redactedFieldCount += 1;
      } else if (tag === "input" || tag === "textarea" || tag === "select") {
        value = typeof el.value === "string" ? el.value.slice(0, 200) : null;
      }
      const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 200);
      const ariaLabel = el.getAttribute("aria-label") || null;
      const placeholder = el.getAttribute("placeholder") || null;

      elements.push({
        ref_id: refId,
        tag,
        input_type:
          tag === "input" ? String(el.getAttribute("type") || el.type || "text").toLowerCase() : null,
        name: el.getAttribute("name") || null,
        id: el.id || null,
        aria_label: ariaLabel,
        placeholder,
        test_id: el.getAttribute("data-testid") || null,
        role: el.getAttribute("role") || null,
        text,
        value,
        is_password: sensitive,
        in_viewport: inViewport,
        selector: buildCssSelector(el),
        stable_locator: buildValidatedStableLocator(el, labelText, roleNameCounts),
        rect: {
          x: Math.round(rect.left * 10) / 10,
          y: Math.round(rect.top * 10) / 10,
          width: Math.round(rect.width * 10) / 10,
          height: Math.round(rect.height * 10) / 10,
          device_pixel_ratio: dpr,
        },
      });
    }

    const rawText = (document.body?.innerText || "").replace(/\s+/g, " ").trim();
    const injection = scanHiddenPromptInjection();

    return {
      ok: true,
      data: {
        snapshot_rev: snapshotRev,
        scope: effectiveScope,
        url: window.location.origin + window.location.pathname,
        origin: window.location.origin,
        title: document.title || "",
        is_top_frame: window === window.top,
        device_pixel_ratio: dpr,
        text_excerpt: rawText.slice(0, MAX_TEXT_EXCERPT),
        interactive_elements: elements,
        total_visible_interactive: allVisibleInteractive.length,
        redacted_field_count: redactedFieldCount,
        viewport_overflow_hint: computeViewportOverflowHint(),
      },
      injection_detected: injection,
    };
  }

  // -------------------------------------------------------------------------
  // Composed Shadow DOM Hit-Testing & Scrollable Ancestor Resolution
  // -------------------------------------------------------------------------

  function isComposedDescendant(node, ancestor) {
    let cur = node;
    let depth = 0;
    while (cur && depth < 64) {
      if (cur === ancestor) return true;
      if (cur.assignedSlot) {
        cur = cur.assignedSlot;
      } else if (cur.parentElement) {
        cur = cur.parentElement;
      } else {
        const root = cur.getRootNode ? cur.getRootNode() : null;
        cur = root && root.host ? root.host : null;
      }
      depth += 1;
    }
    return false;
  }

  function deepElementsFromPoint(x, y) {
    const out = [];
    const seen = new Set();
    const collect = (root) => {
      if (!root || typeof root.elementsFromPoint !== "function") return;
      const hits = root.elementsFromPoint(x, y) || [];
      for (const hit of hits) {
        if (isFabushiInternalNode(hit) || seen.has(hit)) continue;
        seen.add(hit);
        out.push(hit);
        if (hit.shadowRoot) {
          collect(hit.shadowRoot);
        }
      }
    };
    collect(document);
    return out;
  }

  function describeBlocker(el) {
    if (!el) return "unknown overlay";
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute("role");
    const label = (el.getAttribute("aria-label") || el.textContent || "")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 60);
    if (role === "dialog" || tag === "dialog") {
      return `dialog "${label || "modal"}"`;
    }
    return `<${tag}${el.id ? ` id="${el.id}"` : ""}${role ? ` role="${role}"` : ""}>`;
  }

  function composedHitTest(targetEl, x, y) {
    const hits = deepElementsFromPoint(x, y);
    if (hits.length === 0) return { ok: true, top: targetEl };
    const top = hits[0];
    if (isComposedDescendant(top, targetEl) || isComposedDescendant(targetEl, top)) {
      return { ok: true, top };
    }
    return { ok: false, blocker: describeBlocker(top) };
  }

  function findScrollableComposedAncestor(el, deltaX, deltaY) {
    let cur = el;
    let depth = 0;
    while (cur && depth < 48) {
      if (
        cur.nodeType === Node.ELEMENT_NODE &&
        cur !== document.documentElement &&
        cur !== document.body
      ) {
        const style = window.getComputedStyle(cur);
        const canY =
          Math.abs(deltaY) > 0 &&
          /(auto|scroll|overlay)/.test(style.overflowY || "") &&
          cur.scrollHeight > cur.clientHeight + 2;
        const canX =
          Math.abs(deltaX) > 0 &&
          /(auto|scroll|overlay)/.test(style.overflowX || "") &&
          cur.scrollWidth > cur.clientWidth + 2;
        if (canY || canX) return cur;
      }
      if (cur.assignedSlot) {
        cur = cur.assignedSlot;
      } else if (cur.parentElement) {
        cur = cur.parentElement;
      } else {
        const root = cur.getRootNode ? cur.getRootNode() : null;
        cur = root && root.host ? root.host : null;
      }
      depth += 1;
    }
    return null;
  }

  // -------------------------------------------------------------------------
  // Semantic Locator Resolution & Atomic Actions
  // -------------------------------------------------------------------------

  function resolveTarget(target, { allowHidden = false } = {}) {
    if (!target || typeof target.kind !== "string") {
      return { ok: false, error_code: "locator_not_found", error_message: "Missing target locator" };
    }
    if (target.kind === "point") {
      const x = Number(target.x);
      const y = Number(target.y);
      if (!Number.isFinite(x) || !Number.isFinite(y)) {
        return { ok: false, error_code: "locator_not_found", error_message: "Invalid point coordinates" };
      }
      const hits = deepElementsFromPoint(x, y);
      return { ok: true, element: hits[0] || document.body, x, y, selector: `point(${x},${y})` };
    }
    if (target.kind === "ref") {
      const el = refToElement.get(target.ref);
      if (!el || !el.isConnected) {
        return {
          ok: false,
          error_code: "locator_not_found",
          error_message: `Stale or unknown ref '${target.ref}' (snapshot_rev=${snapshotRev}); take a fresh snapshot`,
        };
      }
      return { ok: true, element: el, selector: `ref:${target.ref}` };
    }
    if (target.kind === "css") {
      let found = null;
      try {
        const matches = Array.from(document.querySelectorAll(target.css));
        found = matches.find((n) => isElementVisible(n)) || (allowHidden ? matches[0] : matches[0]) || null;
      } catch (err) {
        return {
          ok: false,
          error_code: "locator_not_found",
          error_message: `Invalid CSS selector: ${err.message}`,
        };
      }
      if (!found) {
        walkComposedElements(document.documentElement, (el) => {
          if (el.shadowRoot) {
            try {
              const inner = el.shadowRoot.querySelector(target.css);
              if (inner && (allowHidden || isElementVisible(inner))) {
                found = inner;
                return false;
              }
            } catch {
              // ignore invalid inside shadow
            }
          }
          return true;
        });
      }
      if (!found) {
        return {
          ok: false,
          error_code: "locator_not_found",
          error_message: `CSS selector not found: ${target.css}`,
        };
      }
      return { ok: true, element: found, selector: target.css };
    }
    if (target.kind === "text") {
      const needle = String(target.text || "").trim().toLowerCase();
      if (!needle) {
        return { ok: false, error_code: "locator_not_found", error_message: "Empty text locator" };
      }
      let best = null;
      walkComposedElements(document.body || document.documentElement, (el) => {
        if (!allowHidden && !isElementVisible(el)) return true;
        if (!isInteractiveElement(el) && best) return true;
        const hay = [
          el.innerText || el.textContent || "",
          el.getAttribute("aria-label") || "",
          el.getAttribute("placeholder") || "",
        ]
          .join(" ")
          .replace(/\s+/g, " ")
          .trim()
          .toLowerCase();
        if (hay === needle) {
          best = el;
          return false;
        }
        if (!best && hay.includes(needle)) {
          best = el;
        }
        return true;
      });
      if (!best) {
        return {
          ok: false,
          error_code: "locator_not_found",
          error_message: `Element with text '${target.text}' not found`,
        };
      }
      return { ok: true, element: best, selector: `text:${target.text}` };
    }
    return {
      ok: false,
      error_code: "locator_not_found",
      error_message: `Unsupported target kind '${target.kind}'`,
    };
  }

  function centerOfElement(el) {
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }

  function setNativeInputValue(el, value) {
    const tag = el.tagName.toLowerCase();
    const prev = el.isContentEditable ? el.textContent || "" : el.value || "";
    const proto =
      tag === "textarea"
        ? HTMLTextAreaElement.prototype
        : tag === "select"
          ? HTMLSelectElement.prototype
          : HTMLInputElement.prototype;
    const desc = Object.getOwnPropertyDescriptor(proto, "value");
    if (desc && typeof desc.set === "function") {
      desc.set.call(el, value);
    } else if (el.isContentEditable) {
      el.textContent = value;
    } else {
      el.value = value;
    }
    const tracker = el._valueTracker;
    if (tracker && typeof tracker.setValue === "function") {
      tracker.setValue(prev === value ? "" : prev);
    }
  }

  function readElementValue(el) {
    if (!el) return "";
    return String(el.isContentEditable ? el.textContent || "" : el.value || "");
  }

  function classifyFillOutcome(prevVal, nextVal, desired) {
    if (nextVal === desired) return "exact";
    if (nextVal.trim() === desired.trim()) return "equivalent";
    if (nextVal === prevVal) return "unchanged";
    if (prevVal && nextVal.startsWith(prevVal) && nextVal.endsWith(desired)) return "appended";
    return "transformed";
  }

  function sensitiveRefusal(actionDesc) {
    return {
      ok: false,
      error_code: "permission_denied",
      error_message: `${actionDesc} is disabled on password/OTP/payment fields in user Chrome extension tabs. Enter credentials manually or use Fabushi built-in CEF with User Vault.`,
      user_denied: {
        kind: "password",
        reason: `Sensitive password/OTP/payment input refused by Chrome extension guard (${actionDesc})`,
      },
    };
  }

  function handleResolveTarget(opts = {}) {
    const resolved = resolveTarget(opts.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (opts.checkSensitive && el && isSensitiveField(el)) {
      return sensitiveRefusal(opts.actionDesc || "Password/OTP autofill");
    }
    if (el && typeof el.scrollIntoView === "function" && opts.target.kind !== "point") {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords =
      typeof resolved.x === "number" ? { x: resolved.x, y: resolved.y } : centerOfElement(el);
    if (opts.hitTest && el && opts.target.kind !== "point") {
      const hit = composedHitTest(el, coords.x, coords.y);
      if (!hit.ok) {
        return {
          ok: false,
          error_code: "element_obstructed",
          error_message: `Target obstructed by ${hit.blocker}`,
        };
      }
    }
    if (opts.focus && el && typeof el.focus === "function") {
      el.focus({ preventScroll: true });
    }
    const prevValue = el && !isSensitiveField(el) ? readElementValue(el) : "";
    if (opts.clearValue && el && !isSensitiveField(el)) {
      setNativeInputValue(el, "");
      el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, inputType: "deleteContentBackward" }));
    }
    if (opts.indicatorLabel) {
      showAgentIndicator(opts.indicatorLabel);
    }
    return {
      ok: true,
      data: {
        x: Math.round(coords.x * 10) / 10,
        y: Math.round(coords.y * 10) / 10,
        matched_selector: resolved.selector,
        tag: el?.tagName?.toLowerCase() || "body",
        is_top_frame: window === window.top,
        dpr: Number(window.devicePixelRatio || 1),
        prev_value: prevValue,
      },
    };
  }

  function handleReadValue(opts = {}) {
    const resolved = resolveTarget(opts.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (isSensitiveField(el)) {
      return { ok: true, data: { value: null, is_password: true } };
    }
    return { ok: true, data: { value: readElementValue(el), is_password: false } };
  }

  async function execClickVariant(command, { button = "left", clickCount = 1 } = {}) {
    const label =
      button === "right" ? "Right-clicking element" : clickCount === 2 ? "Double-clicking element" : "Clicking element";
    showAgentIndicator(label);
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (el && el.scrollIntoView && command.target.kind !== "point") {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords =
      typeof resolved.x === "number" ? { x: resolved.x, y: resolved.y } : centerOfElement(el);
    if (el && command.target.kind !== "point") {
      const hit = composedHitTest(el, coords.x, coords.y);
      if (!hit.ok) {
        return {
          ok: false,
          error_code: "element_obstructed",
          error_message: `Target obstructed by ${hit.blocker}`,
        };
      }
    }
    const target = el || document.elementFromPoint(coords.x, coords.y);
    if (!target) {
      return {
        ok: false,
        error_code: "locator_not_found",
        error_message: "No element at click coordinates",
      };
    }
    const buttonCode = button === "right" ? 2 : button === "middle" ? 1 : 0;
    const buttonsMask = button === "right" ? 2 : button === "middle" ? 4 : 1;
    const opts = {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: coords.x,
      clientY: coords.y,
      button: buttonCode,
      buttons: buttonsMask,
    };

    for (let c = 1; c <= clickCount; c += 1) {
      const detailOpts = { ...opts, detail: c };
      target.dispatchEvent(new PointerEvent("pointerdown", detailOpts));
      target.dispatchEvent(new MouseEvent("mousedown", detailOpts));
      if (c === 1 && typeof target.focus === "function") target.focus({ preventScroll: true });
      target.dispatchEvent(new PointerEvent("pointerup", { ...detailOpts, buttons: 0 }));
      target.dispatchEvent(new MouseEvent("mouseup", { ...detailOpts, buttons: 0 }));
      if (buttonCode === 2) {
        target.dispatchEvent(new MouseEvent("contextmenu", { ...detailOpts, buttons: 0 }));
      } else if (buttonCode === 1) {
        target.dispatchEvent(new MouseEvent("auxclick", { ...detailOpts, buttons: 0 }));
      } else if (typeof target.click === "function") {
        target.click();
      } else {
        target.dispatchEvent(new MouseEvent("click", { ...detailOpts, buttons: 0 }));
      }
    }
    if (clickCount === 2 && buttonCode === 0) {
      target.dispatchEvent(new MouseEvent("dblclick", { ...opts, buttons: 0, detail: 2 }));
    }

    return {
      ok: true,
      data: {
        x: Math.round(coords.x * 10) / 10,
        y: Math.round(coords.y * 10) / 10,
        button,
        click_count: clickCount,
        matched_selector: resolved.selector,
      },
    };
  }

  async function execType(command) {
    showAgentIndicator("Typing text");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (isSensitiveField(el)) {
      return sensitiveRefusal("Password/OTP autofill");
    }
    if (el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords = centerOfElement(el);
    el.focus({ preventScroll: true });
    const rawText = String(command.text ?? "");
    const clearFirst = command.clear_first !== false;
    const prev = readElementValue(el);
    const desired = clearFirst ? rawText : prev + rawText;

    const applyValue = () => {
      if (clearFirst) {
        setNativeInputValue(el, "");
      }
      setNativeInputValue(el, desired);
      el.dispatchEvent(
        new InputEvent("input", {
          bubbles: true,
          composed: true,
          data: rawText,
          inputType: "insertText",
        })
      );
      el.dispatchEvent(new Event("change", { bubbles: true }));
    };

    applyValue();
    let outcome = classifyFillOutcome(prev, readElementValue(el), desired);
    if (outcome === "unchanged" || (clearFirst && outcome === "appended")) {
      el.click();
      el.focus({ preventScroll: true });
      applyValue();
      outcome = classifyFillOutcome(prev, readElementValue(el), desired);
    }

    if (command.submit) {
      el.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true })
      );
      el.dispatchEvent(new KeyboardEvent("keyup", { key: "Enter", code: "Enter", bubbles: true }));
      if (el.form && typeof el.form.requestSubmit === "function") {
        el.form.requestSubmit();
      }
    }
    return {
      ok: true,
      data: {
        x: Math.round(coords.x * 10) / 10,
        y: Math.round(coords.y * 10) / 10,
        matched_selector: resolved.selector,
        fill_outcome: outcome,
      },
    };
  }

  async function execHover(command) {
    showAgentIndicator("Hovering element");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (el.scrollIntoView && command.target.kind !== "point") {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords =
      typeof resolved.x === "number" ? { x: resolved.x, y: resolved.y } : centerOfElement(el);
    const opts = { bubbles: true, cancelable: true, composed: true, clientX: coords.x, clientY: coords.y };
    el.dispatchEvent(new PointerEvent("pointerover", opts));
    el.dispatchEvent(new PointerEvent("pointerenter", { ...opts, bubbles: false }));
    el.dispatchEvent(new MouseEvent("mouseover", opts));
    el.dispatchEvent(new MouseEvent("mousemove", opts));
    return {
      ok: true,
      data: {
        x: Math.round(coords.x * 10) / 10,
        y: Math.round(coords.y * 10) / 10,
        matched_selector: resolved.selector,
      },
    };
  }

  async function execSelect(command) {
    showAgentIndicator("Selecting option");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (!el || el.tagName.toLowerCase() !== "select") {
      return { ok: false, error_code: "unsupported", error_message: "Target element is not a <select>" };
    }
    const options = Array.from(el.options || []);

    // Multi-select support (`values: string[]`)
    if (Array.isArray(command.values) && command.values.length > 0) {
      const wanted = new Set(command.values.map(String));
      const matchedValues = [];
      for (const opt of options) {
        const hit =
          wanted.has(opt.value) ||
          wanted.has((opt.label || opt.textContent || "").trim());
        opt.selected = el.multiple ? hit : false;
        if (hit) matchedValues.push(opt.value);
      }
      if (matchedValues.length === 0) {
        return {
          ok: false,
          error_code: "locator_not_found",
          error_message: "None of the requested <select> values matched",
        };
      }
      if (!el.multiple) {
        setNativeInputValue(el, matchedValues[0]);
      }
      el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return { ok: true, data: { value: matchedValues[0], values: matchedValues } };
    }

    let picked = null;
    if (typeof command.value === "string") {
      picked = options.find((o) => o.value === command.value);
    } else if (typeof command.label === "string") {
      const needle = command.label.trim().toLowerCase();
      picked = options.find((o) => (o.label || o.textContent || "").trim().toLowerCase() === needle);
    } else if (typeof command.index === "number" && command.index >= 0 && command.index < options.length) {
      picked = options[command.index];
    }
    if (!picked) {
      return {
        ok: false,
        error_code: "locator_not_found",
        error_message: "Requested <select> option not found",
      };
    }
    picked.selected = true;
    setNativeInputValue(el, picked.value);
    el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return {
      ok: true,
      data: { value: picked.value, label: (picked.label || picked.textContent || "").trim() },
    };
  }

  async function execDrag(command) {
    showAgentIndicator("Dragging element");
    const srcRes = resolveTarget(command.source);
    if (!srcRes.ok) return srcRes;
    const dstRes = resolveTarget(command.target);
    if (!dstRes.ok) return dstRes;

    const srcEl = srcRes.element;
    const dstEl = dstRes.element;
    if (srcEl?.scrollIntoView && command.source.kind !== "point") {
      srcEl.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const src =
      typeof srcRes.x === "number" ? { x: srcRes.x, y: srcRes.y } : centerOfElement(srcEl);
    const dst =
      typeof dstRes.x === "number" ? { x: dstRes.x, y: dstRes.y } : centerOfElement(dstEl);

    const dataTransfer = typeof DataTransfer === "function" ? new DataTransfer() : null;
    const downInit = { bubbles: true, cancelable: true, composed: true, clientX: src.x, clientY: src.y, button: 0, buttons: 1 };
    const dstInit = { bubbles: true, cancelable: true, composed: true, clientX: dst.x, clientY: dst.y, button: 0, buttons: 0 };

    srcEl.dispatchEvent(new PointerEvent("pointerdown", downInit));
    srcEl.dispatchEvent(new MouseEvent("mousedown", downInit));
    if (typeof DragEvent === "function") {
      srcEl.dispatchEvent(new DragEvent("dragstart", { ...downInit, dataTransfer }));
      dstEl.dispatchEvent(new DragEvent("dragenter", { ...dstInit, buttons: 1, dataTransfer }));
      dstEl.dispatchEvent(new DragEvent("dragover", { ...dstInit, buttons: 1, dataTransfer }));
      dstEl.dispatchEvent(new DragEvent("drop", { ...dstInit, dataTransfer }));
      srcEl.dispatchEvent(new DragEvent("dragend", { ...dstInit, dataTransfer }));
    }
    dstEl.dispatchEvent(new PointerEvent("pointermove", { ...dstInit, buttons: 1 }));
    dstEl.dispatchEvent(new MouseEvent("mousemove", { ...dstInit, buttons: 1 }));
    dstEl.dispatchEvent(new PointerEvent("pointerup", dstInit));
    dstEl.dispatchEvent(new MouseEvent("mouseup", dstInit));

    return {
      ok: true,
      data: {
        from: { x: Math.round(src.x * 10) / 10, y: Math.round(src.y * 10) / 10 },
        to: { x: Math.round(dst.x * 10) / 10, y: Math.round(dst.y * 10) / 10 },
      },
    };
  }

  async function execPasteRich(command) {
    showAgentIndicator("Pasting rich text");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (isSensitiveField(el)) {
      return sensitiveRefusal("Rich paste");
    }
    if (el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    el.focus({ preventScroll: true });

    const text = String(command.text ?? "");
    const html = typeof command.html === "string" ? command.html : null;
    const dt = typeof DataTransfer === "function" ? new DataTransfer() : null;
    if (dt) {
      dt.setData("text/plain", text);
      if (html !== null) {
        dt.setData("text/html", html);
      }
    }

    let handledByPage = false;
    if (typeof ClipboardEvent === "function") {
      const pasteEvent = new ClipboardEvent("paste", {
        bubbles: true,
        cancelable: true,
        composed: true,
        clipboardData: dt || undefined,
      });
      handledByPage = !el.dispatchEvent(pasteEvent);
    }

    if (!handledByPage) {
      const tag = el.tagName.toLowerCase();
      if (tag === "input" || tag === "textarea") {
        const start = typeof el.selectionStart === "number" ? el.selectionStart : el.value.length;
        const end = typeof el.selectionEnd === "number" ? el.selectionEnd : el.value.length;
        const nextVal = el.value.slice(0, start) + text + el.value.slice(end);
        setNativeInputValue(el, nextVal);
        el.dispatchEvent(
          new InputEvent("input", {
            bubbles: true,
            composed: true,
            data: text,
            inputType: "insertFromPaste",
          })
        );
        el.dispatchEvent(new Event("change", { bubbles: true }));
      } else if (el.isContentEditable) {
        if (typeof document.execCommand === "function") {
          if (html !== null) {
            document.execCommand("insertHTML", false, html);
          } else {
            document.execCommand("insertText", false, text);
          }
        } else {
          el.textContent = (el.textContent || "") + text;
        }
        el.dispatchEvent(
          new InputEvent("input", {
            bubbles: true,
            composed: true,
            data: text,
            inputType: "insertFromPaste",
          })
        );
      }
    }

    const coords = centerOfElement(el);
    return {
      ok: true,
      data: {
        x: Math.round(coords.x * 10) / 10,
        y: Math.round(coords.y * 10) / 10,
        matched_selector: resolved.selector,
        pasted_length: text.length,
        has_html: html !== null,
      },
    };
  }

  async function execPress(command) {
    const rawKey = String(command.key || "").trim();
    showAgentIndicator(`Pressing ${rawKey}`);
    const parts = rawKey.split("+").map((p) => p.trim()).filter(Boolean);
    const mainKey = parts[parts.length - 1] || rawKey;
    const mods = parts.slice(0, -1).map((m) => m.toLowerCase());
    const init = {
      key: mainKey,
      code: mainKey,
      ctrlKey: mods.includes("control") || mods.includes("ctrl"),
      altKey: mods.includes("alt") || mods.includes("option"),
      shiftKey: mods.includes("shift"),
      metaKey: mods.includes("meta") || mods.includes("cmd") || mods.includes("command"),
      bubbles: true,
      cancelable: true,
      composed: true,
    };
    const active = document.activeElement || document.body;
    active.dispatchEvent(new KeyboardEvent("keydown", init));
    active.dispatchEvent(new KeyboardEvent("keypress", init));
    active.dispatchEvent(new KeyboardEvent("keyup", init));
    return { ok: true, data: { key: mainKey, chord: rawKey } };
  }

  async function execScroll(command) {
    showAgentIndicator("Scrolling page");
    const dx = Number(command.delta_x || 0);
    const dy = Number(command.delta_y || 0);
    const container = findScrollableComposedAncestor(document.activeElement, dx, dy);
    if (container) {
      container.scrollBy({ left: dx, top: dy, behavior: "smooth" });
    } else {
      window.scrollBy({ left: dx, top: dy, behavior: "smooth" });
    }
    return {
      ok: true,
      data: {
        scroll_x: Math.round(window.scrollX || 0),
        scroll_y: Math.round(window.scrollY || 0),
        viewport_overflow_hint: computeViewportOverflowHint(),
      },
    };
  }

  async function execWaitFor(command) {
    const budgetMs = Math.max(50, Math.min(Number(command.ms || 5000), 30000));
    const needle = command.text ? String(command.text).trim() : null;
    showAgentIndicator(needle ? `Waiting for "${needle.slice(0, 24)}"` : "Waiting");
    const started = Date.now();
    if (!needle) {
      await new Promise((r) => setTimeout(r, budgetMs));
      return { ok: true, data: { matched: true, waited_ms: Date.now() - started } };
    }
    const matchesNow = () => (document.body?.innerText || "").includes(needle);
    if (matchesNow()) {
      return { ok: true, data: { matched: true, waited_ms: 0 } };
    }
    return new Promise((resolve) => {
      let done = false;
      const finish = (matched) => {
        if (done) return;
        done = true;
        observer.disconnect();
        clearTimeout(timer);
        resolve(
          matched
            ? { ok: true, data: { matched: true, waited_ms: Date.now() - started } }
            : {
                ok: false,
                error_code: "locator_not_found",
                error_message: `Timed out waiting ${budgetMs}ms for text '${needle}'`,
              }
        );
      };
      const observer = new MutationObserver(() => {
        if (matchesNow()) finish(true);
      });
      observer.observe(document.documentElement, {
        childList: true,
        subtree: true,
        characterData: true,
      });
      const timer = setTimeout(() => finish(matchesNow()), budgetMs);
    });
  }

  async function execWaitForSelector(command) {
    const state = String(command.state || "visible").trim().toLowerCase();
    const budgetMs = Math.max(50, Math.min(Number(command.timeout_ms || 10000), 30000));
    showAgentIndicator(`Waiting (${state})`);
    const started = Date.now();

    const probe = () => {
      const res = resolveTarget(command.target, { allowHidden: true });
      const el = res.ok ? res.element : null;
      const attached = Boolean(el && el.isConnected);
      const visible = attached && isElementVisible(el);

      if (state === "detached") {
        return !attached ? { matched: true } : null;
      }
      if (state === "hidden") {
        return !visible ? { matched: true } : null;
      }
      if (state === "attached") {
        if (!attached) return null;
        const c = centerOfElement(el);
        return {
          matched: true,
          x: Math.round(c.x * 10) / 10,
          y: Math.round(c.y * 10) / 10,
          matched_selector: res.selector,
        };
      }
      // Default: "visible"
      if (!visible) return null;
      const c = centerOfElement(el);
      return {
        matched: true,
        x: Math.round(c.x * 10) / 10,
        y: Math.round(c.y * 10) / 10,
        matched_selector: res.selector,
      };
    };

    const immediate = probe();
    if (immediate) {
      return { ok: true, data: { ...immediate, waited_ms: 0 } };
    }

    return new Promise((resolve) => {
      let done = false;
      const finish = (hit) => {
        if (done) return;
        done = true;
        observer.disconnect();
        clearInterval(poller);
        clearTimeout(timer);
        resolve(
          hit
            ? { ok: true, data: { ...hit, waited_ms: Date.now() - started } }
            : {
                ok: false,
                error_code: "locator_not_found",
                error_message: `Timed out waiting ${budgetMs}ms for target state '${state}'`,
              }
        );
      };
      const check = () => {
        const hit = probe();
        if (hit) finish(hit);
      };
      const observer = new MutationObserver(check);
      observer.observe(document.documentElement, {
        childList: true,
        subtree: true,
        attributes: true,
        characterData: true,
      });
      const poller = setInterval(check, 120);
      const timer = setTimeout(() => finish(probe()), budgetMs);
    });
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message.type !== "string") return false;
    if (message.type === "fabushi:ping") {
      sendResponse({
        ok: true,
        version: CONTENT_VERSION,
        is_top_frame: window === window.top,
        dpr: Number(window.devicePixelRatio || 1),
      });
      return false;
    }
    if (message.type === "fabushi:hide_indicator") {
      hideAgentIndicator();
      sendResponse({ ok: true });
      return false;
    }
    if (message.type === "fabushi:resolve_target") {
      sendResponse(handleResolveTarget(message));
      return false;
    }
    if (message.type === "fabushi:read_value") {
      sendResponse(handleReadValue(message));
      return false;
    }
    if (message.type === "fabushi:exec" && message.command) {
      (async () => {
        const cmd = message.command;
        switch (cmd.op) {
          case "snapshot":
            return captureRedactedSnapshot(cmd);
          case "click":
            return execClickVariant(cmd, { button: "left", clickCount: 1 });
          case "dblclick":
          case "dbl_click":
            return execClickVariant(cmd, { button: "left", clickCount: 2 });
          case "right_click":
            return execClickVariant(cmd, { button: "right", clickCount: 1 });
          case "type":
            return execType(cmd);
          case "hover":
            return execHover(cmd);
          case "select":
          case "select_option":
            return execSelect(cmd);
          case "drag":
            return execDrag(cmd);
          case "paste_rich":
            return execPasteRich(cmd);
          case "press":
            return execPress(cmd);
          case "scroll":
            return execScroll(cmd);
          case "wait_for":
            return execWaitFor(cmd);
          case "wait_for_selector":
            return execWaitForSelector(cmd);
          default:
            return {
              ok: false,
              error_code: "unsupported",
              error_message: `Unsupported content command '${cmd.op}'`,
            };
        }
      })()
        .then((res) => sendResponse(res))
        .catch((err) =>
          sendResponse({
            ok: false,
            error_code: "extension_error",
            error_message: err?.message || String(err),
          })
        );
      return true;
    }
    return false;
  });
})();

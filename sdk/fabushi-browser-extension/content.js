"use strict";

/**
 * Fabushi Chrome MV3 On-Demand Content Script.
 *
 * Capabilities:
 * - Redacted DOM Snapshot v2 (strict password/OTP/payment masking, open Shadow DOM walk,
 *   monotonic snapshot_rev, stable refs, uniqueness-validated stable_locator, fold hints,
 *   and hidden prompt-injection signal detection)
 * - Composed Shadow DOM hit-testing with obstruction attribution
 * - Semantic locator click, verified 5-state type (hard-refusing sensitive fields),
 *   hover, select, press, nearest-scrollable-ancestor scroll, and MutationObserver wait_for
 * - Closed-Shadow-DOM visual Fabushi agent indicator bar with instant Emergency Stop button
 */

(() => {
  if (globalThis.__FABUSHI_CONTENT_V2__) {
    return;
  }
  globalThis.__FABUSHI_CONTENT_V2__ = true;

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

  const MAX_SNAPSHOT_ELEMENTS = 180;
  const MAX_TEXT_EXCERPT = 4000;

  let snapshotRev = 0;
  let nextRefCounter = 1;
  const refToElement = new Map();
  const elementToRef = new WeakMap();

  // -------------------------------------------------------------------------
  // Visual Fabushi Agent Indicator Bar (Closed Shadow DOM)
  // -------------------------------------------------------------------------

  let indicatorHost = null;
  let indicatorLabelNode = null;

  function showAgentIndicator(actionLabel) {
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
    return el === indicatorHost || (el && el.getAttribute && el.getAttribute("data-fabushi-ui") === "1");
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
    if (!style || style.display === "none" || style.visibility === "hidden" || Number(style.opacity) === 0) {
      return false;
    }
    const rect = el.getBoundingClientRect();
    return rect.width > 0.5 && rect.height > 0.5;
  }

  function isInteractiveElement(el) {
    const tag = el.tagName.toLowerCase();
    if (["a", "button", "input", "textarea", "select", "summary"].includes(tag)) {
      if (tag === "a" && !el.hasAttribute("href") && !el.hasAttribute("onclick") && !el.hasAttribute("role")) {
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

  function getOrAssignRef(el) {
    let ref = elementToRef.get(el);
    if (!ref) {
      ref = `el_${nextRefCounter}`;
      nextRefCounter += 1;
      elementToRef.set(el, ref);
    }
    refToElement.set(ref, el);
    return ref;
  }

  function buildCssSelector(el) {
    const tag = el.tagName.toLowerCase();
    if (el.id && /^[A-Za-z_][\w-]*$/.test(el.id)) {
      const sel = `#${CSS.escape(el.id)}`;
      if (document.querySelectorAll(sel).length === 1) return sel;
    }
    const testId = el.getAttribute("data-testid");
    if (testId) {
      const sel = `[data-testid="${CSS.escape(testId)}"]`;
      if (document.querySelectorAll(sel).length === 1) return sel;
    }
    const name = el.getAttribute("name");
    if (name) {
      const sel = `${tag}[name="${CSS.escape(name)}"]`;
      if (document.querySelectorAll(sel).length === 1) return sel;
    }
    const aria = el.getAttribute("aria-label");
    if (aria) {
      const sel = `${tag}[aria-label="${CSS.escape(aria)}"]`;
      if (document.querySelectorAll(sel).length === 1) return sel;
    }
    return tag;
  }

  function buildValidatedStableLocator(el, labelText) {
    const tag = el.tagName.toLowerCase();
    if (el.id && /^[A-Za-z_][\w-]*$/.test(el.id)) {
      const css = `#${CSS.escape(el.id)}`;
      if (document.querySelectorAll(css).length === 1) return `css:${css}`;
    }
    if (tag === "a" && el.getAttribute("href")) {
      const href = el.getAttribute("href").trim();
      if (href && !href.startsWith("javascript:")) {
        const matches = document.querySelectorAll(`a[href="${CSS.escape(href)}"]`);
        if (matches.length === 1) return `href:${href.slice(0, 120)}`;
      }
    }
    const role = el.getAttribute("role") || (tag === "button" ? "button" : tag === "a" ? "link" : "");
    if (role && labelText) {
      const cleanName = labelText.replace(/\s+/g, " ").trim().slice(0, 80);
      if (cleanName) return `role:${role}[name="${cleanName}"]`;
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
  // Redacted Snapshot v2
  // -------------------------------------------------------------------------

  function captureRedactedSnapshot() {
    showAgentIndicator("Capturing Snapshot");
    snapshotRev += 1;
    const dpr = Number(window.devicePixelRatio || 1.0);
    const elements = [];
    let redactedFieldCount = 0;

    walkComposedElements(document.body || document.documentElement, (el) => {
      if (elements.length >= MAX_SNAPSHOT_ELEMENTS) return false;
      if (!isInteractiveElement(el) || !isElementVisible(el)) return true;

      const refId = getOrAssignRef(el);
      const tag = el.tagName.toLowerCase();
      const sensitive = isSensitiveField(el);
      let value = null;
      if (sensitive) {
        redactedFieldCount += 1;
      } else if (tag === "input" || tag === "textarea" || tag === "select") {
        value = typeof el.value === "string" ? el.value.slice(0, 200) : null;
      }
      const rect = el.getBoundingClientRect();
      const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 200);
      const ariaLabel = el.getAttribute("aria-label") || null;
      const placeholder = el.getAttribute("placeholder") || null;

      elements.push({
        ref_id: refId,
        tag,
        input_type: tag === "input" ? String(el.getAttribute("type") || el.type || "text").toLowerCase() : null,
        name: el.getAttribute("name") || null,
        id: el.id || null,
        aria_label: ariaLabel,
        placeholder,
        test_id: el.getAttribute("data-testid") || null,
        role: el.getAttribute("role") || null,
        text,
        value,
        is_password: sensitive,
        selector: buildCssSelector(el),
        stable_locator: buildValidatedStableLocator(el, ariaLabel || text || placeholder),
        rect: {
          x: Math.round(rect.left * 10) / 10,
          y: Math.round(rect.top * 10) / 10,
          width: Math.round(rect.width * 10) / 10,
          height: Math.round(rect.height * 10) / 10,
          device_pixel_ratio: dpr,
        },
      });
      return true;
    });

    const rawText = (document.body?.innerText || "").replace(/\s+/g, " ").trim();
    const injection = scanHiddenPromptInjection();

    return {
      ok: true,
      data: {
        snapshot_rev: snapshotRev,
        scope: "viewport",
        url: window.location.origin + window.location.pathname,
        origin: window.location.origin,
        title: document.title || "",
        text_excerpt: rawText.slice(0, MAX_TEXT_EXCERPT),
        interactive_elements: elements,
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
    const label = (el.getAttribute("aria-label") || el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 60);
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
      if (cur.nodeType === Node.ELEMENT_NODE && cur !== document.documentElement && cur !== document.body) {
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

  function resolveTarget(target) {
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
        found = document.querySelector(target.css);
      } catch (err) {
        return { ok: false, error_code: "locator_not_found", error_message: `Invalid CSS selector: ${err.message}` };
      }
      if (!found) {
        walkComposedElements(document.documentElement, (el) => {
          if (el.shadowRoot) {
            try {
              const inner = el.shadowRoot.querySelector(target.css);
              if (inner) {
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
        return { ok: false, error_code: "locator_not_found", error_message: `CSS selector not found: ${target.css}` };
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
        if (!isInteractiveElement(el) || !isElementVisible(el)) return true;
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
        return { ok: false, error_code: "locator_not_found", error_message: `Element with text '${target.text}' not found` };
      }
      return { ok: true, element: best, selector: `text:${target.text}` };
    }
    return { ok: false, error_code: "locator_not_found", error_message: `Unsupported target kind '${target.kind}'` };
  }

  function centerOfElement(el) {
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }

  function setNativeInputValue(el, value) {
    const tag = el.tagName.toLowerCase();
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
  }

  function classifyFillOutcome(prevVal, nextVal, desired) {
    if (nextVal === desired) return "exact";
    if (nextVal.trim() === desired.trim()) return "equivalent";
    if (nextVal === prevVal) return "unchanged";
    if (prevVal && nextVal.startsWith(prevVal) && nextVal.endsWith(desired)) return "appended";
    return "transformed";
  }

  async function execClick(command) {
    showAgentIndicator("Clicking element");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (el && el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords = typeof resolved.x === "number" ? { x: resolved.x, y: resolved.y } : centerOfElement(el);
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
      return { ok: false, error_code: "locator_not_found", error_message: "No element at click coordinates" };
    }
    const opts = { bubbles: true, cancelable: true, composed: true, clientX: coords.x, clientY: coords.y, button: 0 };
    target.dispatchEvent(new PointerEvent("pointerdown", opts));
    target.dispatchEvent(new MouseEvent("mousedown", opts));
    if (typeof target.focus === "function") target.focus({ preventScroll: true });
    target.dispatchEvent(new PointerEvent("pointerup", opts));
    target.dispatchEvent(new MouseEvent("mouseup", opts));
    target.click();
    return {
      ok: true,
      data: { x: Math.round(coords.x * 10) / 10, y: Math.round(coords.y * 10) / 10, matched_selector: resolved.selector },
    };
  }

  async function execType(command) {
    showAgentIndicator("Typing text");
    const resolved = resolveTarget(command.target);
    if (!resolved.ok) return resolved;
    const el = resolved.element;
    if (isSensitiveField(el)) {
      return {
        ok: false,
        error_code: "permission_denied",
        error_message:
          "Password/OTP autofill is disabled on user Chrome extension tabs. Enter credentials manually or use Fabushi built-in CEF with User Vault.",
        user_denied: {
          kind: "password",
          reason: "Sensitive password/OTP input refused by Chrome extension guard",
        },
      };
    }
    if (el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords = centerOfElement(el);
    el.focus({ preventScroll: true });
    const desired = String(command.text ?? "");
    const readVal = () => String(el.isContentEditable ? el.textContent || "" : el.value || "");
    const prev = readVal();

    const applyValue = () => {
      setNativeInputValue(el, desired);
      el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, data: desired, inputType: "insertText" }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    };

    applyValue();
    let outcome = classifyFillOutcome(prev, readVal(), desired);
    if (outcome === "unchanged" || outcome === "appended") {
      el.click();
      el.focus({ preventScroll: true });
      applyValue();
      outcome = classifyFillOutcome(prev, readVal(), desired);
    }

    if (command.submit) {
      el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true }));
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
    if (el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    const coords = typeof resolved.x === "number" ? { x: resolved.x, y: resolved.y } : centerOfElement(el);
    const opts = { bubbles: true, cancelable: true, composed: true, clientX: coords.x, clientY: coords.y };
    el.dispatchEvent(new PointerEvent("pointerover", opts));
    el.dispatchEvent(new PointerEvent("pointerenter", { ...opts, bubbles: false }));
    el.dispatchEvent(new MouseEvent("mouseover", opts));
    el.dispatchEvent(new MouseEvent("mousemove", opts));
    return {
      ok: true,
      data: { x: Math.round(coords.x * 10) / 10, y: Math.round(coords.y * 10) / 10, matched_selector: resolved.selector },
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
      return { ok: false, error_code: "locator_not_found", error_message: "Requested <select> option not found" };
    }
    setNativeInputValue(el, picked.value);
    el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return { ok: true, data: { value: picked.value, label: picked.label || picked.textContent || "" } };
  }

  async function execPress(command) {
    showAgentIndicator(`Pressing ${command.key}`);
    const key = String(command.key || "");
    const active = document.activeElement || document.body;
    const init = { key, code: key, bubbles: true, cancelable: true, composed: true };
    active.dispatchEvent(new KeyboardEvent("keydown", init));
    active.dispatchEvent(new KeyboardEvent("keypress", init));
    active.dispatchEvent(new KeyboardEvent("keyup", init));
    return { ok: true, data: { key } };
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
      observer.observe(document.documentElement, { childList: true, subtree: true, characterData: true });
      const timer = setTimeout(() => finish(matchesNow()), budgetMs);
    });
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message.type !== "string") return false;
    if (message.type === "fabushi:ping") {
      sendResponse({ ok: true, version: "2.20.0" });
      return false;
    }
    if (message.type === "fabushi:hide_indicator") {
      hideAgentIndicator();
      sendResponse({ ok: true });
      return false;
    }
    if (message.type === "fabushi:exec" && message.command) {
      (async () => {
        const cmd = message.command;
        switch (cmd.op) {
          case "snapshot":
            return captureRedactedSnapshot();
          case "click":
            return execClick(cmd);
          case "type":
            return execType(cmd);
          case "hover":
            return execHover(cmd);
          case "select":
            return execSelect(cmd);
          case "press":
            return execPress(cmd);
          case "scroll":
            return execScroll(cmd);
          case "wait_for":
            return execWaitFor(cmd);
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

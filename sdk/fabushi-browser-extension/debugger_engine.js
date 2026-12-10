/**
 * Refcounted Per-Tab `chrome.debugger` Trusted Input & Background Capture Engine.
 *
 * Used automatically whenever optional `"debugger"` permission is granted, with
 * graceful fallback to content-script execution when not granted:
 * - Refcounted per-tab attach/detach lock (zero double-attach races, clean detach on refcount 0)
 * - True `isTrusted: true` CDP `Input.dispatchMouseEvent` (click/dblclick/right-click/hover/drag/wheel),
 *   `Input.dispatchKeyEvent`, and `Input.insertText`
 * - Non-disruptive background screenshot via `Page.captureScreenshot` with `1 / devicePixelRatio`
 *   CSS-pixel scaling and `captureBeyondViewport` for `full_page: true` (never steals tab focus!)
 * - Native JS dialog interception (`Page.javascriptDialogOpening`/`Closed`) + `Page.handleJavaScriptDialog`
 * - `Accessibility.getFullAXTree` across main frame and child frames (`allFrames: true`) with password redaction
 */

import { sanitizePresenceUrl, sanitizeShortText } from "./protocol.js";

const KEY_DEFINITIONS = {
  Enter: { key: "Enter", code: "Enter", keyCode: 13, text: "\r" },
  Tab: { key: "Tab", code: "Tab", keyCode: 9 },
  Backspace: { key: "Backspace", code: "Backspace", keyCode: 8 },
  Delete: { key: "Delete", code: "Delete", keyCode: 46 },
  Escape: { key: "Escape", code: "Escape", keyCode: 27 },
  Esc: { key: "Escape", code: "Escape", keyCode: 27 },
  Space: { key: " ", code: "Space", keyCode: 32, text: " " },
  " ": { key: " ", code: "Space", keyCode: 32, text: " " },
  ArrowUp: { key: "ArrowUp", code: "ArrowUp", keyCode: 38 },
  ArrowDown: { key: "ArrowDown", code: "ArrowDown", keyCode: 40 },
  ArrowLeft: { key: "ArrowLeft", code: "ArrowLeft", keyCode: 37 },
  ArrowRight: { key: "ArrowRight", code: "ArrowRight", keyCode: 39 },
  Home: { key: "Home", code: "Home", keyCode: 36 },
  End: { key: "End", code: "End", keyCode: 35 },
  PageUp: { key: "PageUp", code: "PageUp", keyCode: 33 },
  PageDown: { key: "PageDown", code: "PageDown", keyCode: 34 },
  Insert: { key: "Insert", code: "Insert", keyCode: 45 },
};

const MODIFIER_BITS = {
  alt: { bit: 1, key: "Alt", code: "AltLeft", keyCode: 18 },
  option: { bit: 1, key: "Alt", code: "AltLeft", keyCode: 18 },
  control: { bit: 2, key: "Control", code: "ControlLeft", keyCode: 17 },
  ctrl: { bit: 2, key: "Control", code: "ControlLeft", keyCode: 17 },
  meta: { bit: 4, key: "Meta", code: "MetaLeft", keyCode: 91 },
  cmd: { bit: 4, key: "Meta", code: "MetaLeft", keyCode: 91 },
  command: { bit: 4, key: "Meta", code: "MetaLeft", keyCode: 91 },
  shift: { bit: 8, key: "Shift", code: "ShiftLeft", keyCode: 16 },
};

const SENSITIVE_AX_NAME_RE =
  /(password|passcode|passwd|secret|token|otp|totp|2fa|mfa|verification.?code|cvv|cvc|card.?number|pin\b)/i;

const FORBIDDEN_CLIPBOARD_KEYS = new Set(["c", "v", "x"]);

function isMacPlatform() {
  try {
    const plat = globalThis.navigator?.platform || globalThis.navigator?.userAgent || "";
    return /mac/i.test(plat);
  } catch {
    return false;
  }
}

export function parseKeyChord(rawChord) {
  const parts = String(rawChord || "")
    .split("+")
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length === 0) {
    throw new Error("Key chord must be a non-empty string");
  }

  let modifiersBitmask = 0;
  const activeModifiers = [];
  const mainRaw = parts[parts.length - 1];

  for (let i = 0; i < parts.length - 1; i += 1) {
    let tok = parts[i].toLowerCase();
    if (tok === "controlormeta") {
      tok = isMacPlatform() ? "meta" : "control";
    }
    const mod = MODIFIER_BITS[tok];
    if (mod && (modifiersBitmask & mod.bit) === 0) {
      modifiersBitmask |= mod.bit;
      activeModifiers.push(mod);
    }
  }

  // Enforce zero OS clipboard access invariant on extension tabs
  const hasPrimaryAccel = (modifiersBitmask & (2 | 4)) !== 0;
  if (hasPrimaryAccel && FORBIDDEN_CLIPBOARD_KEYS.has(mainRaw.toLowerCase())) {
    throw new Error(
      `OS clipboard shortcut '${rawChord}' is blocked on Chrome extension tabs; use paste_rich instead`
    );
  }

  let keyDef = KEY_DEFINITIONS[mainRaw];
  if (!keyDef) {
    if (mainRaw.length === 1) {
      const ch = mainRaw;
      const upper = ch.toUpperCase();
      const code = /^[A-Z]$/.test(upper)
        ? `Key${upper}`
        : /^[0-9]$/.test(ch)
          ? `Digit${ch}`
          : undefined;
      keyDef = {
        key: ch,
        code,
        keyCode: upper.charCodeAt(0),
        text: (modifiersBitmask & (1 | 2 | 4)) === 0 ? ch : undefined,
      };
    } else if (/^F([1-9]|1[0-2])$/i.test(mainRaw)) {
      const num = Number.parseInt(mainRaw.slice(1), 10);
      const name = `F${num}`;
      keyDef = { key: name, code: name, keyCode: 111 + num };
    } else {
      keyDef = { key: mainRaw, code: mainRaw, keyCode: 0 };
    }
  }

  return { modifiersBitmask, activeModifiers, keyDef };
}

function collectFrameIdsFromTree(frameTree, out = []) {
  if (!frameTree || typeof frameTree !== "object") return out;
  if (frameTree.frame && typeof frameTree.frame.id === "string") {
    out.push({
      frameId: frameTree.frame.id,
      url: sanitizePresenceUrl(frameTree.frame.url || "") || "",
      isTop: out.length === 0,
    });
  }
  if (Array.isArray(frameTree.childFrames)) {
    for (const child of frameTree.childFrames) {
      collectFrameIdsFromTree(child, out);
    }
  }
  return out;
}

function summarizeAxNodes(rawNodes, frameId, maxNodes = 260) {
  if (!Array.isArray(rawNodes)) return [];
  const out = [];
  for (const node of rawNodes) {
    if (out.length >= maxNodes) break;
    if (!node || node.ignored) continue;
    const role = String(node.role?.value || "").toLowerCase();
    if (!role || role === "none" || role === "generic") continue;
    const name = sanitizeShortText(node.name?.value || "", 200);
    const props = Array.isArray(node.properties) ? node.properties : [];
    const isSensitive =
      role === "password" ||
      SENSITIVE_AX_NAME_RE.test(name) ||
      props.some((p) => p?.name === "protected" && Boolean(p?.value?.value));
    let value = undefined;
    if (!isSensitive && node.value?.value !== undefined && node.value?.value !== null) {
      value = sanitizeShortText(String(node.value.value), 160);
    }
    out.push({
      node_id: String(node.nodeId || ""),
      backend_node_id: typeof node.backendDOMNodeId === "number" ? node.backendDOMNodeId : undefined,
      frame_id: frameId,
      role,
      name,
      ...(value !== undefined ? { value } : {}),
      ...(isSensitive ? { is_password: true } : {}),
      ...(Array.isArray(node.childIds) && node.childIds.length > 0
        ? { child_ids: node.childIds.slice(0, 40).map(String) }
        : {}),
    });
  }
  return out;
}

export function createDebuggerEngine(chromeApi) {
  /** @type {Map<number, { refs: number, attached: boolean, attaching: Promise<void> | null, pageEnabled: boolean, axEnabled: boolean }>} */
  const leases = new Map();
  /** @type {Map<number, { dialog_type: string, message: string, url?: string, default_prompt?: string, opened_at_ms: number }>} */
  const activeDialogs = new Map();

  function getOrCreateLease(tabId) {
    let entry = leases.get(tabId);
    if (!entry) {
      entry = {
        refs: 0,
        attached: false,
        attaching: null,
        pageEnabled: false,
        axEnabled: false,
      };
      leases.set(tabId, entry);
    }
    return entry;
  }

  function handleDebuggerEvent(source, method, params) {
    const tabId = source?.tabId;
    if (typeof tabId !== "number") return;
    if (method === "Page.javascriptDialogOpening") {
      activeDialogs.set(tabId, {
        dialog_type: sanitizeShortText(params?.type || "alert", 64),
        message: sanitizeShortText(params?.message || "", 512),
        url: sanitizePresenceUrl(params?.url || "") || undefined,
        default_prompt:
          typeof params?.defaultPrompt === "string"
            ? sanitizeShortText(params.defaultPrompt, 256)
            : undefined,
        opened_at_ms: Date.now(),
      });
    } else if (method === "Page.javascriptDialogClosed") {
      activeDialogs.delete(tabId);
    }
  }

  function handleDebuggerDetach(source) {
    const tabId = source?.tabId;
    if (typeof tabId !== "number") return;
    const entry = leases.get(tabId);
    if (entry) {
      entry.attached = false;
      entry.attaching = null;
      entry.pageEnabled = false;
      entry.axEnabled = false;
      if (entry.refs <= 0) {
        leases.delete(tabId);
      }
    }
    activeDialogs.delete(tabId);
  }

  if (chromeApi?.debugger?.onEvent?.addListener) {
    chromeApi.debugger.onEvent.addListener(handleDebuggerEvent);
  }
  if (chromeApi?.debugger?.onDetach?.addListener) {
    chromeApi.debugger.onDetach.addListener(handleDebuggerDetach);
  }

  async function hasPermission() {
    if (!chromeApi?.debugger?.attach || !chromeApi?.debugger?.sendCommand) {
      return false;
    }
    if (!chromeApi?.permissions?.contains) {
      return true;
    }
    try {
      return Boolean(await chromeApi.permissions.contains({ permissions: ["debugger"] }));
    } catch {
      return false;
    }
  }

  async function requestPermission() {
    if (!chromeApi?.permissions?.request) {
      return hasPermission();
    }
    try {
      return Boolean(await chromeApi.permissions.request({ permissions: ["debugger"] }));
    } catch {
      return false;
    }
  }

  async function sendCdp(tabId, method, params = {}) {
    return chromeApi.debugger.sendCommand({ tabId }, method, params);
  }

  async function acquire(tabId) {
    const permitted = await hasPermission();
    if (!permitted) {
      const err = new Error("Optional 'debugger' permission is not granted");
      err.code = "permission_required";
      throw err;
    }
    const entry = getOrCreateLease(tabId);
    entry.refs += 1;

    try {
      if (!entry.attached) {
        if (!entry.attaching) {
          entry.attaching = (async () => {
            try {
              await chromeApi.debugger.attach({ tabId }, "1.3");
              entry.attached = true;
            } catch (err) {
              const msg = String(err?.message || err);
              if (/already attached/i.test(msg)) {
                // Verify whether our own extension owns the debugger session
                await sendCdp(tabId, "Page.enable", {});
                entry.attached = true;
                entry.pageEnabled = true;
              } else {
                throw err;
              }
            }
            if (!entry.pageEnabled) {
              await sendCdp(tabId, "Page.enable", {}).catch(() => {});
              entry.pageEnabled = true;
            }
          })().finally(() => {
            entry.attaching = null;
          });
        }
        await entry.attaching;
      } else if (!entry.pageEnabled) {
        await sendCdp(tabId, "Page.enable", {}).catch(() => {});
        entry.pageEnabled = true;
      }
      return { tabId };
    } catch (err) {
      entry.refs = Math.max(0, entry.refs - 1);
      if (entry.refs === 0 && !entry.attached) {
        leases.delete(tabId);
      }
      throw err;
    }
  }

  async function release(tabId, { force = false } = {}) {
    const entry = leases.get(tabId);
    if (!entry) return;
    entry.refs = force ? 0 : Math.max(0, entry.refs - 1);
    const keepForDialog = !force && activeDialogs.has(tabId);
    if (entry.refs === 0 && !keepForDialog) {
      const shouldDetach = entry.attached;
      entry.attached = false;
      entry.pageEnabled = false;
      entry.axEnabled = false;
      leases.delete(tabId);
      if (shouldDetach && chromeApi?.debugger?.detach) {
        await chromeApi.debugger.detach({ tabId }).catch(() => {});
      }
    }
  }

  async function withLease(tabId, fn) {
    await acquire(tabId);
    try {
      return await fn({ tabId });
    } finally {
      await release(tabId);
    }
  }

  function getActiveDialog(tabId) {
    const dlg = activeDialogs.get(tabId);
    if (!dlg) return null;
    return {
      dialog_type: dlg.dialog_type,
      message: dlg.message,
      ...(dlg.url ? { url: dlg.url } : {}),
    };
  }

  function getRefCount(tabId) {
    return leases.get(tabId)?.refs ?? 0;
  }

  function isAttached(tabId) {
    return Boolean(leases.get(tabId)?.attached);
  }

  async function handleDialog(tabId, { accept = true, promptText } = {}) {
    const existing = activeDialogs.get(tabId);
    return withLease(tabId, async () => {
      const params = { accept: Boolean(accept) };
      if (promptText !== undefined && promptText !== null) {
        params.promptText = String(promptText);
      }
      await sendCdp(tabId, "Page.handleJavaScriptDialog", params);
      activeDialogs.delete(tabId);
      return {
        handled: true,
        accept: Boolean(accept),
        dialog_type: existing?.dialog_type || "dialog",
      };
    });
  }

  async function captureBackgroundScreenshot(
    tabId,
    { fullPage = false, devicePixelRatio = 1 } = {}
  ) {
    return withLease(tabId, async () => {
      const metrics = (await sendCdp(tabId, "Page.getLayoutMetrics", {})) || {};
      const cssVisual = metrics.cssVisualViewport || metrics.visualViewport || {};
      const cssContent = metrics.cssContentSize || metrics.contentSize || {};
      const rawContent = metrics.contentSize || cssContent;

      let dpr = Number(devicePixelRatio || 0);
      if (!Number.isFinite(dpr) || dpr <= 0) {
        if (cssContent.width > 0 && rawContent.width > 0) {
          dpr = rawContent.width / cssContent.width;
        } else {
          dpr = 1;
        }
      }
      const cssScale = dpr > 1 ? Math.max(0.25, Math.min(1, 1 / dpr)) : 1;

      const shotParams = {
        format: "png",
        fromSurface: true,
      };

      let width = Math.max(1, Math.ceil(Number(cssVisual.clientWidth || 1280)));
      let height = Math.max(1, Math.ceil(Number(cssVisual.clientHeight || 800)));

      if (fullPage) {
        width = Math.min(8192, Math.max(1, Math.ceil(Number(cssContent.width || width))));
        height = Math.min(16384, Math.max(1, Math.ceil(Number(cssContent.height || height))));
        shotParams.captureBeyondViewport = true;
        shotParams.clip = { x: 0, y: 0, width, height, scale: cssScale };
      } else {
        shotParams.clip = {
          x: Math.max(0, Number(cssVisual.pageX || 0)),
          y: Math.max(0, Number(cssVisual.pageY || 0)),
          width,
          height,
          scale: cssScale,
        };
      }

      const res = (await sendCdp(tabId, "Page.captureScreenshot", shotParams)) || {};
      if (!res.data || typeof res.data !== "string") {
        throw new Error("CDP Page.captureScreenshot returned empty payload");
      }
      return {
        png_base64: res.data,
        full_page: Boolean(fullPage),
        width,
        height,
        css_pixel_scale: cssScale,
        background_capture: true,
      };
    });
  }

  async function dispatchClick(tabId, x, y, { button = "left", clickCount = 1 } = {}) {
    const cx = Number(x);
    const cy = Number(y);
    const btn = button === "right" ? "right" : button === "middle" ? "middle" : "left";
    const buttonsMask = btn === "right" ? 2 : btn === "middle" ? 4 : 1;
    const count = Math.max(1, Math.min(3, Number(clickCount) || 1));

    return withLease(tabId, async () => {
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseMoved",
        x: cx,
        y: cy,
        button: "none",
        buttons: 0,
      });
      for (let c = 1; c <= count; c += 1) {
        await sendCdp(tabId, "Input.dispatchMouseEvent", {
          type: "mousePressed",
          x: cx,
          y: cy,
          button: btn,
          buttons: buttonsMask,
          clickCount: c,
        });
        await sendCdp(tabId, "Input.dispatchMouseEvent", {
          type: "mouseReleased",
          x: cx,
          y: cy,
          button: btn,
          buttons: 0,
          clickCount: c,
        });
      }
      return { x: Math.round(cx * 10) / 10, y: Math.round(cy * 10) / 10, button: btn, click_count: count, trusted: true };
    });
  }

  async function dispatchHover(tabId, x, y) {
    const cx = Number(x);
    const cy = Number(y);
    return withLease(tabId, async () => {
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseMoved",
        x: cx,
        y: cy,
        button: "none",
        buttons: 0,
      });
      return { x: Math.round(cx * 10) / 10, y: Math.round(cy * 10) / 10, trusted: true };
    });
  }

  async function dispatchDrag(tabId, srcX, srcY, dstX, dstY, steps = 8) {
    const sx = Number(srcX);
    const sy = Number(srcY);
    const dx = Number(dstX);
    const dy = Number(dstY);
    const nSteps = Math.max(2, Math.min(20, Number(steps) || 8));

    return withLease(tabId, async () => {
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseMoved",
        x: sx,
        y: sy,
        button: "none",
        buttons: 0,
      });
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mousePressed",
        x: sx,
        y: sy,
        button: "left",
        buttons: 1,
        clickCount: 1,
      });
      for (let i = 1; i <= nSteps; i += 1) {
        const t = i / nSteps;
        await sendCdp(tabId, "Input.dispatchMouseEvent", {
          type: "mouseMoved",
          x: sx + (dx - sx) * t,
          y: sy + (dy - sy) * t,
          button: "left",
          buttons: 1,
        });
      }
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseReleased",
        x: dx,
        y: dy,
        button: "left",
        buttons: 0,
        clickCount: 1,
      });
      return {
        from: { x: Math.round(sx * 10) / 10, y: Math.round(sy * 10) / 10 },
        to: { x: Math.round(dx * 10) / 10, y: Math.round(dy * 10) / 10 },
        trusted: true,
      };
    });
  }

  async function dispatchWheel(tabId, x, y, deltaX, deltaY) {
    return withLease(tabId, async () => {
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: Number(x) || 100,
        y: Number(y) || 100,
        deltaX: Number(deltaX) || 0,
        deltaY: Number(deltaY) || 0,
      });
      return { delta_x: Number(deltaX) || 0, delta_y: Number(deltaY) || 0, trusted: true };
    });
  }

  async function dispatchInsertText(tabId, text) {
    return withLease(tabId, async () => {
      await sendCdp(tabId, "Input.insertText", { text: String(text ?? "") });
      return { inserted_length: String(text ?? "").length, trusted: true };
    });
  }

  async function dispatchKeyChord(tabId, rawChord) {
    const { modifiersBitmask, activeModifiers, keyDef } = parseKeyChord(rawChord);
    return withLease(tabId, async () => {
      const pressedMods = [];
      try {
        let runningMask = 0;
        for (const mod of activeModifiers) {
          runningMask |= mod.bit;
          await sendCdp(tabId, "Input.dispatchKeyEvent", {
            type: "rawKeyDown",
            key: mod.key,
            code: mod.code,
            windowsVirtualKeyCode: mod.keyCode,
            modifiers: runningMask,
          });
          pressedMods.push(mod);
        }
        await sendCdp(tabId, "Input.dispatchKeyEvent", {
          type: keyDef.text ? "keyDown" : "rawKeyDown",
          key: keyDef.key,
          code: keyDef.code,
          windowsVirtualKeyCode: keyDef.keyCode,
          text: keyDef.text,
          unmodifiedText: keyDef.text,
          modifiers: modifiersBitmask,
        });
        await sendCdp(tabId, "Input.dispatchKeyEvent", {
          type: "keyUp",
          key: keyDef.key,
          code: keyDef.code,
          windowsVirtualKeyCode: keyDef.keyCode,
          modifiers: modifiersBitmask,
        });
      } finally {
        for (let i = pressedMods.length - 1; i >= 0; i -= 1) {
          const mod = pressedMods[i];
          await sendCdp(tabId, "Input.dispatchKeyEvent", {
            type: "keyUp",
            key: mod.key,
            code: mod.code,
            windowsVirtualKeyCode: mod.keyCode,
            modifiers: 0,
          }).catch(() => {});
        }
      }
      return { key: keyDef.key, chord: String(rawChord), trusted: true };
    });
  }

  async function captureFullAXTree(tabId, { allFrames = false } = {}) {
    return withLease(tabId, async () => {
      const entry = leases.get(tabId);
      if (entry && !entry.axEnabled) {
        await sendCdp(tabId, "Accessibility.enable", {}).catch(() => {});
        entry.axEnabled = true;
      }
      const treeRes = await sendCdp(tabId, "Page.getFrameTree", {}).catch(() => null);
      const frames = collectFrameIdsFromTree(treeRes?.frameTree);
      const rootFrameId = frames[0]?.frameId || "main";
      const targetFrames = allFrames ? frames.slice(0, 12) : frames.slice(0, 1);
      if (targetFrames.length === 0) {
        targetFrames.push({ frameId: rootFrameId, url: "", isTop: true });
      }

      const axNodes = [];
      for (const fr of targetFrames) {
        if (axNodes.length >= 300) break;
        const params = fr.isTop ? {} : { frameId: fr.frameId };
        const axRes = await sendCdp(tabId, "Accessibility.getFullAXTree", params).catch(() => null);
        if (axRes?.nodes) {
          axNodes.push(...summarizeAxNodes(axRes.nodes, fr.frameId, 300 - axNodes.length));
        }
      }
      return {
        ax_nodes: axNodes,
        frame_count: Math.max(1, targetFrames.length),
        frames: targetFrames.map((f) => ({ frame_id: f.frameId, url: f.url, is_top: f.isTop })),
      };
    });
  }

  async function detachAll() {
    const tabIds = Array.from(leases.keys());
    activeDialogs.clear();
    for (const tabId of tabIds) {
      await release(tabId, { force: true });
    }
  }

  function handleTabRemoved(tabId) {
    leases.delete(tabId);
    activeDialogs.delete(tabId);
  }

  return {
    hasPermission,
    requestPermission,
    acquire,
    release,
    withLease,
    getActiveDialog,
    getRefCount,
    isAttached,
    handleDialog,
    captureBackgroundScreenshot,
    dispatchClick,
    dispatchHover,
    dispatchDrag,
    dispatchWheel,
    dispatchInsertText,
    dispatchKeyChord,
    captureFullAXTree,
    detachAll,
    handleTabRemoved,
    _handleDebuggerEvent: handleDebuggerEvent,
    _handleDebuggerDetach: handleDebuggerDetach,
  };
}

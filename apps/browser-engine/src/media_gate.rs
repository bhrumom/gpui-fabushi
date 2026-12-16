//! Camera / microphone gate matching official `packages/gui-plugins/src/browser/media-gate.ts`
//! plus passive audio-playback detection (HTMLMediaElement & Web Audio API) for tab hibernation
//! protection without hijacking speaker output via `CefAudioHandler`.
//!
//! Blink reads the capabilities of every microphone before it asks the browser for permission
//! (`UserMediaProcessor::SetupAudioInput`), and on macOS reading them opens the device, so the
//! system would ask whether OpenCode may use it before the site's bar appears. The page's
//! `getUserMedia` therefore asks the pane first through a hidden CDP binding and reaches Blink
//! only after the user's Allow. The engine then lets the same origin's following CEF media
//! request through without a second bar (`TabPrompts::take_media_gate_allow`).
//!
//! Like the passkey gate, every CDP message produced inside a `DevToolsMessageObserver` callback
//! is returned for the ledger's outbox, never sent re-entrantly.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::wire::PermissionKind;

/// Internal CDP message IDs for gate answers (swallowed by the passkey-range reply check in
/// `cdp_ledger.rs`, below `frame_authority::INTERNAL_ID_BASE`).
const MEDIA_GATE_ID_BASE: i32 = 1_550_000_000;

/// The page-side wrapper (`media-gate.ts:31-66`) plus passive audio playback tracking.
/// `binding` is taken from the page and deleted before any page script runs; `answer` is the
/// function the engine releases held `getUserMedia` calls through.
pub fn media_gate_script(binding: &str, answer: &str) -> String {
    let binding_json = serde_json::to_string(binding).unwrap_or_else(|_| "\"_b\"".to_owned());
    let answer_json = serde_json::to_string(answer).unwrap_or_else(|_| "\"_a\"".to_owned());
    format!(
        r#"(() => {{
  const guardSym = Symbol.for({answer_json})
  if (globalThis[guardSym]) return
  try {{ Object.defineProperty(globalThis, guardSym, {{ value: 1 }}) }} catch (_) {{}}
  const reflectConstruct = Reflect.construct
  const WeakRefCtor = typeof WeakRef === "function" ? WeakRef : null
  const WeakSetCtor = typeof WeakSet === "function" ? WeakSet : null
  const WeakMapCtor = typeof WeakMap === "function" ? WeakMap : null
  const MediaCtor = typeof HTMLMediaElement === "function" ? HTMLMediaElement : null
  const nowFn = Date.now
  const setTimer = typeof globalThis.setTimeout === "function" ? globalThis.setTimeout.bind(globalThis) : null
  const clearTimer = typeof globalThis.clearTimeout === "function" ? globalThis.clearTimeout.bind(globalThis) : null
  let gate = typeof globalThis[{binding_json}] === "function" ? globalThis[{binding_json}] : null
  if (gate) {{
    try {{ delete globalThis[{binding_json}] }} catch (_) {{}}
  }}
  const pendingCalls = []
  const flushPending = (fn) => {{
    while (pendingCalls.length > 0) {{
      const msg = pendingCalls.shift()
      try {{ fn(msg) }} catch (_) {{}}
    }}
  }}
  const takeGate = () => {{
    if (typeof gate === "function") return gate
    const late = globalThis[{binding_json}]
    if (typeof late === "function") {{
      gate = late
      try {{ delete globalThis[{binding_json}] }} catch (_) {{}}
      return gate
    }}
    return null
  }}
  let flushTimerLate = null
  let flushAttempts = 0
  const scheduleLateFlush = () => {{
    if (flushTimerLate !== null || !setTimer) return
    flushTimerLate = setTimer(() => {{
      flushTimerLate = null
      const fn = takeGate()
      if (fn) {{
        flushAttempts = 0
        flushPending(fn)
      }} else if (pendingCalls.length > 0 && flushAttempts < 25) {{
        flushAttempts++
        scheduleLateFlush()
      }}
    }}, 80)
  }}
  const sendGate = (payload) => {{
    const fn = takeGate()
    if (fn) {{
      flushPending(fn)
      try {{ fn(payload) }} catch (_) {{}}
      return true
    }}
    if (pendingCalls.length >= 32) pendingCalls.shift()
    pendingCalls.push(payload)
    scheduleLateFlush()
    return false
  }}
  const proto = globalThis.MediaDevices && MediaDevices.prototype
  if (proto && !Object.getOwnPropertyDescriptor(globalThis, {answer_json})) {{
    const original = proto.getUserMedia
    const waiting = new Map()
    let next = 0
    Object.defineProperty(globalThis, {answer_json}, {{
      value: (id, allowed) => {{
        const resolve = waiting.get(id)
        waiting.delete(id)
        if (resolve) resolve(allowed === true)
      }},
    }})
    const getUserMedia = function getUserMedia(constraints) {{
      const audio = !!(constraints && constraints.audio)
      const video = !!(constraints && constraints.video)
      if (!audio && !video) return original.call(this, constraints)
      return new Promise((resolve) => {{
        const id = ++next
        waiting.set(id, resolve)
        sendGate(JSON.stringify({{ id, audio, video }}))
      }}).then((allowed) =>
        allowed ? original.call(this, constraints) : Promise.reject(new DOMException("Permission denied", "NotAllowedError")),
      )
    }}
    Object.defineProperty(proto, "getUserMedia", {{ value: getUserMedia, writable: true, configurable: true, enumerable: true }})
    for (const name of ["getUserMedia", "webkitGetUserMedia"]) {{
      if (typeof Navigator.prototype[name] !== "function") continue
      const legacy = function (constraints, success, failure) {{
        navigator.mediaDevices.getUserMedia(constraints).then(success, failure)
      }}
      Object.defineProperty(Navigator.prototype, name, {{ value: legacy, writable: true, configurable: true, enumerable: true }})
    }}
  }}
  // Passive audio-playback monitor: WeakRef-backed, zero polling, 250 ms coalescing throttle.
  const mediaRefs = new Set()
  const trackedEls = WeakSetCtor ? new WeakSetCtor() : new Set()
  const audioCtxRefs = new Set()
  let lastEmitted = false
  let desiredPlayback = false
  let lastEmitMs = 0
  let flushTimer = null
  const emitNow = (active) => {{
    if (flushTimer !== null && clearTimer) {{
      clearTimer(flushTimer)
      flushTimer = null
    }}
    if (active === lastEmitted) return
    lastEmitted = active
    lastEmitMs = nowFn()
    sendGate(active ? '{{"playback":true}}' : '{{"playback":false}}')
  }}
  const scheduleEmit = (active) => {{
    desiredPlayback = active
    if (desiredPlayback === lastEmitted) {{
      if (flushTimer !== null && clearTimer) {{
        clearTimer(flushTimer)
        flushTimer = null
      }}
      return
    }}
    const elapsed = nowFn() - lastEmitMs
    if (!setTimer || elapsed >= 250) {{
      emitNow(desiredPlayback)
      return
    }}
    if (flushTimer === null) {{
      flushTimer = setTimer(() => {{
        flushTimer = null
        emitNow(desiredPlayback)
      }}, 250 - elapsed)
    }}
  }}
  const isAudibleMedia = (el) => {{
    try {{
      return !!el && !el.paused && !el.ended && !el.muted && el.volume > 0
    }} catch (_) {{
      return false
    }}
  }}
  const ctxState = (ctx) => {{
    try {{
      return ctx ? ctx.state : ""
    }} catch (_) {{
      return ""
    }}
  }}
  const recompute = () => {{
    let active = false
    for (const ref of mediaRefs) {{
      const el = WeakRefCtor ? ref.deref() : ref
      if (!el) {{
        mediaRefs.delete(ref)
        continue
      }}
      if (isAudibleMedia(el)) active = true
    }}
    if (!active && audioCtxRefs.size > 0) {{
      for (const ref of audioCtxRefs) {{
        const ctx = WeakRefCtor ? ref.deref() : ref
        if (!ctx) {{
          audioCtxRefs.delete(ref)
          continue
        }}
        const st = ctxState(ctx)
        if (st === "closed") {{
          audioCtxRefs.delete(ref)
        }} else if (st === "running") {{
          active = true
        }}
      }}
    }}
    scheduleEmit(active)
  }}
  const trackEl = (el) => {{
    if (!el || typeof el !== "object") return
    try {{
      if (!trackedEls.has(el)) {{
        trackedEls.add(el)
        mediaRefs.add(WeakRefCtor ? new WeakRefCtor(el) : el)
        const onElEv = (e) => {{
          if (e && (e.type === "play" || e.type === "playing")) {{
            if (WeakRefCtor) {{
              let present = false
              for (const r of mediaRefs) {{
                if (r.deref() === el) {{ present = true; break }}
              }}
              if (!present) mediaRefs.add(new WeakRefCtor(el))
            }} else {{
              mediaRefs.add(el)
            }}
          }}
          recompute()
        }}
        for (const ev of ["play", "playing", "pause", "ended", "emptied", "volumechange"]) {{
          try {{
            el.addEventListener(ev, onElEv, {{ passive: true }})
          }} catch (_) {{}}
        }}
      }}
    }} catch (_) {{}}
    recompute()
  }}
  // Track shadow roots created via `Element.prototype.attachShadow` so Angular/Lit/Gemini
  // Web Components (open or closed) never hide `<video>` elements from unsupported-codec detection.
  const shadowRootMap = WeakMapCtor ? new WeakMapCtor() : null
  const observedRoots = WeakSetCtor ? new WeakSetCtor() : new Set()
  let onShadowAttached = null
  if (typeof Element === "function" && Element.prototype && typeof Element.prototype.attachShadow === "function") {{
    try {{
      const origAttachShadow = Element.prototype.attachShadow
      Object.defineProperty(Element.prototype, "attachShadow", {{
        value: function attachShadow(init) {{
          const root = origAttachShadow.call(this, init)
          try {{
            if (root && (!this || this.getAttribute?.("data-fabushi-video-overlay") !== "1")) {{
              if (shadowRootMap) shadowRootMap.set(this, root)
              if (onShadowAttached) onShadowAttached(root)
            }}
          }} catch (_) {{}}
          return root
        }},
        writable: true,
        configurable: true,
      }})
    }} catch (_) {{}}
  }}
  // Unsupported proprietary H.264/MP4 video fallback (only activates when Chromium lacks H.264).
  let supportsH264 = true
  try {{
    const probe = typeof document !== "undefined" && document ? document.createElement("video") : null
    if (probe && typeof probe.canPlayType === "function") {{
      supportsH264 = !!(
        probe.canPlayType('video/mp4; codecs="avc1.42E01E"') ||
        probe.canPlayType('video/mp4; codecs="avc1.4D401E"') ||
        probe.canPlayType('video/mp4; codecs="avc1.64001E"')
      )
    }}
  }} catch (_) {{}}
  let onVideoPlayFailed = null
  if (!supportsH264 && typeof document !== "undefined" && document) {{
    const isZh = /^zh/i.test((globalThis.navigator && globalThis.navigator.language) || "")
    const overlays = new Map()
    const dismissedVideos = WeakSetCtor ? new WeakSetCtor() : new Set()
    const inspectedVideos = WeakSetCtor ? new WeakSetCtor() : new Set()
    const reportedSrcs = new Set()
    let reposRaf = null
    let layoutListenersAttached = false
    let scanTimer = null
    let mseFallbackTimer = null
    let lastMseMime = ""

    const getShadowOf = (el) => {{
      if (!el) return null
      try {{
        if (el.shadowRoot) return el.shadowRoot
        if (shadowRootMap) return shadowRootMap.get(el) || null
      }} catch (_) {{}}
      return null
    }}

    const isNonEmptyText = (s) => {{
      return String(s || "").replace(/[\u200B\uFEFF\u00A0\s]+/g, "").length > 0
    }}

    const isEditableControl = (el) => {{
      if (!el || el.nodeType !== 1) return false
      const tag = String(el.tagName || "").toUpperCase()
      if (tag === "TEXTAREA") return !el.disabled && !el.readOnly
      if (tag === "INPUT") {{
        if (el.disabled || el.readOnly) return false
        const tp = String(el.getAttribute("type") || el.type || "text").toLowerCase()
        return !["hidden", "checkbox", "radio", "submit", "button", "reset", "file", "image", "range", "color"].includes(tp)
      }}
      if (el.isContentEditable) return true
      const role = String(el.getAttribute && el.getAttribute("role") || "").toLowerCase()
      return role === "textbox" && el.getAttribute("contenteditable") !== "false"
    }}

    const hasDirtyValue = (el) => {{
      if (!isEditableControl(el)) return false
      try {{
        const tag = String(el.tagName || "").toUpperCase()
        if (tag === "INPUT" || tag === "TEXTAREA") {{
          const val = String(el.value || "")
          const def = String(el.defaultValue || "")
          return isNonEmptyText(val) && val !== def
        }}
        return isNonEmptyText(el.innerText != null ? el.innerText : el.textContent)
      }} catch (_) {{
        return false
      }}
    }}

    const detectDirtyEditable = () => {{
      try {{
        let ae = document.activeElement
        let guard = 0
        while (ae && guard < 12) {{
          guard++
          if (hasDirtyValue(ae)) return true
          const sr = getShadowOf(ae)
          if (sr && sr.activeElement && sr.activeElement !== ae) {{
            ae = sr.activeElement
            continue
          }}
          if (ae.tagName === "IFRAME") {{
            try {{
              const inner = ae.contentDocument && ae.contentDocument.activeElement
              if (inner && inner !== ae) {{ ae = inner; continue }}
            }} catch (_) {{}}
          }}
          break
        }}
        const sel = 'input:not([type="hidden"]):not([type="checkbox"]):not([type="radio"]):not([type="submit"]):not([type="button"]):not([type="reset"]):not([type="file"]), textarea, [contenteditable]:not([contenteditable="false"])'
        const queue = [document]
        let visited = 0
        while (queue.length > 0 && visited < 48) {{
          visited++
          const root = queue.shift()
          if (!root || !root.querySelectorAll) continue
          const inputs = root.querySelectorAll(sel)
          for (let i = 0; i < inputs.length && i < 64; i++) {{
            if (hasDirtyValue(inputs[i])) return true
          }}
          const all = root.querySelectorAll("*")
          const cap = Math.min(all.length, 600)
          for (let i = 0; i < cap; i++) {{
            const n = all[i]
            if (n.getAttribute && n.getAttribute("data-fabushi-video-overlay") === "1") continue
            const sr = getShadowOf(n)
            if (sr) queue.push(sr)
            if (n.tagName === "IFRAME") {{
              try {{
                if (n.contentDocument) queue.push(n.contentDocument)
              }} catch (_) {{}}
            }}
          }}
        }}
      }} catch (_) {{}}
      return false
    }}

    const extractVideoMeta = (video) => {{
      let src = ""
      let mime = ""
      try {{
        src = String(video.currentSrc || video.src || video.getAttribute("src") || "").trim()
        const sources = video.querySelectorAll ? video.querySelectorAll("source") : []
        for (let i = 0; i < sources.length; i++) {{
          const s = sources[i]
          const sSrc = String(s.src || s.getAttribute("src") || "").trim()
          const sType = String(s.type || s.getAttribute("type") || "").trim()
          if (!src && sSrc) src = sSrc
          if (!mime && sType) mime = sType
        }}
      }} catch (_) {{}}
      let filename = "video.mp4"
      try {{
        if (src && /^https?:/i.test(src)) {{
          const u = new URL(src, globalThis.location && globalThis.location.href)
          const seg = decodeURIComponent((u.pathname || "").split("/").pop() || "").trim()
          if (/\.(mp4|m4v|mov|webm)$/i.test(seg)) {{
            filename = seg.slice(0, 96)
          }}
        }}
        if (filename === "video.mp4" && document.title) {{
          const safeTitle = String(document.title)
            .replace(/[<>:"/\\|?*\x00-\x1f]/g, "_")
            .replace(/\s+/g, " ")
            .trim()
            .slice(0, 48)
          if (safeTitle) filename = safeTitle + ".mp4"
        }}
      }} catch (_) {{}}
      if (!mime) mime = "video/mp4"
      const page_url = String((globalThis.location && globalThis.location.href) || "").slice(0, 2048)
      return {{ src: src.slice(0, 4096), filename, mime, page_url, has_dirty_editable: detectDirtyEditable() }}
    }}

    const isLikelyUnsupportedSrc = (meta) => {{
      const m = (meta.mime || "").toLowerCase()
      const s = (meta.src || "").toLowerCase()
      return (
        m.includes("mp4") ||
        m.includes("avc1") ||
        m.includes("h264") ||
        m.includes("hvc1") ||
        m.includes("hev1") ||
        m.includes("hevc") ||
        m.includes("quicktime") ||
        m.includes("m4v") ||
        m.includes("mp4a") ||
        /^blob:/i.test(s) ||
        /\.(mp4|m4v|mov)([?#]|$)|video%2fmp4|video\/mp4/.test(s) ||
        /contribution\.usercontent\.google\.com|googleusercontent\.com|googlevideo\.com/.test(s)
      )
    }}

    const removeOverlay = (video) => {{
      const entry = overlays.get(video)
      if (!entry) return
      overlays.delete(video)
      try {{
        if (entry.ro) entry.ro.disconnect()
      }} catch (_) {{}}
      try {{
        if (entry.host && entry.host.parentNode) entry.host.parentNode.removeChild(entry.host)
      }} catch (_) {{}}
      if (overlays.size === 0 && layoutListenersAttached) {{
        layoutListenersAttached = false
        try {{
          globalThis.removeEventListener("scroll", scheduleReposition, true)
          globalThis.removeEventListener("resize", scheduleReposition)
        }} catch (_) {{}}
      }}
    }}

    const repositionAll = () => {{
      reposRaf = null
      for (const [video, entry] of overlays.entries()) {{
        try {{
          if (!video.isConnected || (video.videoWidth > 0 && video.readyState >= 2)) {{
            removeOverlay(video)
            continue
          }}
          const rect = video.getBoundingClientRect()
          const vw = globalThis.innerWidth || 0
          const vh = globalThis.innerHeight || 0
          const visible =
            rect.width >= 90 &&
            rect.height >= 54 &&
            rect.bottom > 0 &&
            rect.right > 0 &&
            rect.top < vh &&
            rect.left < vw
          if (!visible) {{
            entry.host.style.display = "none"
            continue
          }}
          entry.host.style.display = "flex"
          entry.host.style.left = Math.max(0, Math.round(rect.left)) + "px"
          entry.host.style.top = Math.max(0, Math.round(rect.top)) + "px"
          entry.host.style.width = Math.round(rect.width) + "px"
          entry.host.style.height = Math.round(rect.height) + "px"
        }} catch (_) {{
          removeOverlay(video)
        }}
      }}
    }}

    const scheduleReposition = () => {{
      if (reposRaf !== null) return
      if (typeof globalThis.requestAnimationFrame === "function") {{
        reposRaf = globalThis.requestAnimationFrame(repositionAll)
      }} else if (setTimer) {{
        reposRaf = setTimer(repositionAll, 32)
      }}
    }}

    const triggerVideoAction = (meta, mode, btn) => {{
      const src = meta && meta.src ? meta.src : ""
      if (!src) return
      const prevText = btn ? btn.textContent : ""
      if (btn) {{
        btn.textContent = isZh
          ? (mode === "play" ? "正在准备播放…" : "正在下载…")
          : (mode === "play" ? "Opening…" : "Downloading…")
        btn.disabled = true
        if (setTimer) {{
          setTimer(() => {{
            try {{
              btn.textContent = prevText
              btn.disabled = false
            }} catch (_) {{}}
          }}, 2400)
        }}
      }}
      if (/^https?:/i.test(src)) {{
        sendGate(JSON.stringify({{
          video_action: mode,
          src,
          filename: meta.filename || "video.mp4",
          hint_only: false,
        }}))
      }} else if (/^(blob|data):/i.test(src)) {{
        sendGate(JSON.stringify({{
          video_action: mode,
          src,
          filename: meta.filename || "video.mp4",
          hint_only: true,
        }}))
        const fireBlobClick = () => {{
          try {{
            const a = document.createElement("a")
            a.href = src
            a.download = meta.filename || "video.mp4"
            a.rel = "noopener"
            a.style.display = "none"
            ;(document.body || document.documentElement).appendChild(a)
            a.click()
            if (setTimer) setTimer(() => {{ try {{ a.remove() }} catch (_) {{}} }}, 120)
          }} catch (_) {{}}
        }}
        if (setTimer) {{
          setTimer(fireBlobClick, 50)
        }} else {{
          fireBlobClick()
        }}
      }}
    }}

    const attachOverlay = (video, meta) => {{
      if (!video || !video.isConnected || dismissedVideos.has(video)) return
      const existing = overlays.get(video)
      if (existing) {{
        existing.meta = meta
        scheduleReposition()
        return
      }}
      const host = document.createElement("div")
      host.setAttribute("data-fabushi-video-overlay", "1")
      host.style.cssText =
        "position:fixed;z-index:2147483640;pointer-events:none;display:flex;align-items:flex-end;justify-content:center;padding:10px;box-sizing:border-box;"
      const shadow = host.attachShadow({{ mode: "closed" }})
      const style = document.createElement("style")
      style.textContent =
        ".bar{{pointer-events:auto;display:flex;flex-wrap:wrap;align-items:center;gap:6px;max-width:100%;padding:7px 10px;border-radius:10px;background:rgba(15,17,23,0.92);border:1px solid rgba(255,255,255,0.16);box-shadow:0 8px 24px rgba(0,0,0,0.42);font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;font-size:12px;color:#f3f4f6;backdrop-filter:blur(10px);}}" +
        ".msg{{opacity:0.86;margin-right:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:220px;}}" +
        "button{{appearance:none;border:none;border-radius:7px;padding:5px 10px;font-size:12px;font-weight:600;cursor:pointer;line-height:1.2;transition:opacity .12s;}}" +
        "button:hover{{opacity:0.9;}}button:disabled{{opacity:0.6;cursor:default;}}" +
        ".play{{background:#3b82f6;color:#fff;}}.dl{{background:rgba(255,255,255,0.14);color:#f3f4f6;}}" +
        ".close{{background:transparent;color:rgba(255,255,255,0.65);padding:3px 6px;font-weight:500;}}"
      const bar = document.createElement("div")
      bar.className = "bar"
      const msg = document.createElement("span")
      msg.className = "msg"
      msg.textContent = isZh ? "当前引擎不支持 MP4 在线播放" : "MP4 playback unavailable inline"
      bar.appendChild(msg)
      if (meta.src && /^(https?|blob|data):/i.test(meta.src)) {{
        const playBtn = document.createElement("button")
        playBtn.type = "button"
        playBtn.className = "play"
        playBtn.textContent = isZh ? "▶ 播放视频" : "▶ Play"
        playBtn.addEventListener("click", (e) => {{
          e.preventDefault()
          e.stopPropagation()
          triggerVideoAction(entry.meta, "play", playBtn)
        }})
        const dlBtn = document.createElement("button")
        dlBtn.type = "button"
        dlBtn.className = "dl"
        dlBtn.textContent = isZh ? "⬇ 下载" : "⬇ Download"
        dlBtn.addEventListener("click", (e) => {{
          e.preventDefault()
          e.stopPropagation()
          triggerVideoAction(entry.meta, "download", dlBtn)
        }})
        bar.appendChild(playBtn)
        bar.appendChild(dlBtn)
      }}
      const closeBtn = document.createElement("button")
      closeBtn.type = "button"
      closeBtn.className = "close"
      closeBtn.textContent = "×"
      closeBtn.addEventListener("click", (e) => {{
        e.preventDefault()
        e.stopPropagation()
        dismissedVideos.add(video)
        removeOverlay(video)
      }})
      bar.appendChild(closeBtn)
      shadow.appendChild(style)
      shadow.appendChild(bar)
      const root = document.documentElement || document.body
      if (!root) return
      root.appendChild(host)
      let ro = null
      if (typeof globalThis.ResizeObserver === "function") {{
        try {{
          ro = new globalThis.ResizeObserver(scheduleReposition)
          ro.observe(video)
        }} catch (_) {{}}
      }}
      const entry = {{ host, ro, meta }}
      overlays.set(video, entry)
      if (!layoutListenersAttached) {{
        layoutListenersAttached = true
        try {{
          globalThis.addEventListener("scroll", scheduleReposition, {{ capture: true, passive: true }})
          globalThis.addEventListener("resize", scheduleReposition, {{ passive: true }})
        }} catch (_) {{}}
      }}
      scheduleReposition()
    }}

    const emitUnsupportedMeta = (meta) => {{
      const key = meta.src || meta.page_url
      if (key && !reportedSrcs.has(key)) {{
        reportedSrcs.add(key)
        sendGate(JSON.stringify({{ unsupported_video: meta }}))
      }}
    }}

    const isHiddenBlobUploadProbe = (video, meta) => {{
      if (!meta || !/^blob:/i.test(meta.src || "")) return false
      try {{
        const rect = video.getBoundingClientRect ? video.getBoundingClientRect() : null
        if (!rect || rect.width < 90 || rect.height < 54) return true
        if (typeof globalThis.getComputedStyle === "function") {{
          const cs = globalThis.getComputedStyle(video)
          if (cs && (cs.display === "none" || cs.visibility === "hidden" || cs.opacity === "0")) {{
            return true
          }}
        }}
      }} catch (_) {{}}
      return false
    }}

    const markUnsupportedVideo = (video, forced) => {{
      if (!video || video.tagName !== "VIDEO" || !video.isConnected) return
      if (video.videoWidth > 0 && video.readyState >= 2) {{
        removeOverlay(video)
        return
      }}
      const meta = extractVideoMeta(video)
      if (!forced && isHiddenBlobUploadProbe(video, meta)) return
      const errCode = video.error ? video.error.code : 0
      const unsupported =
        forced ||
        errCode === 4 ||
        errCode === 3 ||
        (video.networkState === 3 && !!meta.src) ||
        (video.readyState === 0 && video.videoWidth === 0 && !!meta.src && isLikelyUnsupportedSrc(meta) && video.preload !== "none")
      if (!unsupported) return
      emitUnsupportedMeta(meta)
      attachOverlay(video, meta)
    }}

    onVideoPlayFailed = (video) => {{
      markUnsupportedVideo(video, true)
    }}

    const observeNodeTree = (root) => {{
      if (!root || observedRoots.has(root) || typeof globalThis.MutationObserver !== "function") return
      observedRoots.add(root)
      try {{
        const mo = new globalThis.MutationObserver((muts) => {{
          for (let i = 0; i < muts.length; i++) {{
            const m = muts[i]
            if (m.type === "attributes" && (m.target.tagName === "VIDEO" || m.target.tagName === "SOURCE")) {{
              scheduleScan(250)
              return
            }}
            if (m.addedNodes && m.addedNodes.length > 0) {{
              for (let j = 0; j < m.addedNodes.length; j++) {{
                const n = m.addedNodes[j]
                if (n && n.nodeType === 1 && n.getAttribute && n.getAttribute("data-fabushi-video-overlay") === "1") continue
                if (n && n.nodeType === 1) {{
                  scheduleScan(350)
                  return
                }}
              }}
            }}
          }}
        }})
        mo.observe(root, {{ childList: true, subtree: true, attributes: true, attributeFilter: ["src"] }})
      }} catch (_) {{}}
    }}

    onShadowAttached = (shadowRoot) => {{
      observeNodeTree(shadowRoot)
      scheduleScan(300)
    }}

    const collectVideos = (root, out, depth) => {{
      if (!root || depth > 10 || out.length >= 32) return
      try {{
        if (root.querySelectorAll) {{
          const vids = root.querySelectorAll("video")
          for (let i = 0; i < vids.length && out.length < 32; i++) out.push(vids[i])
          const all = root.querySelectorAll("*")
          for (let i = 0; i < all.length && out.length < 32; i++) {{
            const el = all[i]
            if (el.getAttribute && el.getAttribute("data-fabushi-video-overlay") === "1") continue
            const sr = getShadowOf(el)
            if (sr) {{
              observeNodeTree(sr)
              collectVideos(sr, out, depth + 1)
            }}
            if (el.tagName === "IFRAME") {{
              try {{
                if (el.contentDocument) {{
                  if (el.contentDocument.documentElement) observeNodeTree(el.contentDocument.documentElement)
                  collectVideos(el.contentDocument, out, depth + 1)
                }}
              }} catch (_) {{}}
            }}
          }}
        }}
      }} catch (_) {{}}
    }}

    const inspectVideo = (video) => {{
      if (!video || video.tagName !== "VIDEO" || !video.isConnected) return
      if (video.videoWidth > 0 && video.readyState >= 2) {{
        removeOverlay(video)
        return
      }}
      if (!inspectedVideos.has(video)) {{
        inspectedVideos.add(video)
        try {{
          video.addEventListener("error", () => markUnsupportedVideo(video, false), {{ passive: true }})
          video.addEventListener("stalled", () => {{
            if (setTimer) {{
              setTimer(() => {{
                if (video.isConnected && video.videoWidth === 0 && video.readyState === 0) {{
                  const meta = extractVideoMeta(video)
                  if (meta.src && isLikelyUnsupportedSrc(meta)) markUnsupportedVideo(video, true)
                }}
              }}, 1500)
            }}
          }}, {{ passive: true }})
          video.addEventListener("loadedmetadata", () => {{
            if (video.videoWidth === 0 && video.readyState <= 1) {{
              const meta = extractVideoMeta(video)
              if (meta.src && isLikelyUnsupportedSrc(meta)) markUnsupportedVideo(video, false)
            }}
          }}, {{ passive: true }})
          video.addEventListener("loadeddata", () => {{
            if (video.videoWidth > 0) removeOverlay(video)
          }}, {{ passive: true }})
          video.addEventListener("playing", () => {{
            if (video.videoWidth > 0) removeOverlay(video)
          }}, {{ passive: true }})
        }} catch (_) {{}}
      }}
      markUnsupportedVideo(video, false)
      if (setTimer) {{
        setTimer(() => {{
          try {{
            if (!video.isConnected) return
            if (video.videoWidth > 0 && video.readyState >= 2) {{
              removeOverlay(video)
              return
            }}
            const meta = extractVideoMeta(video)
            if (meta.src && video.readyState === 0 && video.videoWidth === 0 && (video.preload !== "none" || video.networkState === 3)) {{
              markUnsupportedVideo(video, true)
            }}
          }} catch (_) {{}}
        }}, 1500)
      }}
    }}

    const scanVideos = () => {{
      scanTimer = null
      const vids = []
      collectVideos(document, vids, 0)
      for (let i = 0; i < vids.length; i++) inspectVideo(vids[i])
    }}

    const scheduleScan = (delayMs) => {{
      if (!setTimer) return
      if (scanTimer !== null && clearTimer) clearTimer(scanTimer)
      scanTimer = setTimer(scanVideos, delayMs)
    }}

    // Hook `MediaSource.isTypeSupported` so MSE players that abort on H.264/AAC probe failure
    // before setting `<video src>` still trigger UnsupportedVideo detection.
    if (typeof globalThis.MediaSource === "function" && typeof globalThis.MediaSource.isTypeSupported === "function") {{
      try {{
        const origMseSupported = globalThis.MediaSource.isTypeSupported.bind(globalThis.MediaSource)
        Object.defineProperty(globalThis.MediaSource, "isTypeSupported", {{
          value: function isTypeSupported(mimeType) {{
            const ok = origMseSupported(mimeType)
            if (!ok && /mp4|avc1|h264|hvc1|hev1|hevc|mp4a/i.test(String(mimeType || ""))) {{
              lastMseMime = String(mimeType || "video/mp4").slice(0, 128)
              scheduleScan(350)
              if (mseFallbackTimer === null && setTimer) {{
                mseFallbackTimer = setTimer(() => {{
                  mseFallbackTimer = null
                  const vids = []
                  collectVideos(document, vids, 0)
                  const anyPlayable = vids.some((v) => v.videoWidth > 0 && v.readyState >= 2)
                  if (anyPlayable) return
                  if (vids.length > 0) {{
                    for (let i = 0; i < vids.length; i++) markUnsupportedVideo(vids[i], true)
                    return
                  }}
                  const page_url = String((globalThis.location && globalThis.location.href) || "").slice(0, 2048)
                  if (/^https?:/i.test(page_url)) {{
                    emitUnsupportedMeta({{
                      src: "",
                      filename: "video.mp4",
                      mime: lastMseMime || "video/mp4",
                      page_url,
                      has_dirty_editable: detectDirtyEditable(),
                    }})
                  }}
                }}, 1200)
              }}
            }}
            return ok
          }},
          writable: true,
          configurable: true,
        }})
      }} catch (_) {{}}
    }}

    document.addEventListener("error", (e) => {{
      try {{
        const t = e && e.target
        if (!t) return
        if (t.tagName === "VIDEO") {{
          markUnsupportedVideo(t, false)
        }} else if (t.tagName === "SOURCE" && t.parentElement && t.parentElement.tagName === "VIDEO") {{
          markUnsupportedVideo(t.parentElement, false)
        }}
      }} catch (_) {{}}
    }}, {{ capture: true, passive: true }})

    document.addEventListener("click", (e) => {{
      try {{
        const x = e.clientX
        const y = e.clientY
        if (typeof x !== "number" || typeof y !== "number") return
        const vids = []
        collectVideos(document, vids, 0)
        for (let i = 0; i < vids.length; i++) {{
          const v = vids[i]
          if (v.videoWidth > 0 && v.readyState >= 2) continue
          const r = v.getBoundingClientRect()
          if (r.width >= 90 && r.height >= 54 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) {{
            if (setTimer) {{
              setTimer(() => {{
                if (v.isConnected && v.videoWidth === 0 && v.readyState === 0) {{
                  const meta = extractVideoMeta(v)
                  if (meta.src) markUnsupportedVideo(v, true)
                }}
              }}, 350)
            }}
          }}
        }}
      }} catch (_) {{}}
    }}, {{ capture: true, passive: true }})

    const startObserver = () => {{
      scheduleScan(500)
      if (document.documentElement) observeNodeTree(document.documentElement)
    }}

    if (document.readyState === "loading") {{
      document.addEventListener("DOMContentLoaded", startObserver, {{ once: true, passive: true }})
    }} else {{
      startObserver()
    }}
  }}
  if (MediaCtor && MediaCtor.prototype && typeof MediaCtor.prototype.play === "function") {{
    const origPlay = MediaCtor.prototype.play
    MediaCtor.prototype.play = function play() {{
      try {{
        if (this instanceof MediaCtor) trackEl(this)
      }} catch (_) {{}}
      const res = origPlay.apply(this, arguments)
      if (onVideoPlayFailed && this && this.tagName === "VIDEO" && res && typeof res.catch === "function") {{
        const selfVideo = this
        res.catch((err) => {{
          try {{
            const name = err && err.name ? String(err.name) : ""
            const code = selfVideo.error ? selfVideo.error.code : 0
            if (name === "NotSupportedError" || code === 4 || code === 3) {{
              onVideoPlayFailed(selfVideo)
            }}
          }} catch (_) {{}}
        }})
      }}
      return res
    }}
  }}
  if (typeof document !== "undefined" && document && typeof document.addEventListener === "function") {{
    const onMediaEv = (e) => {{
      try {{
        const t = e && e.target
        if (t && ((MediaCtor && t instanceof MediaCtor) || typeof t.paused === "boolean")) {{
          trackEl(t)
        }}
      }} catch (_) {{}}
    }}
    for (const ev of ["play", "playing", "pause", "ended", "emptied", "volumechange"]) {{
      document.addEventListener(ev, onMediaEv, {{ capture: true, passive: true }})
    }}
  }}
  const wrapAudioCtx = (Ctor) => new Proxy(Ctor, {{
    construct(target, args, newTarget) {{
      const ctx = reflectConstruct(target, args, newTarget)
      audioCtxRefs.add(WeakRefCtor ? new WeakRefCtor(ctx) : ctx)
      try {{
        ctx.addEventListener("statechange", recompute, {{ passive: true }})
      }} catch (_) {{}}
      recompute()
      return ctx
    }},
  }})
  const StdCtx = globalThis.AudioContext
  const WebkitCtx = globalThis.webkitAudioContext
  let stdProxy = null
  if (typeof StdCtx === "function") {{
    try {{
      stdProxy = wrapAudioCtx(StdCtx)
      globalThis.AudioContext = stdProxy
    }} catch (_) {{}}
  }}
  if (typeof WebkitCtx === "function") {{
    try {{
      globalThis.webkitAudioContext = WebkitCtx === StdCtx && stdProxy ? stdProxy : wrapAudioCtx(WebkitCtx)
    }} catch (_) {{}}
  }}
  if (typeof globalThis.addEventListener === "function") {{
    globalThis.addEventListener("pagehide", () => {{
      desiredPlayback = false
      emitNow(false)
    }}, {{ passive: true }})
  }}
}})()"#
    )
}

#[derive(Deserialize)]
struct UnsupportedVideoWire {
    #[serde(default)]
    src: String,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    page_url: String,
    #[serde(default)]
    has_dirty_editable: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BindingPayload {
    Playback {
        playback: bool,
    },
    Ask {
        id: u32,
        audio: bool,
        video: bool,
    },
    UnsupportedVideo {
        unsupported_video: UnsupportedVideoWire,
    },
    VideoAction {
        video_action: String,
        src: String,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default)]
        hint_only: bool,
    },
}

/// A held `getUserMedia` the pane must decide: who asks, for which devices, and the two CDP
/// messages that answer it (allow, deny) in the asking execution context.
pub struct MediaAsk {
    pub origin: Option<String>,
    pub kinds: Vec<PermissionKind>,
    pub allow_msg: String,
    pub deny_msg: String,
}

/// An inline `<video>` element Chromium cannot decode because H.264/AAC proprietary codecs are
/// absent from the minimal CEF build.
#[derive(Clone, Debug)]
pub struct UnsupportedVideoReport {
    pub src: String,
    pub filename: String,
    pub mime: String,
    pub page_url: String,
    pub has_dirty_editable: bool,
}

/// User clicked Play or Download on the in-page unsupported-video overlay.
#[derive(Clone, Debug)]
pub struct VideoDownloadTrigger {
    pub src: String,
    pub filename: Option<String>,
    pub auto_open: bool,
    pub hint_only: bool,
}

/// Result of observing one CDP event in [`TabMediaGate::observe_event`].
#[derive(Default)]
pub struct MediaGateOutcome {
    pub consumed: bool,
    pub ask: Option<MediaAsk>,
    /// `Some(audible)` whenever combined `snap.audible` (`capture || playback`) transitioned.
    pub snap_audible_changed: Option<bool>,
    /// `Some(audible)` whenever sound playback (`ExtTab.audible`) transitioned.
    pub playback_audible_changed: Option<bool>,
    /// `Some(report)` when the page reported an unsupported H.264/MP4 video element.
    pub unsupported_video: Option<UnsupportedVideoReport>,
    /// `Some(trigger)` when the user clicked Play or Download on the in-page video overlay.
    pub video_download: Option<VideoDownloadTrigger>,
}

#[derive(Default)]
struct ContextState {
    /// `(session_id, execution_context_id)` -> origin.
    contexts: HashMap<(String, i64), String>,
    /// Active camera/microphone capture from CEF `DisplayHandler::on_media_access_change`.
    capture: bool,
    /// `(session_id, execution_context_id)` pairs actively playing audio.
    playback_contexts: HashSet<(String, i64)>,
}

impl ContextState {
    fn is_playback_audible(&self) -> bool {
        !self.playback_contexts.is_empty()
    }

    fn is_snap_audible(&self) -> bool {
        self.capture || self.is_playback_audible()
    }
}

pub struct TabMediaGate {
    binding: String,
    answer: String,
    next_id: AtomicI32,
    state: Mutex<ContextState>,
}

impl TabMediaGate {
    pub fn new() -> Self {
        Self {
            binding: crate::passkeys::random_token(),
            answer: crate::passkeys::random_token(),
            next_id: AtomicI32::new(0),
            state: Mutex::new(ContextState::default()),
        }
    }

    /// Updates active camera/microphone capture state and returns `Some(audible)` when the
    /// tab's combined `snap.audible` state changed (not forwarded to `ExtTab.audible`).
    pub fn set_capture(&self, active: bool) -> Option<bool> {
        let mut st = self.state.lock().unwrap();
        let prev = st.is_snap_audible();
        st.capture = active;
        let next = st.is_snap_audible();
        (next != prev).then_some(next)
    }

    /// Clears capture and playback tracking (on main-frame navigation or renderer crash).
    /// Returns `(was_snap_audible, was_playback_audible)`.
    pub fn reset_audible(&self) -> (bool, bool) {
        let mut st = self.state.lock().unwrap();
        let was_snap = st.is_snap_audible();
        let was_playback = st.is_playback_audible();
        st.capture = false;
        st.playback_contexts.clear();
        (was_snap, was_playback)
    }

    fn build_cdp(&self, method: &str, params: Value, session_id: Option<&str>) -> String {
        let id = MEDIA_GATE_ID_BASE + self.next_id.fetch_add(1, Ordering::Relaxed).rem_euclid(25_000_000);
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        payload.to_string()
    }

    /// Installs the binding and wrapper on the root session (`None`) or a paused OOPIF session.
    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        vec![
            self.binding_msg(session_id),
            self.build_cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": media_gate_script(&self.binding, &self.answer), "runImmediately": true }),
                session_id,
            ),
        ]
    }

    /// `Runtime.addBinding` for the wrapper's channel. A `Runtime.disable` on the session drops it
    /// (as for the passkey gate, #438), so the engine sends it again after each one it sends.
    pub fn binding_msg(&self, session_id: Option<&str>) -> String {
        self.build_cdp("Runtime.addBinding", json!({ "name": self.binding }), session_id)
    }

    /// Triggers an in-page synthetic `<a download>` click for `blob:` / `data:` URLs whose
    /// bytes live inside the page's renderer storage key.
    pub fn trigger_blob_download_msg(&self, url: &str, filename: &str) -> String {
        let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_owned());
        let name_json = serde_json::to_string(filename).unwrap_or_else(|_| "\"download\"".to_owned());
        let expr = format!(
            "(() => {{ try {{ const a = document.createElement('a'); a.href = {url_json}; a.download = {name_json}; a.rel = 'noopener'; a.style.display = 'none'; (document.body || document.documentElement).appendChild(a); a.click(); setTimeout(() => a.remove(), 120); }} catch (_) {{}} }})()"
        );
        self.build_cdp(
            "Runtime.evaluate",
            json!({ "expression": expr, "userGesture": true }),
            None,
        )
    }

    fn answer_msg(&self, ask_id: u32, allowed: bool, context_id: i64, session_id: Option<&str>) -> String {
        let answer_json = serde_json::to_string(&self.answer).unwrap_or_else(|_| "\"\"".to_owned());
        self.build_cdp(
            "Runtime.evaluate",
            json!({ "expression": format!("globalThis[{answer_json}]?.({ask_id}, {allowed})"), "contextId": context_id }),
            session_id,
        )
    }

    /// Observes a CDP event. Returns consumed status, any held `getUserMedia` ask, whether
    /// `snap.audible` or `ExtTab.audible` transitioned, and any unsupported-video signals.
    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
        fallback_origin: Option<&str>,
    ) -> MediaGateOutcome {
        let sid = session_id.unwrap_or("").to_owned();
        match method {
            "Target.detachedFromTarget" => {
                let mut outcome = MediaGateOutcome::default();
                if let Some(detached) = params.get("sessionId").and_then(Value::as_str) {
                    let mut st = self.state.lock().unwrap();
                    let prev_snap = st.is_snap_audible();
                    let prev_play = st.is_playback_audible();
                    st.contexts.retain(|(s, _), _| s != detached);
                    st.playback_contexts.retain(|(s, _)| s != detached);
                    let next_snap = st.is_snap_audible();
                    let next_play = st.is_playback_audible();
                    outcome.snap_audible_changed = (next_snap != prev_snap).then_some(next_snap);
                    outcome.playback_audible_changed = (next_play != prev_play).then_some(next_play);
                }
                outcome
            }
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                if ctx["auxData"]["isDefault"].as_bool() == Some(true)
                    && let Some(id) = ctx["id"].as_i64()
                {
                    let origin = ctx["origin"].as_str().unwrap_or("").to_owned();
                    self.state.lock().unwrap().contexts.insert((sid, id), origin);
                }
                MediaGateOutcome::default()
            }
            "Runtime.executionContextDestroyed" => {
                let mut outcome = MediaGateOutcome::default();
                if let Some(id) = params["executionContextId"].as_i64() {
                    let mut st = self.state.lock().unwrap();
                    let prev_snap = st.is_snap_audible();
                    let prev_play = st.is_playback_audible();
                    st.contexts.remove(&(sid.clone(), id));
                    st.playback_contexts.remove(&(sid, id));
                    let next_snap = st.is_snap_audible();
                    let next_play = st.is_playback_audible();
                    outcome.snap_audible_changed = (next_snap != prev_snap).then_some(next_snap);
                    outcome.playback_audible_changed = (next_play != prev_play).then_some(next_play);
                }
                outcome
            }
            "Runtime.executionContextsCleared" => {
                let mut st = self.state.lock().unwrap();
                let prev_snap = st.is_snap_audible();
                let prev_play = st.is_playback_audible();
                st.contexts.retain(|(s, _), _| s != &sid);
                st.playback_contexts.retain(|(s, _)| s != &sid);
                let next_snap = st.is_snap_audible();
                let next_play = st.is_playback_audible();
                MediaGateOutcome {
                    consumed: false,
                    ask: None,
                    snap_audible_changed: (next_snap != prev_snap).then_some(next_snap),
                    playback_audible_changed: (next_play != prev_play).then_some(next_play),
                    ..Default::default()
                }
            }
            "Runtime.bindingCalled" => {
                if params["name"].as_str() != Some(self.binding.as_str()) {
                    return MediaGateOutcome::default();
                }
                let payload = params["payload"].as_str().unwrap_or("");
                if payload.len() > 8192 {
                    return MediaGateOutcome { consumed: true, ..Default::default() };
                }
                let Some(ctx_id) = params["executionContextId"].as_i64() else {
                    return MediaGateOutcome { consumed: true, ..Default::default() };
                };
                match serde_json::from_str::<BindingPayload>(payload) {
                    Ok(BindingPayload::Playback { playback }) => {
                        let mut st = self.state.lock().unwrap();
                        let prev_snap = st.is_snap_audible();
                        let prev_play = st.is_playback_audible();
                        if playback {
                            st.playback_contexts.insert((sid, ctx_id));
                        } else {
                            st.playback_contexts.remove(&(sid, ctx_id));
                        }
                        let next_snap = st.is_snap_audible();
                        let next_play = st.is_playback_audible();
                        MediaGateOutcome {
                            consumed: true,
                            snap_audible_changed: (next_snap != prev_snap).then_some(next_snap),
                            playback_audible_changed: (next_play != prev_play).then_some(next_play),
                            ..Default::default()
                        }
                    }
                    Ok(BindingPayload::Ask { id, audio, video }) => {
                        if id == 0 || (!audio && !video) {
                            return MediaGateOutcome { consumed: true, ..Default::default() };
                        }
                        // Prefer tracked executionContext origin; when `Runtime.enable` is deferred,
                        // fall back to the ledger's unique session origin (matching `passkeys.rs`).
                        let origin = self
                            .state
                            .lock()
                            .unwrap()
                            .contexts
                            .get(&(sid.clone(), ctx_id))
                            .cloned()
                            .filter(|o| !o.is_empty() && o != "null")
                            .or_else(|| {
                                fallback_origin
                                    .map(str::trim)
                                    .filter(|o| !o.is_empty() && *o != "null")
                                    .map(str::to_owned)
                            });
                        let kinds = [(video, PermissionKind::Camera), (audio, PermissionKind::Microphone)]
                            .into_iter()
                            .filter_map(|(on, k)| on.then_some(k))
                            .collect();
                        let session = session_id.filter(|s| !s.is_empty());
                        MediaGateOutcome {
                            consumed: true,
                            ask: Some(MediaAsk {
                                origin,
                                kinds,
                                allow_msg: self.answer_msg(id, true, ctx_id, session),
                                deny_msg: self.answer_msg(id, false, ctx_id, session),
                            }),
                            ..Default::default()
                        }
                    }
                    Ok(BindingPayload::UnsupportedVideo { unsupported_video }) => {
                        let src: String = unsupported_video.src.trim().chars().take(4096).collect();
                        let filename = browser_policy::sanitize_download_name(
                            if unsupported_video.filename.trim().is_empty() {
                                "video.mp4"
                            } else {
                                unsupported_video.filename.trim()
                            },
                        );
                        let mime = browser_policy::sanitize_download_mime(
                            if unsupported_video.mime.trim().is_empty() {
                                "video/mp4"
                            } else {
                                unsupported_video.mime.trim()
                            },
                        );
                        let page_url: String = unsupported_video.page_url.trim().chars().take(2048).collect();
                        if src.is_empty() && page_url.is_empty() {
                            return MediaGateOutcome { consumed: true, ..Default::default() };
                        }
                        MediaGateOutcome {
                            consumed: true,
                            unsupported_video: Some(UnsupportedVideoReport {
                                src,
                                filename,
                                mime,
                                page_url,
                                has_dirty_editable: unsupported_video.has_dirty_editable,
                            }),
                            ..Default::default()
                        }
                    }
                    Ok(BindingPayload::VideoAction { video_action, src, filename, hint_only }) => {
                        let src: String = src.trim().chars().take(4096).collect();
                        let auto_open = video_action == "play";
                        if src.is_empty() || (video_action != "play" && video_action != "download") {
                            return MediaGateOutcome { consumed: true, ..Default::default() };
                        }
                        let filename = filename
                            .map(|f| browser_policy::sanitize_download_name(&f))
                            .filter(|f| !f.is_empty() && f != "file");
                        MediaGateOutcome {
                            consumed: true,
                            video_download: Some(VideoDownloadTrigger {
                                src,
                                filename,
                                auto_open,
                                hint_only,
                            }),
                            ..Default::default()
                        }
                    }
                    Err(_) => MediaGateOutcome { consumed: true, ..Default::default() },
                }
            }
            _ => MediaGateOutcome::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_gate_script_uses_lazy_late_binding_and_modern_video_hooks() {
        let script = media_gate_script("_mg_bind", "_mg_ans");
        assert!(script.contains("const takeGate = () =>"));
        assert!(script.contains("const sendGate = (payload) =>"));
        assert!(!script.contains("if (typeof gate !== \"function\") return"));
        assert!(script.contains("attachShadow"));
        assert!(script.contains("MediaSource.isTypeSupported"));
        assert!(script.contains("contribution\\.usercontent\\.google\\.com"));
        assert!(script.contains("has_dirty_editable: detectDirtyEditable()"));
        assert!(script.contains("depth > 10"));
        assert!(script.contains("isHiddenBlobUploadProbe"));
    }

    #[test]
    fn observe_event_parses_unsupported_video_dirty_flag_and_fallback_origin() {
        let gate = TabMediaGate::new();
        let binding = gate.binding.clone();

        // UnsupportedVideo with has_dirty_editable = true
        let uv_params = json!({
            "name": binding,
            "executionContextId": 7,
            "payload": json!({
                "unsupported_video": {
                    "src": "https://contribution.usercontent.google.com/download?id=abc",
                    "filename": "gemini.mp4",
                    "mime": "video/mp4",
                    "page_url": "https://gemini.google.com/app/123",
                    "has_dirty_editable": true
                }
            }).to_string()
        });
        let uv = gate.observe_event("Runtime.bindingCalled", &uv_params, None, Some("https://gemini.google.com"));
        assert!(uv.consumed);
        let report = uv.unsupported_video.expect("unsupported video report");
        assert_eq!(report.src, "https://contribution.usercontent.google.com/download?id=abc");
        assert_eq!(report.filename, "gemini.mp4");
        assert!(report.has_dirty_editable);

        // getUserMedia Ask resolves fallback_origin when Runtime.enable is deferred
        let ask_params = json!({
            "name": gate.binding,
            "executionContextId": 9,
            "payload": json!({ "id": 1, "audio": true, "video": false }).to_string()
        });
        let ask_out = gate.observe_event("Runtime.bindingCalled", &ask_params, None, Some("https://meet.example.com"));
        assert!(ask_out.consumed);
        let ask = ask_out.ask.expect("media ask");
        assert_eq!(ask.origin.as_deref(), Some("https://meet.example.com"));
        assert_eq!(ask.kinds, vec![PermissionKind::Microphone]);
    }
}

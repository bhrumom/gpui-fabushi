//! Embedded sandboxed ESM JavaScript runtime for [`super::BrowserCodeRunner`].
//!
//! Security model:
//! - Executed inside an isolated `node` child process with `--permission` (when supported by the
//!   host Node binary), cleared environment variables, Unix process group isolation, and zero
//!   direct CDP, filesystem, or network credentials.
//! - User code runs inside a `node:vm` context with dynamic `import()` disabled, `codeGeneration`
//!   disabled for string/wasm eval, and `process` / `fetch` / `require` / `WebSocket` absent.
//! - Every browser API call emits a structured NDJSON `rpc_req` frame on stdout and awaits the
//!   host's `rpc_res` frame on stdin, so Rust enforces `BrowserRunGuard`, `browser-policy`,
//!   `HardStopQuarantine`, `HostFactsCollector`, and `BrowserActionTrace` on every call.

/// Embedded ESM harness executed by `node --input-type=module -e <EMBEDDED_CODE_RUNNER_JS>`.
pub(crate) const EMBEDDED_CODE_RUNNER_JS: &str = r#"
import vm from "node:vm";

const hostStdin = process.stdin;
const hostStdout = process.stdout;
const hostSetTimeout = globalThis.setTimeout.bind(globalThis);
const hostClearTimeout = globalThis.clearTimeout.bind(globalThis);
const hostExit = process.exit.bind(process);

// Remove ambient network constructors before executing user code.
for (const key of ["fetch", "WebSocket", "XMLHttpRequest", "EventSource"]) {
  try {
    delete globalThis[key];
  } catch (_) {}
}

let nextRpcId = 1;
const pendingRpcs = new Map();
let hardStopped = false;
let stdinBuf = "";
let initResolver = null;
const initPromise = new Promise((resolve) => {
  initResolver = resolve;
});

function writeFrame(obj) {
  try {
    hostStdout.write(JSON.stringify(obj) + "\n");
  } catch (_) {}
}

function sendLog(level, args) {
  if (hardStopped) return;
  const text = args.map(formatLogArg).join(" ");
  writeFrame({ type: "log", level, text });
}

function formatLogArg(val) {
  if (typeof val === "string") return val;
  if (val === undefined) return "undefined";
  if (val === null) return "null";
  if (val instanceof Error) return val.stack || val.message || String(val);
  try {
    return JSON.stringify(val);
  } catch (_) {
    return String(val);
  }
}

class BrowserRpcError extends Error {
  constructor(message, code, hardStop) {
    super(message);
    this.name = hardStop ? "HardStopError" : "BrowserRpcError";
    this.code = code || "BROWSER_RPC_ERROR";
    this.hardStop = Boolean(hardStop);
  }
}

function rpc(method, params) {
  if (hardStopped) {
    return Promise.reject(
      new BrowserRpcError(
        "Browser execution stopped after a hard stop; do not continue issuing browser calls.",
        "HARD_STOP_ACTIVE",
        true,
      ),
    );
  }
  const id = nextRpcId++;
  return new Promise((resolve, reject) => {
    pendingRpcs.set(id, { resolve, reject });
    writeFrame({ type: "rpc_req", id, method, params: params || {} });
  });
}

function handleIncomingLine(line) {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch (_) {
    return;
  }
  if (msg.type === "init" && initResolver) {
    const fn = initResolver;
    initResolver = null;
    fn(msg);
    return;
  }
  if (msg.type === "rpc_res") {
    const waiter = pendingRpcs.get(msg.id);
    if (!waiter) return;
    pendingRpcs.delete(msg.id);
    if (msg.ok) {
      waiter.resolve(msg.result);
    } else {
      const errObj = msg.error || {};
      if (errObj.hardStop) {
        hardStopped = true;
      }
      waiter.reject(
        new BrowserRpcError(
          errObj.guidance || errObj.message || "Browser RPC failed",
          errObj.code,
          Boolean(errObj.hardStop),
        ),
      );
    }
    return;
  }
  if (msg.type === "abort") {
    hardStopped = true;
    const reason = new BrowserRpcError(
      msg.message || "Execution aborted by host",
      msg.code || "HOST_ABORTED",
      Boolean(msg.hardStop),
    );
    for (const waiter of pendingRpcs.values()) {
      waiter.reject(reason);
    }
    pendingRpcs.clear();
  }
}

hostStdin.setEncoding("utf8");
hostStdin.on("data", (chunk) => {
  stdinBuf += chunk;
  let nl = stdinBuf.indexOf("\n");
  while (nl !== -1) {
    const line = stdinBuf.slice(0, nl);
    stdinBuf = stdinBuf.slice(nl + 1);
    handleIncomingLine(line);
    nl = stdinBuf.indexOf("\n");
  }
});
hostStdin.on("end", () => {
  if (stdinBuf.trim().length > 0) {
    handleIncomingLine(stdinBuf);
    stdinBuf = "";
  }
  const err = new BrowserRpcError("Host RPC channel closed", "RPC_EOF", false);
  for (const waiter of pendingRpcs.values()) {
    waiter.reject(err);
  }
  pendingRpcs.clear();
});

const HELP_TOPICS = {
  overview: [
    "Fabushi Browser Code-Mode API (sandboxed JS over policy-guarded Rust RPC):",
    "  Top-level: help(topic?), createTaskSpace(name, opts?), useTaskSpace(nameOrId),",
    "             listTaskSpaces(), claimTaskSpace(nameOrId), takeOverTaskSpace(nameOrId)",
    "  TaskSpace: spaceId, name, ownership, page(label), pages(), tabs(), newPage(), handOff(), finish({ keep })",
    "  Page:      label, goto, reload, back, forward, url, title, snapshot, screenshot,",
    "             click, dblclick, rightClick, hover, dragAndDrop, fill, selectOption, press,",
    "             scroll, pasteRich, setInputFiles, waitForFileChooser, acceptDialog, dismissDialog,",
    "             waitForSelector, waitForURL, waitForFunction, waitForLoadState, waitForEvent,",
    "             evaluate (isolated read-only), fetch (SSRF/policy-guarded), mouse.*, keyboard.*, close",
    "  Use help('page'), help('taskspace'), help('wait'), help('mouse'), help('keyboard'), or help('locators').",
  ].join("\n"),
  taskspace: [
    "TaskSpace API:",
    "  const task = await createTaskSpace('trip')   // create agent space with initial page p1",
    "  const task = await useTaskSpace('trip')      // open existing agent space by name or numeric id",
    "  const spaces = await listTaskSpaces()        // list spaces with ownership & open pages",
    "  const task = await claimTaskSpace(nameOrId)  // claim a user or finished space",
    "  const task = await takeOverTaskSpace(nameOrId)",
    "  task.page('p1') / await task.pages() / await task.tabs() / await task.newPage()",
    "  await task.handOff() / await task.finish({ keep: ['p1'] | 'all' | [] })",
  ].join("\n"),
  page: [
    "Page API:",
    "  await page.goto(url, { waitUntil?, timeout? }) | reload() | back() | forward()",
    "  await page.url() | await page.title() | await page.snapshot({ scope?, root? }) | await page.screenshot({ fullPage? })",
    "  await page.click(target, { button?, clickCount?, delay?, position?, force? }) | dblclick | rightClick | hover",
    "  await page.dragAndDrop(src, dst) | fill(target, val, { clearFirst? }) | selectOption(target, choices)",
    "  await page.press(target, chord) | scroll(dx, dy, target?) | pasteRich(target, text, html?)",
    "  await page.setInputFiles(target, paths) | waitForFileChooser(opts?) | acceptDialog(promptText?) | dismissDialog()",
    "  await page.evaluate(fnOrExpr, arg?) // isolated read-only DOM proxy",
    "  await page.fetch(url, { method?, headers?, body? }) // policy/SSRF-guarded in-page fetch",
    "  await page.close()",
  ].join("\n"),
  wait: [
    "Waiting & Event API:",
    "  await page.waitForSelector(target, { state: 'visible'|'hidden'|'attached'|'detached', timeout? })",
    "  await page.waitForURL(stringOrGlobOrRegexOrFn, { timeout? })",
    "  await page.waitForFunction(fnOrExpr, arg?, { timeout?, polling? })",
    "  await page.waitForLoadState('domcontentloaded'|'load'|'networkidle', { timeout?, idleMs? })",
    "  const p = page.waitForEvent('popup'|'download', { timeout? }); await page.click(btn); const ev = await p;",
    "  const fc = page.waitForFileChooser({ timeout? }); await page.click(uploadBtn); await (await fc).setFiles(['file.pdf']);",
  ].join("\n"),
  mouse: [
    "Page.mouse API (CSS viewport coordinates):",
    "  await page.mouse.move(x, y, { steps? })",
    "  await page.mouse.click(x, y, { button?, clickCount?, delay? })",
    "  await page.mouse.down({ button?, clickCount? }) | up({ button?, clickCount? })",
    "  await page.mouse.wheel(deltaX, deltaY)",
  ].join("\n"),
  keyboard: [
    "Page.keyboard API:",
    "  await page.keyboard.down(key) | up(key) | press(chord, { delay? })",
    "  await page.keyboard.type(text, { delay? }) | insertText(text)",
  ].join("\n"),
  locators: [
    "Locator target formats accepted by all Page methods:",
    "  Snapshot ref:   'el_12' or 'el_12@rev=3' or '@e12'",
    "  Stable locator: 'loc=role:button[name=\"Submit\"]', 'loc=css:#submit', 'loc=href:/next'",
    "  Playwright-like: 'xpath=//button', 'button:has-text(\"Save\")', 'text=Next', 'css:#id >> nth=0'",
    "  Structured obj: { ref_id?, test_id?, aria_label?, role?, text_anchor?, css_selector?, name_attr? }",
  ].join("\n"),
};

function help(topic) {
  if (!topic) return HELP_TOPICS.overview;
  const key = String(topic).trim().toLowerCase();
  if (HELP_TOPICS[key]) return HELP_TOPICS[key];
  if (key.includes("task") || key.includes("space")) return HELP_TOPICS.taskspace;
  if (key.includes("wait") || key.includes("event") || key.includes("popup") || key.includes("download")) return HELP_TOPICS.wait;
  if (key.includes("mouse")) return HELP_TOPICS.mouse;
  if (key.includes("key")) return HELP_TOPICS.keyboard;
  if (key.includes("loc") || key.includes("sel")) return HELP_TOPICS.locators;
  if (key.includes("page") || key.includes("click") || key.includes("fill") || key.includes("eval") || key.includes("fetch")) return HELP_TOPICS.page;
  return HELP_TOPICS.overview;
}

function serializeEvalExpression(fnOrExpr, hasArg, arg) {
  if (typeof fnOrExpr === "function") {
    const src = fnOrExpr.toString();
    if (hasArg) {
      return `(${src})(${JSON.stringify(arg)})`;
    }
    return `(${src})()`;
  }
  return String(fnOrExpr);
}

function makeDownloadObject(pageObj, rec) {
  return Object.freeze({
    fileName: rec.file_name || rec.fileName || "",
    sandboxPath: rec.sandbox_path || rec.sandboxPath || "",
    sizeBytes: rec.size_bytes ?? rec.sizeBytes ?? 0,
    sha256: rec.sha256 || "",
    sourceOrigin: rec.source_origin || rec.sourceOrigin || null,
    page: () => pageObj,
    url: () => rec.source_origin || rec.url || "",
    suggestedFilename: () => rec.file_name || rec.fileName || "",
    path: async () => rec.sandbox_path || rec.sandboxPath || "",
    failure: async () => null,
  });
}

function makePage(spaceId, label, meta) {
  const state = {
    spaceId,
    label: String(label || "p1"),
    targetId: (meta && (meta.targetId || meta.target_id)) || "",
    openedBy: (meta && (meta.openedBy || meta.opened_by)) || "agent",
    mouseX: 0,
    mouseY: 0,
  };

  const pageObj = {
    get label() { return state.label; },
    get spaceId() { return state.spaceId; },
    get targetId() { return state.targetId; },
    get openedBy() { return state.openedBy; },

    goto: (url, opts) => rpc("page.goto", { spaceId: state.spaceId, page: state.label, url: String(url), opts: opts || {} }),
    reload: (opts) => rpc("page.reload", { spaceId: state.spaceId, page: state.label, opts: opts || {} }),
    back: () => rpc("page.back", { spaceId: state.spaceId, page: state.label }),
    forward: () => rpc("page.forward", { spaceId: state.spaceId, page: state.label }),
    url: () => rpc("page.url", { spaceId: state.spaceId, page: state.label }),
    title: () => rpc("page.title", { spaceId: state.spaceId, page: state.label }),
    snapshot: (opts) => rpc("page.snapshot", { spaceId: state.spaceId, page: state.label, opts: opts || {} }),
    screenshot: (opts) => rpc("page.screenshot", { spaceId: state.spaceId, page: state.label, opts: opts || {} }),
    click: (target, opts) => rpc("page.click", { spaceId: state.spaceId, page: state.label, target, opts: opts || {} }),
    dblclick: (target, opts) => rpc("page.dblclick", { spaceId: state.spaceId, page: state.label, target, opts: opts || {} }),
    rightClick: (target, opts) => rpc("page.rightClick", { spaceId: state.spaceId, page: state.label, target, opts: opts || {} }),
    hover: (target, opts) => rpc("page.hover", { spaceId: state.spaceId, page: state.label, target, opts: opts || {} }),
    dragAndDrop: (src, dst, opts) => rpc("page.dragAndDrop", { spaceId: state.spaceId, page: state.label, src, dst, opts: opts || {} }),
    fill: (target, val, opts) => rpc("page.fill", { spaceId: state.spaceId, page: state.label, target, value: val === undefined || val === null ? "" : String(val), opts: opts || {} }),
    selectOption: (target, choices, opts) => rpc("page.selectOption", { spaceId: state.spaceId, page: state.label, target, choices, opts: opts || {} }),
    press: (targetOrChord, maybeChord, opts) => {
      if (maybeChord === undefined) {
        return rpc("page.press", { spaceId: state.spaceId, page: state.label, target: null, chord: String(targetOrChord), opts: {} });
      }
      return rpc("page.press", { spaceId: state.spaceId, page: state.label, target: targetOrChord, chord: String(maybeChord), opts: opts || {} });
    },
    scroll: (dx, dy, target) => rpc("page.scroll", { spaceId: state.spaceId, page: state.label, dx: Number(dx) || 0, dy: Number(dy) || 0, target: target ?? null }),
    pasteRich: (target, text, html) => rpc("page.pasteRich", { spaceId: state.spaceId, page: state.label, target, text: String(text ?? ""), html: html ?? null }),
    setInputFiles: (target, paths) => {
      const list = Array.isArray(paths) ? paths.map(String) : [String(paths)];
      return rpc("page.setInputFiles", { spaceId: state.spaceId, page: state.label, target, paths: list });
    },
    waitForFileChooser: async (opts) => {
      const ev = await rpc("page.waitForFileChooser", { spaceId: state.spaceId, page: state.label, opts: opts || {} });
      return Object.freeze({
        frameId: ev.frame_id || ev.frameId || "",
        mode: ev.mode || "selectSingle",
        backendNodeId: ev.backend_node_id ?? ev.backendNodeId ?? null,
        isMultiple: () => String(ev.mode || "").toLowerCase().includes("multiple"),
        setFiles: (paths) => {
          const list = Array.isArray(paths) ? paths.map(String) : [String(paths)];
          return rpc("page.setFileChooserFiles", {
            spaceId: state.spaceId,
            page: state.label,
            backendNodeId: ev.backend_node_id ?? ev.backendNodeId ?? 0,
            paths: list,
          });
        },
      });
    },
    acceptDialog: (promptText) => rpc("page.acceptDialog", { spaceId: state.spaceId, page: state.label, promptText: promptText ?? null }),
    dismissDialog: () => rpc("page.dismissDialog", { spaceId: state.spaceId, page: state.label }),
    waitForSelector: (target, opts) => rpc("page.waitForSelector", { spaceId: state.spaceId, page: state.label, target, opts: opts || {} }),
    waitForURL: async (matcher, opts) => {
      const options = opts || {};
      if (typeof matcher === "function") {
        const timeoutMs = Math.min(Math.max(Number(options.timeout ?? options.timeoutMs ?? 8000), 50), 30000);
        const deadline = Date.now() + timeoutMs;
        let last = "";
        while (true) {
          last = await pageObj.url();
          let matched = false;
          try {
            matched = Boolean(matcher(new URL(last)));
          } catch (_) {
            try { matched = Boolean(matcher(last)); } catch (_) {}
          }
          if (matched) return last;
          if (Date.now() >= deadline) {
            throw new BrowserRpcError(`Timed out after ${timeoutMs}ms waiting for URL predicate (last: ${last})`, "WAIT_TIMEOUT", false);
          }
          await new Promise((r) => hostSetTimeout(r, 60));
        }
      }
      const pattern = matcher instanceof RegExp ? `regex:${matcher.source}` : String(matcher);
      return rpc("page.waitForURL", { spaceId: state.spaceId, page: state.label, pattern, opts: options });
    },
    waitForFunction: (fnOrExpr, argOrOpts, maybeOpts) => {
      let hasArg = false;
      let arg;
      let opts = {};
      if (maybeOpts !== undefined) {
        hasArg = true;
        arg = argOrOpts;
        opts = maybeOpts || {};
      } else if (argOrOpts && typeof argOrOpts === "object" && ("timeout" in argOrOpts || "timeoutMs" in argOrOpts || "polling" in argOrOpts || "pollingMs" in argOrOpts)) {
        opts = argOrOpts;
      } else if (argOrOpts !== undefined) {
        hasArg = true;
        arg = argOrOpts;
      }
      const expression = serializeEvalExpression(fnOrExpr, hasArg, arg);
      return rpc("page.waitForFunction", { spaceId: state.spaceId, page: state.label, expression, opts });
    },
    waitForLoadState: (loadState, opts) => rpc("page.waitForLoadState", { spaceId: state.spaceId, page: state.label, state: loadState || "load", opts: opts || {} }),
    waitForEvent: async (eventName, opts) => {
      const ev = String(eventName || "").trim().toLowerCase();
      const res = await rpc("page.waitForEvent", { spaceId: state.spaceId, page: state.label, event: ev, opts: opts || {} });
      if (ev === "popup") {
        if (res && res.label) {
          const p = makePage(res.space_id ?? res.spaceId ?? state.spaceId, res.label, res);
          return Object.assign(p, { popupUrl: res.url || "", popupTitle: res.title || "" });
        }
        return res;
      }
      if (ev === "download" && res && typeof res === "object") {
        return makeDownloadObject(pageObj, res);
      }
      return res;
    },
    waitForTimeout: (ms) => {
      const bounded = Math.min(Math.max(Number(ms) || 0, 0), 30000);
      return new Promise((resolve) => hostSetTimeout(resolve, bounded));
    },
    evaluate: (fnOrExpr, ...rest) => {
      const hasArg = rest.length >= 1 && rest[0] !== undefined;
      const expression = serializeEvalExpression(fnOrExpr, hasArg, rest[0]);
      return rpc("page.evaluate", { spaceId: state.spaceId, page: state.label, expression });
    },
    fetch: (url, opts) => rpc("page.fetch", { spaceId: state.spaceId, page: state.label, url: String(url), opts: opts || {} }),
    mouse: Object.freeze({
      click: (x, y, opts) => {
        state.mouseX = Number(x) || 0;
        state.mouseY = Number(y) || 0;
        return rpc("page.mouse.click", { spaceId: state.spaceId, page: state.label, x: state.mouseX, y: state.mouseY, opts: opts || {} });
      },
      move: (x, y, opts) => {
        state.mouseX = Number(x) || 0;
        state.mouseY = Number(y) || 0;
        return rpc("page.mouse.move", { spaceId: state.spaceId, page: state.label, x: state.mouseX, y: state.mouseY, opts: opts || {} });
      },
      down: (opts) => rpc("page.mouse.down", { spaceId: state.spaceId, page: state.label, x: state.mouseX, y: state.mouseY, opts: opts || {} }),
      up: (opts) => rpc("page.mouse.up", { spaceId: state.spaceId, page: state.label, x: state.mouseX, y: state.mouseY, opts: opts || {} }),
      wheel: (dx, dy, opts) => rpc("page.mouse.wheel", { spaceId: state.spaceId, page: state.label, x: state.mouseX, y: state.mouseY, dx: Number(dx) || 0, dy: Number(dy) || 0, opts: opts || {} }),
    }),
    keyboard: Object.freeze({
      down: (key) => rpc("page.keyboard.down", { spaceId: state.spaceId, page: state.label, key: String(key) }),
      up: (key) => rpc("page.keyboard.up", { spaceId: state.spaceId, page: state.label, key: String(key) }),
      press: (chord, opts) => rpc("page.keyboard.press", { spaceId: state.spaceId, page: state.label, chord: String(chord), opts: opts || {} }),
      type: (text, opts) => rpc("page.keyboard.type", { spaceId: state.spaceId, page: state.label, text: String(text ?? ""), opts: opts || {} }),
      insertText: (text) => rpc("page.keyboard.insertText", { spaceId: state.spaceId, page: state.label, text: String(text ?? "") }),
    }),
    close: () => rpc("page.close", { spaceId: state.spaceId, page: state.label }),
  };

  return pageObj;
}

function makeTaskSpace(info) {
  const spaceId = Number(info.space_id ?? info.spaceId ?? 1);
  const name = String(info.name || "default");
  let ownership = String(info.ownership || "agent");

  const spaceObj = {
    get spaceId() { return spaceId; },
    get name() { return name; },
    get ownership() { return ownership; },
    page: (label) => makePage(spaceId, label || "p1", null),
    pages: async () => {
      const list = await rpc("space.pages", { spaceId });
      return (Array.isArray(list) ? list : []).map((entry) => makePage(spaceId, entry.label, entry));
    },
    tabs: () => rpc("space.tabs", { spaceId }),
    newPage: async (opts) => {
      const created = await rpc("space.newPage", { spaceId, opts: opts || {} });
      return makePage(spaceId, created.label, created);
    },
    handOff: async () => {
      const res = await rpc("space.handOff", { spaceId });
      ownership = "user";
      return res;
    },
    finish: async (opts) => {
      const keep = opts && opts.keep !== undefined ? opts.keep : [];
      const res = await rpc("space.finish", { spaceId, keep });
      ownership = "finished";
      return res;
    },
  };
  return spaceObj;
}

async function main() {
  const init = await initPromise;
  const defaultSpaceInfo = init.defaultSpace || { space_id: 1, name: "default", ownership: "agent" };
  const defaultTask = makeTaskSpace(defaultSpaceInfo);
  const defaultPage = defaultTask.page(init.defaultPage || "p1");

  const roundConsole = Object.freeze({
    log: (...args) => sendLog("log", args),
    info: (...args) => sendLog("info", args),
    warn: (...args) => sendLog("warn", args),
    error: (...args) => sendLog("error", args),
  });

  const sandbox = {
    console: roundConsole,
    help,
    createTaskSpace: async (name, opts) => {
      const info = await rpc("space.create", { name: String(name || ""), opts: opts || {} });
      return makeTaskSpace(info);
    },
    useTaskSpace: async (nameOrId) => {
      const info = await rpc("space.use", { nameOrId });
      return makeTaskSpace(info);
    },
    listTaskSpaces: () => rpc("space.list", {}),
    claimTaskSpace: async (nameOrId) => {
      const info = await rpc("space.claim", { nameOrId });
      return makeTaskSpace(info);
    },
    takeOverTaskSpace: async (nameOrId) => {
      const info = await rpc("space.takeOver", { nameOrId });
      return makeTaskSpace(info);
    },
    task: defaultTask,
    page: defaultPage,
    setTimeout: (fn, ms) => hostSetTimeout(fn, Math.min(Math.max(Number(ms) || 0, 0), 30000)),
    clearTimeout: hostClearTimeout,
    URL,
    URLSearchParams,
    TextEncoder,
    TextDecoder,
    structuredClone,
    atob: globalThis.atob,
    btoa: globalThis.btoa,
  };

  const vmCtx = vm.createContext(sandbox, {
    name: "fabushi-browser-code-sandbox",
    codeGeneration: { strings: false, wasm: false },
  });

  const wrappedCode = `(async () => {\n"use strict";\n${String(init.code || "")}\n})()`;
  let script;
  try {
    script = new vm.Script(wrappedCode, {
      filename: "fabushi-browser-script.mjs",
      lineOffset: -2,
      importModuleDynamically() {
        throw new Error("Dynamic import() is disabled in Fabushi browser code sandbox");
      },
    });
  } catch (syntaxErr) {
    writeFrame({
      type: "done",
      ok: false,
      error: `SyntaxError: ${syntaxErr && syntaxErr.message ? syntaxErr.message : String(syntaxErr)}`,
      hardStop: false,
    });
    hostExit(0);
    return;
  }

  try {
    const ret = await script.runInContext(vmCtx);
    let safeRet = null;
    if (ret !== undefined) {
      try {
        safeRet = JSON.parse(JSON.stringify(ret));
      } catch (_) {
        safeRet = String(ret);
      }
    }
    writeFrame({ type: "done", ok: true, returnValue: safeRet });
  } catch (err) {
    writeFrame({
      type: "done",
      ok: false,
      error: err && err.message ? String(err.message) : String(err),
      code: err && err.code ? String(err.code) : undefined,
      hardStop: Boolean(hardStopped || (err && err.hardStop)),
    });
  }
  hostExit(0);
}

main().catch((err) => {
  writeFrame({
    type: "done",
    ok: false,
    error: err && err.message ? String(err.message) : String(err),
    hardStop: hardStopped,
  });
  hostExit(1);
});
"#;

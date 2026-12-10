"use strict";

/**
 * Fabushi Browser Bridge MV3 Popup Controller.
 * Zero inline scripts; communicates exclusively with background.js via chrome.runtime messages.
 */

const els = {
  statusBadge: document.getElementById("statusBadge"),
  shareToggle: document.getElementById("shareToggle"),
  shareHint: document.getElementById("shareHint"),
  hostMeta: document.getElementById("hostMeta"),
  tabCountMeta: document.getElementById("tabCountMeta"),
  errorBanner: document.getElementById("errorBanner"),
  approvalsSection: document.getElementById("approvalsSection"),
  approvalCount: document.getElementById("approvalCount"),
  approvalsList: document.getElementById("approvalsList"),
  sharedTabsList: document.getElementById("sharedTabsList"),
  reconnectNativeBtn: document.getElementById("reconnectNativeBtn"),
  enableDebuggerBtn: document.getElementById("enableDebuggerBtn"),
  debuggerHint: document.getElementById("debuggerHint"),
  manualPairingForm: document.getElementById("manualPairingForm"),
  pairingMode: document.getElementById("pairingMode"),
  pairingWsUrl: document.getElementById("pairingWsUrl"),
  pairingSecret: document.getElementById("pairingSecret"),
  emergencyStopBtn: document.getElementById("emergencyStopBtn"),
};

function sendBg(payload) {
  return new Promise((resolve) => {
    chrome.runtime.sendMessage(payload, (resp) => {
      if (chrome.runtime.lastError) {
        resolve({ ok: false, error: chrome.runtime.lastError.message });
      } else {
        resolve(resp || { ok: false, error: "Empty response" });
      }
    });
  });
}

function renderStatusBadge(state) {
  const badge = els.statusBadge;
  badge.className = "badge";
  switch (state.status) {
    case "connected":
      badge.classList.add("badge-connected");
      badge.textContent = state.transportMode === "remote" ? "Connected (Relay)" : "Connected (Loopback)";
      break;
    case "connecting":
    case "authenticating":
      badge.classList.add("badge-connecting");
      badge.textContent = "Connecting…";
      break;
    case "stopped":
      badge.classList.add("badge-stopped");
      badge.textContent = "Emergency Stopped";
      break;
    default:
      badge.classList.add("badge-offline");
      badge.textContent = "Disconnected";
  }
}

function renderApprovals(approvals) {
  const list = Array.isArray(approvals) ? approvals : [];
  if (list.length === 0) {
    els.approvalsSection.classList.add("hidden");
    els.approvalsList.textContent = "";
    return;
  }
  els.approvalsSection.classList.remove("hidden");
  els.approvalCount.textContent = String(list.length);
  els.approvalsList.textContent = "";

  for (const item of list) {
    const card = document.createElement("div");
    card.className = "approval-item";

    const head = document.createElement("div");
    head.className = "approval-head";
    const kind = document.createElement("span");
    kind.className = "approval-kind";
    kind.textContent = String(item.kind || "site").replace("_", " ");
    const origin = document.createElement("span");
    origin.className = "approval-origin";
    origin.textContent = item.origin || item.host || "-";
    head.append(kind, origin);

    const summary = document.createElement("p");
    summary.className = "approval-summary";
    summary.textContent = item.summary || "Confirm browser action";

    const actions = document.createElement("div");
    actions.className = "approval-actions";

    const allowOnceBtn = document.createElement("button");
    allowOnceBtn.type = "button";
    allowOnceBtn.className = "btn btn-primary btn-sm";
    allowOnceBtn.textContent = "Allow Once";
    allowOnceBtn.addEventListener("click", async () => {
      const resp = await sendBg({
        type: "popup:resolve_approval",
        approval_id: item.approval_id,
        decision: "once",
        args_hash: item.args_hash,
      });
      if (resp.state) renderState(resp.state);
    });
    actions.appendChild(allowOnceBtn);

    // Strictly forbid "Always" for sensitive kinds (password/payment/sign_in/download/prompt_injection)
    if (item.allows_always === true && item.kind === "site") {
      const allowAlwaysBtn = document.createElement("button");
      allowAlwaysBtn.type = "button";
      allowAlwaysBtn.className = "btn btn-secondary btn-sm";
      allowAlwaysBtn.textContent = "Allow Site";
      allowAlwaysBtn.addEventListener("click", async () => {
        const resp = await sendBg({
          type: "popup:resolve_approval",
          approval_id: item.approval_id,
          decision: "always",
          args_hash: item.args_hash,
        });
        if (resp.state) renderState(resp.state);
      });
      actions.appendChild(allowAlwaysBtn);
    }

    const denyBtn = document.createElement("button");
    denyBtn.type = "button";
    denyBtn.className = "btn btn-secondary btn-sm";
    denyBtn.textContent = "Deny";
    denyBtn.addEventListener("click", async () => {
      const resp = await sendBg({
        type: "popup:resolve_approval",
        approval_id: item.approval_id,
        decision: "deny",
        args_hash: item.args_hash,
        note: "Denied from Fabushi Chrome extension popup",
      });
      if (resp.state) renderState(resp.state);
    });
    actions.appendChild(denyBtn);

    card.append(head, summary, actions);
    els.approvalsList.appendChild(card);
  }
}

function renderSharedTabs(state) {
  els.sharedTabsList.textContent = "";
  const tabs = Array.isArray(state.sharedTabs) ? state.sharedTabs : [];
  if (!state.shareEnabled) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Tab sharing is paused. Toggle Share Browser Tabs above to share public HTTP(S) tabs.";
    els.sharedTabsList.appendChild(li);
    return;
  }
  if (tabs.length === 0) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "No public HTTP(S) tabs currently open.";
    els.sharedTabsList.appendChild(li);
    return;
  }
  for (const tab of tabs) {
    const li = document.createElement("li");
    const title = document.createElement("span");
    title.className = "tab-title";
    title.textContent = tab.title || tab.url;
    const url = document.createElement("span");
    url.className = "tab-url";
    url.textContent = `#${tab.tab_id} · ${tab.url}`;
    li.append(title, url);
    els.sharedTabsList.appendChild(li);
  }
}

function renderState(state) {
  if (!state) return;
  renderStatusBadge(state);
  els.shareToggle.checked = Boolean(state.shareEnabled);
  els.shareHint.textContent = state.shareEnabled
    ? "Active — sharing sanitized public HTTP(S) tabs"
    : "Paused — no tab metadata shared";
  els.hostMeta.textContent = state.hostId
    ? `Host: ${state.hostId}`
    : state.wsUrl
    ? `Endpoint: ${state.wsUrl}`
    : "Host: not paired";
  els.tabCountMeta.textContent = `${state.sharedTabCount || 0} tab${state.sharedTabCount === 1 ? "" : "s"}`;

  if (state.lastError) {
    els.errorBanner.textContent = state.lastError;
    els.errorBanner.classList.remove("hidden");
  } else {
    els.errorBanner.classList.add("hidden");
    els.errorBanner.textContent = "";
  }

  if (state.wsUrl && !els.pairingWsUrl.value) {
    els.pairingWsUrl.value = state.wsUrl;
  }
  if (state.transportMode) {
    els.pairingMode.value = state.transportMode;
  }

  if (els.enableDebuggerBtn && els.debuggerHint) {
    const granted = Boolean(state.debuggerGranted);
    els.enableDebuggerBtn.textContent = granted ? "Debugger Enabled" : "Enable Debugger";
    els.enableDebuggerBtn.disabled = granted;
    els.debuggerHint.textContent = granted
      ? "Active — using isTrusted CDP input, silent background screenshots, JS dialog handling, and AXTree snapshots."
      : "Optional: enables isTrusted CDP input, silent background screenshots, JS dialog handling, and AXTree snapshots.";
  }

  renderApprovals(state.pendingApprovals);
  renderSharedTabs(state);
}

els.shareToggle.addEventListener("change", async () => {
  const resp = await sendBg({
    type: "popup:toggle_share",
    enabled: els.shareToggle.checked,
  });
  if (resp.state) renderState(resp.state);
});

if (els.enableDebuggerBtn) {
  els.enableDebuggerBtn.addEventListener("click", async () => {
    els.enableDebuggerBtn.disabled = true;
    try {
      const resp = await sendBg({ type: "popup:request_debugger" });
      if (resp.state) renderState(resp.state);
    } finally {
      if (!els.enableDebuggerBtn.textContent.includes("Enabled")) {
        els.enableDebuggerBtn.disabled = false;
      }
    }
  });
}

els.reconnectNativeBtn.addEventListener("click", async () => {
  els.reconnectNativeBtn.disabled = true;
  try {
    const resp = await sendBg({ type: "popup:reconnect_native" });
    if (resp.state) renderState(resp.state);
  } finally {
    els.reconnectNativeBtn.disabled = false;
  }
});

els.manualPairingForm.addEventListener("submit", async (evt) => {
  evt.preventDefault();
  const resp = await sendBg({
    type: "popup:save_manual_pairing",
    mode: els.pairingMode.value,
    wsUrl: els.pairingWsUrl.value.trim(),
    secret: els.pairingSecret.value.trim(),
  });
  els.pairingSecret.value = "";
  if (resp.state) {
    renderState(resp.state);
  }
  if (!resp.ok && resp.error) {
    els.errorBanner.textContent = resp.error;
    els.errorBanner.classList.remove("hidden");
  }
});

els.emergencyStopBtn.addEventListener("click", async () => {
  const resp = await sendBg({
    type: "popup:emergency_stop",
    reason: "Emergency stop clicked in Fabushi Chrome extension popup",
  });
  if (resp.state) renderState(resp.state);
});

chrome.runtime.onMessage.addListener((msg) => {
  if (msg && msg.type === "fabushi:state_updated" && msg.state) {
    renderState(msg.state);
  }
});

sendBg({ type: "popup:get_state" }).then((resp) => {
  if (resp && resp.state) {
    renderState(resp.state);
  }
});

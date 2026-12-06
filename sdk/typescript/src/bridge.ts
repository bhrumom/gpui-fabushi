/**
 * Fabushi Host Bridge (`fabushi.host.v1`) Client & Backward-Compatible Telegram.WebApp Shim
 *
 * Speaks `fabushi.host.v1` JSON-RPC across:
 *   - iOS WKWebView (`window.webkit.messageHandlers.fabushiHost`)
 *   - Android WebView (`window.FabushiNativeBridge`)
 *   - Browser / Chrome Extension / Desktop iframe (`window.parent.postMessage`)
 *   - Web Worker (`self.postMessage`)
 *   - In-memory transport for tests and local simulators
 */

import type { AiToolContribution, FabushiCapability, FabushiPlatform } from './manifest.ts';
import type { MiniAppThemeParams, MiniAppUiSchema } from './ui_schema.ts';

export const FABUSHI_HOST_PROTOCOL_V1 = 'fabushi.host.v1' as const;

export const CLOUD_STORAGE_LIMITS = {
  maxKeys: 1024,
  maxKeyBytes: 128,
  maxValueBytes: 4096,
  maxTotalBytes: 5 * 1024 * 1024,
} as const;

export const BRIDGE_ERROR_CODES = {
  INVALID_REQUEST: -32600,
  METHOD_NOT_FOUND: -32601,
  INVALID_PARAMS: -32602,
  INTERNAL_ERROR: -32603,
  PERMISSION_DENIED: -32001,
  APPROVAL_REQUIRED: -32002,
  CAPABILITY_UNSUPPORTED: -32003,
  NETWORK_BLOCKED: -32004,
  QUOTA_EXCEEDED: -32005,
  APP_QUARANTINED: -32006,
  INTEGRITY_FAILED: -32007,
  TIMEOUT: -32008,
  OFFLINE_UNAVAILABLE: -32009,
} as const;

export type BridgeErrorKind = keyof typeof BRIDGE_ERROR_CODES;
export type BridgeErrorCode = (typeof BRIDGE_ERROR_CODES)[BridgeErrorKind];

export type HostBridgeMethod =
  | 'host.getCapabilities'
  | 'host.getContext'
  | 'storage.local.get'
  | 'storage.local.set'
  | 'storage.local.remove'
  | 'storage.local.keys'
  | 'storage.sync.get'
  | 'storage.sync.set'
  | 'storage.sync.remove'
  | 'storage.sync.keys'
  | 'vault.get'
  | 'vault.set'
  | 'vault.delete'
  | 'net.fetch'
  | 'ui.toast'
  | 'ui.modal'
  | 'ui.setChrome'
  | 'ui.haptics'
  | 'ui.openExternal'
  | 'ui.close'
  | 'chat.sendCard'
  | 'chat.sendData'
  | 'ai.registerTools'
  | 'ai.unregisterTools'
  | 'ai.emitState'
  | 'workflow.trigger';

export type HostEventName =
  | 'host.themeChanged'
  | 'host.viewportChanged'
  | 'host.visibilityChanged'
  | 'host.takeoverChanged'
  | 'host.syncUpdated'
  | 'host.aiToolInvoke';

export interface HostBridgeRequest<TParams = Record<string, unknown>> {
  protocol: typeof FABUSHI_HOST_PROTOCOL_V1;
  id: string;
  appId: string;
  method: HostBridgeMethod | string;
  params: TParams;
}

export interface HostBridgeErrorBody {
  code: number;
  kind: BridgeErrorKind | string;
  message: string;
  details?: Record<string, unknown>;
}

export type HostBridgeResponse<TResult = unknown> =
  | {
      protocol: typeof FABUSHI_HOST_PROTOCOL_V1;
      id: string;
      ok: true;
      result: TResult;
    }
  | {
      protocol: typeof FABUSHI_HOST_PROTOCOL_V1;
      id: string;
      ok: false;
      error: HostBridgeErrorBody;
    };

export interface HostBridgeEvent<TPayload = Record<string, unknown>> {
  protocol: typeof FABUSHI_HOST_PROTOCOL_V1;
  event: HostEventName | string;
  payload: TPayload;
}

export interface HostCapabilitiesSnapshot {
  protocol: typeof FABUSHI_HOST_PROTOCOL_V1;
  hostApiVersion: string;
  platform: FabushiPlatform;
  offlineMode: boolean;
  grantedCapabilities: string[];
  unsupportedCapabilities: string[];
  allowedHosts: string[];
  aiToolsEnabled: boolean;
  takeoverActive: boolean;
  /** Optional legacy/shorthand aliases accepted when talking to minimal shims */
  offline?: boolean;
  supported?: string[];
  granted?: string[];
}

export interface HostContextSnapshot {
  appId: string;
  locale: string;
  colorScheme: 'light' | 'dark';
  theme: MiniAppThemeParams;
  chatId?: number;
  userId?: number;
  displayName?: string;
  initData?: string;
  offline: boolean;
}

export interface NetFetchParams {
  url: string;
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE' | 'HEAD' | string;
  headers?: Record<string, string>;
  body?: string;
  timeoutMs?: number;
}

export interface NetFetchResult {
  status: number;
  ok: boolean;
  headers: Record<string, string>;
  body: string;
}

export interface UiModalButton {
  id: string;
  text: string;
  type?: 'default' | 'ok' | 'close' | 'cancel' | 'destructive';
}

export interface UiChromeButtonParams {
  text?: string;
  color?: string;
  textColor?: string;
  isVisible?: boolean;
  isActive?: boolean;
  isProgressVisible?: boolean;
}

export interface UiSetChromeParams {
  title?: string;
  headerColor?: string;
  backgroundColor?: string;
  mainButton?: UiChromeButtonParams;
  secondaryButton?: UiChromeButtonParams;
  backButtonVisible?: boolean;
}

export interface HostBridgeTransport {
  readonly kind: 'wkwebview' | 'android' | 'postMessage' | 'worker' | 'memory';
  send(message: HostBridgeRequest | Record<string, unknown>): void;
  subscribe(listener: (incoming: unknown) => void): () => void;
}

export class FabushiBridgeError extends Error {
  readonly code: number;
  readonly kind: string;
  readonly details?: Record<string, unknown>;

  constructor(body: HostBridgeErrorBody) {
    super(body.message);
    this.name = 'FabushiBridgeError';
    this.code = body.code;
    this.kind = body.kind;
    if (body.details !== undefined) {
      this.details = body.details;
    }
  }

  isPermissionDenied(): boolean {
    return this.code === BRIDGE_ERROR_CODES.PERMISSION_DENIED || this.kind === 'PERMISSION_DENIED';
  }

  isUnsupported(): boolean {
    return this.code === BRIDGE_ERROR_CODES.CAPABILITY_UNSUPPORTED || this.kind === 'CAPABILITY_UNSUPPORTED';
  }

  isOfflineUnavailable(): boolean {
    return this.code === BRIDGE_ERROR_CODES.OFFLINE_UNAVAILABLE || this.kind === 'OFFLINE_UNAVAILABLE';
  }

  isRetryable(): boolean {
    return (
      this.code === BRIDGE_ERROR_CODES.TIMEOUT ||
      this.code === BRIDGE_ERROR_CODES.OFFLINE_UNAVAILABLE ||
      this.code === BRIDGE_ERROR_CODES.INTERNAL_ERROR
    );
  }
}

interface GlobalBridgeEnv {
  webkit?: {
    messageHandlers?: {
      fabushiHost?: {
        postMessage(msg: unknown): void;
      };
    };
  };
  FabushiNativeBridge?: {
    postMessage(jsonPayload: string): void;
  };
  parent?: {
    postMessage(msg: unknown, targetOrigin: string): void;
  };
  postMessage?: (msg: unknown) => void;
  addEventListener?: (type: string, listener: (ev: { data?: unknown; detail?: unknown }) => void) => void;
  removeEventListener?: (type: string, listener: (ev: { data?: unknown; detail?: unknown }) => void) => void;
  __fabushiHostReceive?: (raw: unknown) => void;
  Telegram?: {
    WebApp?: Record<string, unknown>;
  };
}

function parseIncomingEnvelope(raw: unknown): unknown {
  if (typeof raw === 'string') {
    try {
      return JSON.parse(raw);
    } catch {
      return null;
    }
  }
  return raw;
}

/**
 * Automatically detects the best available host transport across iOS WKWebView,
 * Android WebView, browser/extension iframe, and Web Worker environments.
 */
export function detectTransport(env: GlobalBridgeEnv = globalThis as unknown as GlobalBridgeEnv): HostBridgeTransport {
  const attachGlobalListener = (listener: (incoming: unknown) => void): (() => void) => {
    const prevReceive = env.__fabushiHostReceive;
    const handleRaw = (raw: unknown) => {
      const parsed = parseIncomingEnvelope(raw);
      if (parsed && typeof parsed === 'object') {
        listener(parsed);
      }
    };
    env.__fabushiHostReceive = (raw: unknown) => {
      handleRaw(raw);
      if (typeof prevReceive === 'function') {
        prevReceive(raw);
      }
    };
    const onMessage = (ev: { data?: unknown }) => handleRaw(ev.data);
    const onCustom = (ev: { detail?: unknown }) => handleRaw(ev.detail);
    env.addEventListener?.('message', onMessage);
    env.addEventListener?.('fabushi:hostMessage', onCustom);
    return () => {
      if (env.__fabushiHostReceive) {
        env.__fabushiHostReceive = prevReceive;
      }
      env.removeEventListener?.('message', onMessage);
      env.removeEventListener?.('fabushi:hostMessage', onCustom);
    };
  };

  // 1. iOS WKWebView (`webkit.messageHandlers.fabushiHost`)
  const iosHandler = env.webkit?.messageHandlers?.fabushiHost;
  if (iosHandler && typeof iosHandler.postMessage === 'function') {
    return {
      kind: 'wkwebview',
      send(message) {
        iosHandler.postMessage(message);
      },
      subscribe: attachGlobalListener,
    };
  }

  // 2. Android WebView (`window.FabushiNativeBridge.postMessage(jsonString)`)
  const androidBridge = env.FabushiNativeBridge;
  if (androidBridge && typeof androidBridge.postMessage === 'function') {
    return {
      kind: 'android',
      send(message) {
        androidBridge.postMessage(JSON.stringify(message));
      },
      subscribe: attachGlobalListener,
    };
  }

  // 3. Browser / Extension / Desktop iframe (`window.parent.postMessage`)
  if (env.parent && env.parent !== (env as unknown) && typeof env.parent.postMessage === 'function') {
    const parentWin = env.parent;
    return {
      kind: 'postMessage',
      send(message) {
        parentWin.postMessage(message, '*');
      },
      subscribe: attachGlobalListener,
    };
  }

  // 4. Web Worker (`self.postMessage`)
  if (typeof env.postMessage === 'function') {
    const workerPost = env.postMessage.bind(env);
    return {
      kind: 'worker',
      send(message) {
        workerPost(message);
      },
      subscribe: attachGlobalListener,
    };
  }

  throw new FabushiBridgeError({
    code: BRIDGE_ERROR_CODES.CAPABILITY_UNSUPPORTED,
    kind: 'CAPABILITY_UNSUPPORTED',
    message: 'No supported Fabushi host transport found in this runtime environment',
  });
}

export interface MemoryTransportHandle {
  transport: HostBridgeTransport;
  emitEvent(event: HostEventName | string, payload: Record<string, unknown>): void;
}

/**
 * Creates a deterministic in-memory transport for unit tests, Node CLI simulators,
 * and headless WASM/JS host runners.
 */
export function createMemoryTransport(
  handler: (req: HostBridgeRequest) => Promise<HostBridgeResponse> | HostBridgeResponse,
): MemoryTransportHandle {
  const listeners = new Set<(incoming: unknown) => void>();
  const deliver = (msg: unknown) => {
    for (const fn of listeners) {
      fn(msg);
    }
  };
  const transport: HostBridgeTransport = {
    kind: 'memory',
    send(message) {
      const req = message as HostBridgeRequest;
      Promise.resolve()
        .then(() => handler(req))
        .then((res) => deliver(res))
        .catch((err: unknown) => {
          deliver({
            protocol: FABUSHI_HOST_PROTOCOL_V1,
            id: req.id,
            ok: false,
            error: {
              code: BRIDGE_ERROR_CODES.INTERNAL_ERROR,
              kind: 'INTERNAL_ERROR',
              message: err instanceof Error ? err.message : String(err),
            },
          });
        });
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  return {
    transport,
    emitEvent(event, payload) {
      deliver({ protocol: FABUSHI_HOST_PROTOCOL_V1, event, payload });
    },
  };
}

export interface FabushiHostClientOptions {
  appId: string;
  transport?: HostBridgeTransport;
  timeoutMs?: number;
}

type EventListener = (payload: Record<string, unknown>) => void;
export type AiToolExecutor = (
  toolName: string,
  args: Record<string, unknown>,
) => Promise<unknown> | unknown;

const utf8ByteLength = (str: string): number => new TextEncoder().encode(str).byteLength;

function assertCloudStorageQuota(items: Record<string, string>): void {
  const entries = Object.entries(items);
  if (entries.length > CLOUD_STORAGE_LIMITS.maxKeys) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.QUOTA_EXCEEDED,
      kind: 'QUOTA_EXCEEDED',
      message: `storage.sync batch exceeds max ${CLOUD_STORAGE_LIMITS.maxKeys} keys`,
    });
  }
  let total = 0;
  for (const [k, v] of entries) {
    const kb = utf8ByteLength(k);
    const vb = utf8ByteLength(v);
    if (kb === 0 || kb > CLOUD_STORAGE_LIMITS.maxKeyBytes) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.QUOTA_EXCEEDED,
        kind: 'QUOTA_EXCEEDED',
        message: `storage.sync key "${k.slice(0, 32)}" exceeds ${CLOUD_STORAGE_LIMITS.maxKeyBytes}B limit`,
      });
    }
    if (vb > CLOUD_STORAGE_LIMITS.maxValueBytes) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.QUOTA_EXCEEDED,
        kind: 'QUOTA_EXCEEDED',
        message: `storage.sync value for "${k}" exceeds ${CLOUD_STORAGE_LIMITS.maxValueBytes}B limit`,
      });
    }
    total += kb + vb;
  }
  if (total > CLOUD_STORAGE_LIMITS.maxTotalBytes) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.QUOTA_EXCEEDED,
      kind: 'QUOTA_EXCEEDED',
      message: `storage.sync total payload exceeds ${CLOUD_STORAGE_LIMITS.maxTotalBytes}B limit`,
    });
  }
}

export class FabushiHostClient {
  readonly appId: string;
  readonly transport: HostBridgeTransport;
  private readonly timeoutMs: number;
  private seq = 0;
  private readonly pending = new Map<
    string,
    {
      resolve: (value: unknown) => void;
      reject: (reason: unknown) => void;
      timer: ReturnType<typeof setTimeout>;
    }
  >();
  private readonly eventListeners = new Map<string, Set<EventListener>>();
  private readonly aiToolHandlers = new Map<string, AiToolExecutor>();
  private cachedCapabilities: HostCapabilitiesSnapshot | null = null;
  private readonly unsubscribeTransport: () => void;

  readonly storage: {
    local: {
      get: (keys: string[]) => Promise<Record<string, string | null>>;
      set: (items: Record<string, string>) => Promise<{ updated: number }>;
      remove: (keys: string[]) => Promise<{ removed: number }>;
      keys: () => Promise<string[]>;
    };
    sync: {
      get: (keys: string[]) => Promise<Record<string, string | null>>;
      set: (items: Record<string, string>) => Promise<{ updated: number; revision?: number }>;
      remove: (keys: string[]) => Promise<{ removed: number; revision?: number }>;
      keys: () => Promise<string[]>;
    };
  };

  readonly vault: {
    get: (key: string) => Promise<string | null>;
    set: (key: string, value: string) => Promise<{ ok: boolean }>;
    delete: (key: string) => Promise<{ deleted: boolean }>;
  };

  readonly net: {
    fetch: (params: NetFetchParams) => Promise<NetFetchResult>;
  };

  readonly ui: {
    toast: (message: string, level?: 'info' | 'success' | 'warning' | 'error') => Promise<{ shown: boolean }>;
    modal: (params: {
      title: string;
      message: string;
      buttons?: UiModalButton[];
    }) => Promise<{ buttonId: string | null }>;
    setChrome: (params: UiSetChromeParams) => Promise<{ updated: boolean }>;
    haptics: (style: 'light' | 'medium' | 'heavy' | 'success' | 'warning' | 'error' | 'selection') => Promise<{ ok: boolean }>;
    openExternal: (url: string) => Promise<{ opened: boolean }>;
    close: () => Promise<{ closed: boolean }>;
  };

  readonly chat: {
    sendCard: (params: { chatId?: number; uiSchema: MiniAppUiSchema; text?: string }) => Promise<{ sent: boolean; messageId?: number }>;
    sendData: (data: string) => Promise<{ sent: boolean }>;
  };

  readonly ai: {
    registerTools: (tools: AiToolContribution[], executor?: AiToolExecutor) => Promise<{ registered: string[] }>;
    unregisterTools: (names: string[]) => Promise<{ unregistered: string[] }>;
    emitState: (state: Record<string, unknown>) => Promise<{ updated: boolean }>;
  };

  readonly workflow: {
    trigger: (workflowId: string, inputs?: Record<string, unknown>) => Promise<{ runId: string; status: string }>;
  };

  constructor(options: FabushiHostClientOptions) {
    this.appId = options.appId;
    this.transport = options.transport ?? detectTransport();
    this.timeoutMs = options.timeoutMs ?? 15_000;
    this.unsubscribeTransport = this.transport.subscribe((incoming) => this.handleIncoming(incoming));

    this.storage = {
      local: {
        get: async (keys) => {
          const res = await this.call<{ items: Record<string, string | null> }>('storage.local.get', { keys });
          return res.items;
        },
        set: (items) => this.call('storage.local.set', { items }),
        remove: (keys) => this.call('storage.local.remove', { keys }),
        keys: async () => {
          const res = await this.call<{ keys: string[] }>('storage.local.keys', {});
          return res.keys;
        },
      },
      sync: {
        get: async (keys) => {
          const res = await this.call<{ items: Record<string, string | null> }>('storage.sync.get', { keys });
          return res.items;
        },
        set: (items) => {
          assertCloudStorageQuota(items);
          return this.call('storage.sync.set', { items });
        },
        remove: (keys) => this.call('storage.sync.remove', { keys }),
        keys: async () => {
          const res = await this.call<{ keys: string[] }>('storage.sync.keys', {});
          return res.keys;
        },
      },
    };

    this.vault = {
      get: async (key) => {
        const res = await this.call<{ value: string | null }>('vault.get', { key });
        return res.value ?? null;
      },
      set: (key, value) => this.call('vault.set', { key, value }),
      delete: (key) => this.call('vault.delete', { key }),
    };

    this.net = {
      fetch: (params) => this.call<NetFetchResult>('net.fetch', { ...params }),
    };

    this.ui = {
      toast: (message, level = 'info') => this.call('ui.toast', { message, level }),
      modal: (params) => this.call('ui.modal', params),
      setChrome: (params) => this.call('ui.setChrome', { ...params }),
      haptics: (style) => this.call('ui.haptics', { style }),
      openExternal: (url) => this.call('ui.openExternal', { url }),
      close: () => this.call('ui.close', {}),
    };

    this.chat = {
      sendCard: (params) => this.call('chat.sendCard', params),
      sendData: (data) => this.call('chat.sendData', { data }),
    };

    this.ai = {
      registerTools: async (tools, executor) => {
        if (executor) {
          for (const tool of tools) {
            this.aiToolHandlers.set(tool.name, executor);
          }
        }
        return this.call<{ registered: string[] }>('ai.registerTools', { tools });
      },
      unregisterTools: async (names) => {
        for (const name of names) {
          this.aiToolHandlers.delete(name);
        }
        return this.call<{ unregistered: string[] }>('ai.unregisterTools', { names });
      },
      emitState: (state) => this.call('ai.emitState', { state }),
    };

    this.workflow = {
      trigger: (workflowId, inputs = {}) => this.call('workflow.trigger', { workflowId, inputs }),
    };
  }

  dispose(): void {
    this.unsubscribeTransport();
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(
        new FabushiBridgeError({
          code: BRIDGE_ERROR_CODES.INTERNAL_ERROR,
          kind: 'INTERNAL_ERROR',
          message: 'FabushiHostClient disposed before response arrived',
        }),
      );
    }
    this.pending.clear();
    this.eventListeners.clear();
    this.aiToolHandlers.clear();
  }

  call<TResult = unknown>(
    method: HostBridgeMethod | string,
    params: Record<string, unknown> = {},
  ): Promise<TResult> {
    const id = `rpc_${++this.seq}_${Date.now().toString(36)}`;
    const req: HostBridgeRequest = {
      protocol: FABUSHI_HOST_PROTOCOL_V1,
      id,
      appId: this.appId,
      method,
      params,
    };

    return new Promise<TResult>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(
          new FabushiBridgeError({
            code: BRIDGE_ERROR_CODES.TIMEOUT,
            kind: 'TIMEOUT',
            message: `Host bridge request "${method}" (${id}) timed out after ${this.timeoutMs}ms`,
          }),
        );
      }, this.timeoutMs);

      this.pending.set(id, {
        resolve: resolve as (v: unknown) => void,
        reject,
        timer,
      });

      try {
        this.transport.send(req);
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(
          err instanceof FabushiBridgeError
            ? err
            : new FabushiBridgeError({
                code: BRIDGE_ERROR_CODES.INTERNAL_ERROR,
                kind: 'INTERNAL_ERROR',
                message: err instanceof Error ? err.message : String(err),
              }),
        );
      }
    });
  }

  async getCapabilities(forceRefresh = false): Promise<HostCapabilitiesSnapshot> {
    if (!forceRefresh && this.cachedCapabilities) {
      return this.cachedCapabilities;
    }
    const snap = await this.call<HostCapabilitiesSnapshot>('host.getCapabilities', {});
    this.cachedCapabilities = snap;
    return snap;
  }

  async hasCapability(capability: FabushiCapability | string): Promise<boolean> {
    const caps = await this.getCapabilities();
    const grantedList = caps.grantedCapabilities ?? caps.granted ?? [];
    const unsupportedList = caps.unsupportedCapabilities ?? [];
    if (unsupportedList.includes(capability)) return false;
    if (caps.supported && !caps.supported.includes(capability)) return false;
    return grantedList.includes(capability);
  }

  /**
   * Graceful capability degradation helper.
   *
   * Executes `fn` if the host both supports and grants `capability`; otherwise
   * runs `fallback` cleanly. Also catches `-32003 CAPABILITY_UNSUPPORTED`,
   * `-32001 PERMISSION_DENIED`, and `-32009 OFFLINE_UNAVAILABLE` at call time.
   */
  async withCapability<T>(
    capability: FabushiCapability | string,
    fn: () => Promise<T>,
    fallback: (reason: string) => Promise<T> | T,
  ): Promise<T> {
    const allowed = await this.hasCapability(capability);
    if (!allowed) {
      return fallback(`Capability "${capability}" is not granted or supported on this host`);
    }
    try {
      return await fn();
    } catch (err) {
      if (
        err instanceof FabushiBridgeError &&
        (err.isUnsupported() || err.isPermissionDenied() || err.isOfflineUnavailable())
      ) {
        return fallback(err.message);
      }
      throw err;
    }
  }

  getContext(): Promise<HostContextSnapshot> {
    return this.call<HostContextSnapshot>('host.getContext', {});
  }

  on(event: HostEventName | string, listener: EventListener): () => void {
    let set = this.eventListeners.get(event);
    if (!set) {
      set = new Set();
      this.eventListeners.set(event, set);
    }
    set.add(listener);
    return () => this.off(event, listener);
  }

  off(event: HostEventName | string, listener: EventListener): void {
    this.eventListeners.get(event)?.delete(listener);
  }

  private handleIncoming(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as Record<string, unknown>;
    if (msg.protocol !== FABUSHI_HOST_PROTOCOL_V1) return;

    // 1. Response to pending RPC
    if (typeof msg.id === 'string' && typeof msg.ok === 'boolean') {
      const pending = this.pending.get(msg.id);
      if (!pending) return;
      clearTimeout(pending.timer);
      this.pending.delete(msg.id);
      if (msg.ok) {
        pending.resolve(msg.result);
      } else {
        const errObj = (msg.error ?? {
          code: BRIDGE_ERROR_CODES.INTERNAL_ERROR,
          kind: 'INTERNAL_ERROR',
          message: 'Unknown host bridge error',
        }) as HostBridgeErrorBody;
        pending.reject(new FabushiBridgeError(errObj));
      }
      return;
    }

    // 2. Host -> App Event
    if (typeof msg.event === 'string') {
      const payload =
        msg.payload && typeof msg.payload === 'object' ? (msg.payload as Record<string, unknown>) : {};
      if (msg.event === 'host.aiToolInvoke') {
        void this.handleAiToolInvoke(payload);
      }
      const set = this.eventListeners.get(msg.event);
      if (set) {
        for (const fn of [...set]) {
          try {
            fn(payload);
          } catch {
            // Isolate user listener errors
          }
        }
      }
    }
  }

  private async handleAiToolInvoke(payload: Record<string, unknown>): Promise<void> {
    const callId = typeof payload.callId === 'string' ? payload.callId : undefined;
    const toolName = typeof payload.toolName === 'string' ? payload.toolName : '';
    const args =
      payload.arguments && typeof payload.arguments === 'object'
        ? (payload.arguments as Record<string, unknown>)
        : {};
    const executor = this.aiToolHandlers.get(toolName);
    if (!executor || !callId) return;
    try {
      const output = await executor(toolName, args);
      await this.ai.emitState({
        __aiToolResult: { callId, toolName, ok: true, output },
      });
    } catch (err) {
      await this.ai.emitState({
        __aiToolResult: {
          callId,
          toolName,
          ok: false,
          error: err instanceof Error ? err.message : String(err),
        },
      });
    }
  }
}

export interface TelegramWebAppShim {
  readonly _fabushiShim: true;
  version: string;
  platform: string;
  colorScheme: 'light' | 'dark';
  themeParams: MiniAppThemeParams;
  initData: string;
  isExpanded: boolean;
  ready(): void;
  expand(): void;
  close(): void;
  sendData(data: string): void;
  setHeaderColor(color: string): void;
  setBackgroundColor(color: string): void;
  openLink(url: string): void;
  showAlert(message: string, cb?: () => void): void;
  showConfirm(message: string, cb?: (confirmed: boolean) => void): void;
  showPopup(
    params: { title?: string; message: string; buttons?: UiModalButton[] },
    cb?: (buttonId: string | null) => void,
  ): void;
  onEvent(eventType: string, handler: (data?: unknown) => void): void;
  offEvent(eventType: string, handler: (data?: unknown) => void): void;
  MainButton: {
    text: string;
    color: string;
    textColor: string;
    isVisible: boolean;
    isActive: boolean;
    isProgressVisible: boolean;
    setText(text: string): unknown;
    show(): unknown;
    hide(): unknown;
    enable(): unknown;
    disable(): unknown;
    showProgress(): unknown;
    hideProgress(): unknown;
    onClick(fn: () => void): unknown;
    offClick(fn: () => void): unknown;
    _fireClick(): void;
  };
  SecondaryButton: {
    text: string;
    color: string;
    textColor: string;
    isVisible: boolean;
    isActive: boolean;
    isProgressVisible: boolean;
    setText(text: string): unknown;
    show(): unknown;
    hide(): unknown;
    enable(): unknown;
    disable(): unknown;
    showProgress(): unknown;
    hideProgress(): unknown;
    onClick(fn: () => void): unknown;
    offClick(fn: () => void): unknown;
    _fireClick(): void;
  };
  BackButton: {
    isVisible: boolean;
    show(): unknown;
    hide(): unknown;
    onClick(fn: () => void): unknown;
    offClick(fn: () => void): unknown;
    _fireClick(): void;
  };
  HapticFeedback: {
    impactOccurred(style: 'light' | 'medium' | 'heavy'): void;
    notificationOccurred(type: 'error' | 'success' | 'warning'): void;
    selectionChanged(): void;
  };
  CloudStorage: {
    setItem(key: string, value: string, cb?: (err: Error | null, stored?: boolean) => void): void;
    getItem(key: string, cb: (err: Error | null, value?: string) => void): void;
    getItems(keys: string[], cb: (err: Error | null, values?: Record<string, string>) => void): void;
    removeItem(key: string, cb?: (err: Error | null, removed?: boolean) => void): void;
    removeItems(keys: string[], cb?: (err: Error | null, removed?: boolean) => void): void;
    getKeys(cb: (err: Error | null, keys?: string[]) => void): void;
  };
}

/**
 * Installs a backward-compatible `window.Telegram.WebApp` facade backed by
 * `FabushiHostClient` (`fabushi.host.v1`), so existing Telegram Mini Apps run
 * seamlessly offline and cross-platform on Fabushi without code rewrites.
 */
export function installTelegramWebAppShim(
  client: FabushiHostClient,
  targetGlobal: GlobalBridgeEnv = globalThis as unknown as GlobalBridgeEnv,
): TelegramWebAppShim {
  const tgEventListeners = new Map<string, Set<(data?: unknown) => void>>();
  const emitTg = (name: string, data?: unknown) => {
    const set = tgEventListeners.get(name);
    if (!set) return;
    for (const fn of [...set]) {
      try {
        fn(data);
      } catch {
        // ignore listener failure
      }
    }
  };

  const makeButton = (kind: 'mainButton' | 'secondaryButton') => {
    const clicks = new Set<() => void>();
    const btn = {
      text: kind === 'mainButton' ? 'Continue' : 'Cancel',
      color: kind === 'mainButton' ? '#2481cc' : '#f3f4f6',
      textColor: kind === 'mainButton' ? '#ffffff' : '#111827',
      isVisible: false,
      isActive: true,
      isProgressVisible: false,
      _sync() {
        void client.ui
          .setChrome({
            [kind]: {
              text: btn.text,
              color: btn.color,
              textColor: btn.textColor,
              isVisible: btn.isVisible,
              isActive: btn.isActive,
              isProgressVisible: btn.isProgressVisible,
            },
          })
          .catch(() => {});
      },
      setText(text: string) {
        btn.text = text;
        btn._sync();
        return btn;
      },
      show() {
        btn.isVisible = true;
        btn._sync();
        return btn;
      },
      hide() {
        btn.isVisible = false;
        btn._sync();
        return btn;
      },
      enable() {
        btn.isActive = true;
        btn._sync();
        return btn;
      },
      disable() {
        btn.isActive = false;
        btn._sync();
        return btn;
      },
      showProgress() {
        btn.isProgressVisible = true;
        btn._sync();
        return btn;
      },
      hideProgress() {
        btn.isProgressVisible = false;
        btn._sync();
        return btn;
      },
      onClick(fn: () => void) {
        clicks.add(fn);
        return btn;
      },
      offClick(fn: () => void) {
        clicks.delete(fn);
        return btn;
      },
      _fireClick() {
        for (const fn of [...clicks]) fn();
      },
    };
    return btn;
  };

  const mainButton = makeButton('mainButton');
  const secondaryButton = makeButton('secondaryButton');
  const backClicks = new Set<() => void>();
  const backButton = {
    isVisible: false,
    show() {
      backButton.isVisible = true;
      void client.ui.setChrome({ backButtonVisible: true }).catch(() => {});
      return backButton;
    },
    hide() {
      backButton.isVisible = false;
      void client.ui.setChrome({ backButtonVisible: false }).catch(() => {});
      return backButton;
    },
    onClick(fn: () => void) {
      backClicks.add(fn);
      return backButton;
    },
    offClick(fn: () => void) {
      backClicks.delete(fn);
      return backButton;
    },
    _fireClick() {
      for (const fn of [...backClicks]) fn();
    },
  };

  const shim: TelegramWebAppShim = {
    _fabushiShim: true,
    version: '8.0',
    platform: 'fabushi',
    colorScheme: 'light',
    themeParams: {
      bg_color: '#ffffff',
      secondary_bg_color: '#f4f5f7',
      text_color: '#111827',
      hint_color: '#6b7280',
      button_color: '#2481cc',
      button_text_color: '#ffffff',
    },
    initData: '',
    isExpanded: true,
    ready() {
      void client
        .getContext()
        .then((ctx) => {
          shim.colorScheme = ctx.colorScheme;
          shim.themeParams = ctx.theme;
          if (ctx.initData) shim.initData = ctx.initData;
          emitTg('themeChanged', ctx.theme);
        })
        .catch(() => {});
    },
    expand() {
      shim.isExpanded = true;
    },
    close() {
      void client.ui.close().catch(() => {});
    },
    sendData(data: string) {
      void client.chat.sendData(String(data)).catch(() => {});
    },
    setHeaderColor(color: string) {
      void client.ui.setChrome({ headerColor: color }).catch(() => {});
    },
    setBackgroundColor(color: string) {
      void client.ui.setChrome({ backgroundColor: color }).catch(() => {});
    },
    openLink(url: string) {
      void client.ui.openExternal(url).catch(() => {});
    },
    showAlert(message: string, cb?: () => void) {
      void client.ui
        .modal({ title: 'Alert', message, buttons: [{ id: 'ok', text: 'OK', type: 'ok' }] })
        .then(() => cb?.())
        .catch(() => cb?.());
    },
    showConfirm(message: string, cb?: (confirmed: boolean) => void) {
      void client.ui
        .modal({
          title: 'Confirm',
          message,
          buttons: [
            { id: 'ok', text: 'OK', type: 'ok' },
            { id: 'cancel', text: 'Cancel', type: 'cancel' },
          ],
        })
        .then((res) => cb?.(res.buttonId === 'ok'))
        .catch(() => cb?.(false));
    },
    showPopup(params, cb) {
      void client.ui
        .modal({
          title: params.title ?? 'Fabushi',
          message: params.message,
          buttons: params.buttons,
        })
        .then((res) => cb?.(res.buttonId))
        .catch(() => cb?.(null));
    },
    onEvent(eventType, handler) {
      let set = tgEventListeners.get(eventType);
      if (!set) {
        set = new Set();
        tgEventListeners.set(eventType, set);
      }
      set.add(handler);
    },
    offEvent(eventType, handler) {
      tgEventListeners.get(eventType)?.delete(handler);
    },
    MainButton: mainButton,
    SecondaryButton: secondaryButton,
    BackButton: backButton,
    HapticFeedback: {
      impactOccurred(style) {
        void client.ui.haptics(style).catch(() => {});
      },
      notificationOccurred(type) {
        void client.ui.haptics(type).catch(() => {});
      },
      selectionChanged() {
        void client.ui.haptics('selection').catch(() => {});
      },
    },
    CloudStorage: {
      setItem(key, value, cb) {
        client.storage.sync
          .set({ [key]: value })
          .then(() => cb?.(null, true))
          .catch((err) => cb?.(err instanceof Error ? err : new Error(String(err)), false));
      },
      getItem(key, cb) {
        client.storage.sync
          .get([key])
          .then((map) => cb(null, map[key] ?? ''))
          .catch((err) => cb(err instanceof Error ? err : new Error(String(err))));
      },
      getItems(keys, cb) {
        client.storage.sync
          .get(keys)
          .then((map) => {
            const out: Record<string, string> = {};
            for (const k of keys) out[k] = map[k] ?? '';
            cb(null, out);
          })
          .catch((err) => cb(err instanceof Error ? err : new Error(String(err))));
      },
      removeItem(key, cb) {
        client.storage.sync
          .remove([key])
          .then(() => cb?.(null, true))
          .catch((err) => cb?.(err instanceof Error ? err : new Error(String(err)), false));
      },
      removeItems(keys, cb) {
        client.storage.sync
          .remove(keys)
          .then(() => cb?.(null, true))
          .catch((err) => cb?.(err instanceof Error ? err : new Error(String(err)), false));
      },
      getKeys(cb) {
        client.storage.sync
          .keys()
          .then((keys) => cb(null, keys))
          .catch((err) => cb(err instanceof Error ? err : new Error(String(err))));
      },
    },
  };

  client.on('host.themeChanged', (payload) => {
    if (payload.colorScheme === 'light' || payload.colorScheme === 'dark') {
      shim.colorScheme = payload.colorScheme;
    }
    if (payload.theme && typeof payload.theme === 'object') {
      shim.themeParams = { ...shim.themeParams, ...(payload.theme as Partial<MiniAppThemeParams>) };
    }
    emitTg('themeChanged', payload);
  });

  client.on('host.viewportChanged', (payload) => {
    emitTg('viewportChanged', payload);
  });

  if (!targetGlobal.Telegram) {
    targetGlobal.Telegram = {};
  }
  targetGlobal.Telegram.WebApp = shim as unknown as Record<string, unknown>;
  return shim;
}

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
  AUTH_CANCELLED: -32010,
  SCOPE_DENIED: -32011,
  PAYMENT_CANCELLED: -32012,
  PAYMENT_FAILED: -32013,
  COMPLIANCE_BLOCKED: -32014,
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
  | 'workflow.trigger'
  | 'auth.getInitData'
  | 'auth.login'
  | 'auth.requestScope'
  | 'auth.getScopes'
  | 'payments.requestPayment'
  | 'payments.getOrderStatus'
  | 'payments.requestSubscription'
  | 'payments.getEntitlement';

export const HOST_EVENT_STATE_INVALIDATED = 'host.stateInvalidated' as const;

export type HostEventName =
  | 'host.themeChanged'
  | 'host.viewportChanged'
  | 'host.visibilityChanged'
  | 'host.takeoverChanged'
  | 'host.syncUpdated'
  | 'host.stateInvalidated'
  | 'host.aiToolInvoke'
  | 'host.invoiceClosed'
  | 'host.authScopeChanged';

export interface StateInvalidatedEventPayload {
  appId?: string;
  mutatedKeys?: string[];
  tool?: string;
  updatedAtMs?: number;
  [key: string]: unknown;
}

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
  paymentsAuthorized?: boolean;
  grantedIdentityCapabilities?: string[];
}

export const CANONICAL_MINIAPP_SCOPES = [
  'openid',
  'profile',
  'email',
  'phone',
  'write_to_pm',
] as const;
export type MiniAppAuthScope = (typeof CANONICAL_MINIAPP_SCOPES)[number];

export const MINIAPP_PAYMENT_RAILS = ['stars', 'alipay', 'wechat', 'stripe'] as const;
export type MiniAppPaymentRail = (typeof MINIAPP_PAYMENT_RAILS)[number];

export const MINIAPP_GOODS_TYPES = ['digital', 'physical', 'service'] as const;
export type MiniAppGoodsType = (typeof MINIAPP_GOODS_TYPES)[number];

export const MINIAPP_ORDER_STATUSES = [
  'created',
  'pending_pay',
  'pre_checkout',
  'paid',
  'refunding',
  'refunded',
  'partially_refunded',
  'closed',
  'expired',
] as const;
export type MiniAppOrderStatus = (typeof MINIAPP_ORDER_STATUSES)[number];

export type InvoiceClosedStatus = 'paid' | 'cancelled' | 'failed' | 'pending';

export interface AuthInitDataResult {
  initData: string;
  idToken: string;
  openId: string;
  unionId?: string | null;
  appId: string;
  authDate: number;
  expiresAt: number;
  scopes: MiniAppAuthScope[];
}

export interface AuthLoginParams {
  codeChallenge?: string;
  codeChallengeMethod?: 'S256';
  state?: string;
}

export interface AuthLoginResult {
  code: string;
  expiresIn: number;
  state?: string | null;
  appId: string;
}

export interface AuthRequestScopeParams {
  scopes: MiniAppAuthScope[];
  reason?: string;
}

export interface AuthScopesResult {
  appId?: string;
  grantedScopes: MiniAppAuthScope[];
  deniedScopes?: MiniAppAuthScope[];
}

export interface RequestPaymentParams {
  payToken: string;
  preferredRail?: MiniAppPaymentRail;
}

export interface PaymentOrderResult {
  orderId: string;
  status: MiniAppOrderStatus | string;
  rail?: MiniAppPaymentRail | string;
  currency: string;
  amountMinor: number;
  paidAtMs?: number | null;
  receiptId?: string | null;
  checkoutUrl?: string | null;
  qrCodeUrl?: string | null;
  clientSecret?: string | null;
  orderString?: string | null;
  subscriptionId?: string | null;
}

export interface PaymentOrderStatusResult {
  orderId: string;
  appId?: string;
  merchantId?: string;
  merchantName?: string;
  appName?: string;
  status: MiniAppOrderStatus | string;
  goodsType?: MiniAppGoodsType | string;
  currency: string;
  amountMinor: number;
  rail?: MiniAppPaymentRail | string | null;
  allowedRails?: MiniAppPaymentRail[];
  buyerStarsBalance?: number | null;
  paidAtMs?: number | null;
  receiptId?: string | null;
  refundedMinor?: number;
}

export interface PaymentEntitlementResult {
  appId: string;
  entitled: boolean;
  entitlementKind: 'free' | 'owner' | 'purchased' | 'subscription' | 'trial' | string;
  openId?: string | null;
  planId?: string | null;
  orderId?: string | null;
  deviceId?: string | null;
  entitlementToken?: string | null;
  issuedAt?: number;
  expiresAt?: number;
  subscriptionExpiresAt?: number | null;
  pricingModel?: string | null;
  offlineVerified?: boolean;
  reason?: string;
}

export interface InvoiceClosedEventPayload {
  orderId?: string;
  url?: string;
  slug?: string;
  status: InvoiceClosedStatus;
  rail?: MiniAppPaymentRail | string;
  receiptId?: string | null;
}

export interface AuthScopeChangedEventPayload {
  appId: string;
  grantedScopes: MiniAppAuthScope[];
  revokedScopes?: MiniAppAuthScope[];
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

  isApprovalRequired(): boolean {
    return this.code === BRIDGE_ERROR_CODES.APPROVAL_REQUIRED || this.kind === 'APPROVAL_REQUIRED';
  }

  isUnsupported(): boolean {
    return this.code === BRIDGE_ERROR_CODES.CAPABILITY_UNSUPPORTED || this.kind === 'CAPABILITY_UNSUPPORTED';
  }

  isOfflineUnavailable(): boolean {
    return this.code === BRIDGE_ERROR_CODES.OFFLINE_UNAVAILABLE || this.kind === 'OFFLINE_UNAVAILABLE';
  }

  isAuthCancelled(): boolean {
    return this.code === BRIDGE_ERROR_CODES.AUTH_CANCELLED || this.kind === 'AUTH_CANCELLED';
  }

  isScopeDenied(): boolean {
    return this.code === BRIDGE_ERROR_CODES.SCOPE_DENIED || this.kind === 'SCOPE_DENIED';
  }

  isPaymentCancelled(): boolean {
    return this.code === BRIDGE_ERROR_CODES.PAYMENT_CANCELLED || this.kind === 'PAYMENT_CANCELLED';
  }

  isPaymentFailed(): boolean {
    return this.code === BRIDGE_ERROR_CODES.PAYMENT_FAILED || this.kind === 'PAYMENT_FAILED';
  }

  isComplianceBlocked(): boolean {
    return this.code === BRIDGE_ERROR_CODES.COMPLIANCE_BLOCKED || this.kind === 'COMPLIANCE_BLOCKED';
  }

  isRetryable(): boolean {
    return (
      this.code === BRIDGE_ERROR_CODES.TIMEOUT ||
      this.code === BRIDGE_ERROR_CODES.OFFLINE_UNAVAILABLE ||
      this.code === BRIDGE_ERROR_CODES.INTERNAL_ERROR
    );
  }
}

export interface WebMcpFileAttachment {
  file_name: string;
  mime_type: string;
  size_bytes: number;
  sha256?: string;
  encoding: 'base64' | 'utf8' | 'metadata_only' | 'host_handle';
  content_base64?: string | null;
  text_preview?: string | null;
  inline_content_available: boolean;
  handle_id?: number;
  streaming_handle_available?: boolean;
}

export interface WebMcpToolDescriptor {
  name: string;
  title?: string;
  description: string;
  inputSchema: Record<string, unknown>;
  annotations?: Record<string, unknown>;
  execute: (args: Record<string, unknown>) => Promise<unknown> | unknown;
}

export interface WebMcpRegistryLike {
  modelContext?: WebMcpRegistryLike;
  registerTool?: (tool: WebMcpToolDescriptor) => void;
  unregisterTool?: (name: string) => void;
  reportStatus?: (state: Record<string, unknown>) => void;
  setStateProvider?: (provider: () => Record<string, unknown>) => void;
  notifyReady?: () => void;
}

export interface FileInputElementLike {
  tagName?: string;
  type?: string;
  files: unknown;
  dispatchEvent(event: Event): boolean;
}

export interface AttachFilesEnv {
  document?: {
    querySelector(selector: string): unknown;
  };
  DataTransfer?: new () => {
    items: { add(file: File): void };
    files: unknown;
  };
  Event?: typeof Event;
}

function decodeBase64Strict(raw: string): Uint8Array {
  const clean = raw.replace(/\s+/g, '');
  if (clean.length === 0) return new Uint8Array(0);
  if (clean.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(clean)) {
    throw new Error('Invalid base64 file content encoding');
  }
  const binary = atob(clean);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function sanitizeAttachmentFileName(raw: string): string {
  const stripped = raw.replace(/[\x00-\x1f\x7f]/g, '').trim();
  if (!stripped) return '';
  const parts = stripped.split(/[\\/]+/).filter(Boolean);
  const base = parts.length > 0 ? (parts[parts.length - 1] ?? stripped) : stripped;
  return base.trim().slice(0, 255);
}

/**
 * Decodes a host-injected `WebMcpFileAttachment` into raw bytes.
 * Fails closed if inline bytes are unavailable (`metadata_only`).
 */
export function attachmentToBytes(att: WebMcpFileAttachment): Uint8Array {
  if (typeof att.content_base64 === 'string' && att.content_base64.trim().length > 0) {
    return decodeBase64Strict(att.content_base64);
  }
  if (att.inline_content_available && typeof att.text_preview === 'string') {
    return new TextEncoder().encode(att.text_preview);
  }
  throw new Error(
    `Inline file bytes unavailable for "${att.file_name || 'attachment'}" (encoding=${att.encoding}, size=${att.size_bytes})`,
  );
}

/**
 * Converts a `WebMcpFileAttachment` into a standard Web `File` instance
 * ready for `<input type="file">`, `FormData`, or WASM ingestion.
 */
export function attachmentToFile(att: WebMcpFileAttachment): File {
  const bytes = attachmentToBytes(att);
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const fileName = sanitizeAttachmentFileName(att.file_name) || 'attachment';
  const mimeType = (att.mime_type || '').trim() || 'application/octet-stream';
  return new File([copy], fileName, { type: mimeType });
}

function normalizeRawAttachment(raw: Record<string, unknown>): WebMcpFileAttachment | null {
  const rawName =
    typeof raw.file_name === 'string'
      ? raw.file_name
      : typeof raw.fileName === 'string'
        ? raw.fileName
        : typeof raw.name === 'string'
          ? raw.name
          : '';
  const fileName = sanitizeAttachmentFileName(rawName);
  const contentBase64 =
    typeof raw.content_base64 === 'string'
      ? raw.content_base64
      : typeof raw.contentBase64 === 'string'
        ? raw.contentBase64
        : null;
  const textPreview =
    typeof raw.text_preview === 'string'
      ? raw.text_preview
      : typeof raw.textPreview === 'string'
        ? raw.textPreview
        : null;
  if (!fileName && !contentBase64 && textPreview === null) {
    return null;
  }
  const mimeType =
    typeof raw.mime_type === 'string' && raw.mime_type.trim()
      ? raw.mime_type.trim()
      : typeof raw.mimeType === 'string' && raw.mimeType.trim()
        ? raw.mimeType.trim()
        : textPreview !== null && !contentBase64
          ? 'text/plain; charset=utf-8'
          : 'application/octet-stream';
  const rawHandleId =
    typeof raw.handle_id === 'number' && Number.isInteger(raw.handle_id) && raw.handle_id > 0
      ? raw.handle_id
      : typeof raw.handleId === 'number' && Number.isInteger(raw.handleId) && raw.handleId > 0
        ? raw.handleId
        : undefined;
  const rawEnc = typeof raw.encoding === 'string' ? raw.encoding : '';
  const encoding: 'base64' | 'utf8' | 'metadata_only' | 'host_handle' =
    rawEnc === 'base64' || rawEnc === 'utf8' || rawEnc === 'metadata_only' || rawEnc === 'host_handle'
      ? rawEnc
      : rawHandleId !== undefined
        ? 'host_handle'
        : contentBase64
          ? 'base64'
          : textPreview !== null
            ? 'utf8'
            : 'metadata_only';
  const inlineAvailable =
    typeof raw.inline_content_available === 'boolean'
      ? raw.inline_content_available
      : encoding !== 'metadata_only' && encoding !== 'host_handle' && (Boolean(contentBase64) || textPreview !== null);
  const streamingHandleAvailable =
    typeof raw.streaming_handle_available === 'boolean'
      ? raw.streaming_handle_available
      : rawHandleId !== undefined;
  const explicitSize =
    typeof raw.size_bytes === 'number' && Number.isFinite(raw.size_bytes) && raw.size_bytes >= 0
      ? Math.round(raw.size_bytes)
      : typeof raw.sizeBytes === 'number' && Number.isFinite(raw.sizeBytes) && raw.sizeBytes >= 0
        ? Math.round(raw.sizeBytes)
        : null;
  let sizeBytes = explicitSize ?? 0;
  if (explicitSize === null) {
    if (contentBase64) {
      sizeBytes = decodeBase64Strict(contentBase64).byteLength;
    } else if (textPreview !== null) {
      sizeBytes = new TextEncoder().encode(textPreview).byteLength;
    }
  }
  const sha256 = typeof raw.sha256 === 'string' && raw.sha256.trim() ? raw.sha256.trim() : undefined;
  return {
    file_name: fileName || 'attachment',
    mime_type: mimeType,
    size_bytes: sizeBytes,
    ...(sha256 ? { sha256 } : {}),
    encoding,
    content_base64: contentBase64,
    text_preview: textPreview,
    inline_content_available: inlineAvailable,
    ...(rawHandleId !== undefined ? { handle_id: rawHandleId, streaming_handle_available: streamingHandleAvailable } : {}),
  };
}

/**
 * Extracts normalized `WebMcpFileAttachment` items from WebMCP tool arguments:
 * supports host-injected `_fabushi_files`, `files`/`file` attachment objects,
 * and top-level inline `file_name` + (`file_base64` | `file_text` | `file_size_bytes`).
 */
export function extractWebMcpFiles(
  args: Record<string, unknown> | null | undefined,
): WebMcpFileAttachment[] {
  if (!args || typeof args !== 'object') return [];
  const out: WebMcpFileAttachment[] = [];

  const pushArray = (list: unknown) => {
    if (!Array.isArray(list)) return;
    for (const item of list) {
      if (item && typeof item === 'object' && !Array.isArray(item)) {
        const norm = normalizeRawAttachment(item as Record<string, unknown>);
        if (norm) out.push(norm);
      }
    }
  };

  if (Array.isArray(args._fabushi_files) && args._fabushi_files.length > 0) {
    pushArray(args._fabushi_files);
    return out;
  }
  if (Array.isArray(args.files) && args.files.length > 0) {
    pushArray(args.files);
    if (out.length > 0) return out;
  }
  if (args.file && typeof args.file === 'object' && !Array.isArray(args.file)) {
    const norm = normalizeRawAttachment(args.file as Record<string, unknown>);
    if (norm) return [norm];
  }

  const rawName =
    typeof args.file_name === 'string'
      ? args.file_name
      : typeof args.fileName === 'string'
        ? args.fileName
        : '';
  const rawBase64 =
    typeof args.file_base64 === 'string'
      ? args.file_base64
      : typeof args.fileBase64 === 'string'
        ? args.fileBase64
        : null;
  const rawText =
    typeof args.file_text === 'string'
      ? args.file_text
      : typeof args.fileText === 'string'
        ? args.fileText
        : null;
  const rawMime =
    typeof args.file_mime_type === 'string'
      ? args.file_mime_type
      : typeof args.fileMimeType === 'string'
        ? args.fileMimeType
        : typeof args.mime_type === 'string'
          ? args.mime_type
          : typeof args.mimeType === 'string'
            ? args.mimeType
            : '';
  const rawSize =
    typeof args.file_size_bytes === 'number'
      ? args.file_size_bytes
      : typeof args.fileSizeBytes === 'number'
        ? args.fileSizeBytes
        : null;

  if (rawBase64 !== null && rawBase64.trim() !== '') {
    const bytes = decodeBase64Strict(rawBase64);
    const fileName = sanitizeAttachmentFileName(rawName) || 'attachment.bin';
    return [
      {
        file_name: fileName,
        mime_type: rawMime.trim() || 'application/octet-stream',
        size_bytes: bytes.byteLength,
        encoding: 'base64',
        content_base64: rawBase64.replace(/\s+/g, ''),
        text_preview: null,
        inline_content_available: true,
      },
    ];
  }
  if (rawText !== null) {
    const bytes = new TextEncoder().encode(rawText);
    const fileName = sanitizeAttachmentFileName(rawName) || 'custom_file.txt';
    return [
      {
        file_name: fileName,
        mime_type: rawMime.trim() || 'text/plain; charset=utf-8',
        size_bytes: bytes.byteLength,
        encoding: 'utf8',
        content_base64: null,
        text_preview: rawText,
        inline_content_available: true,
      },
    ];
  }
  if (rawName.trim() !== '' && rawSize !== null && Number.isFinite(rawSize) && rawSize >= 0) {
    return [
      {
        file_name: sanitizeAttachmentFileName(rawName) || 'local_file',
        mime_type: rawMime.trim() || 'application/octet-stream',
        size_bytes: Math.round(rawSize),
        encoding: 'metadata_only',
        content_base64: null,
        text_preview: null,
        inline_content_available: false,
      },
    ];
  }
  return [];
}

/**
 * Populates an `<input type="file">` element programmatically via `DataTransfer`
 * and dispatches real `input` + `change` events without opening an OS File Picker.
 */
export function attachFilesToInput(
  selectorOrEl: string | FileInputElementLike | null | undefined,
  files: ReadonlyArray<WebMcpFileAttachment | File>,
  env?: AttachFilesEnv,
): File[] {
  const g = globalThis as unknown as AttachFilesEnv;
  const doc = env?.document ?? g.document;
  const el: FileInputElementLike | null =
    typeof selectorOrEl === 'string'
      ? ((doc?.querySelector(selectorOrEl) as FileInputElementLike | null) ?? null)
      : (selectorOrEl ?? null);

  if (!el) {
    throw new Error(
      typeof selectorOrEl === 'string'
        ? `File input element not found for selector "${selectorOrEl}"`
        : 'Target file input element is null or undefined',
    );
  }
  if (el.tagName && el.tagName.toUpperCase() === 'INPUT' && el.type && el.type.toLowerCase() !== 'file') {
    throw new Error(`Target input element has type="${el.type}", expected type="file"`);
  }
  if (!files || files.length === 0) {
    throw new Error('At least one file attachment is required');
  }

  const converted: File[] = files.map((item) =>
    typeof File !== 'undefined' && item instanceof File
      ? item
      : attachmentToFile(item as WebMcpFileAttachment),
  );

  const DataTransferCtor = env?.DataTransfer ?? g.DataTransfer;
  if (typeof DataTransferCtor !== 'function') {
    throw new Error('DataTransfer API is unavailable in this runtime environment');
  }
  const dt = new DataTransferCtor();
  for (const file of converted) {
    dt.items.add(file);
  }
  el.files = dt.files;

  const EventCtor = env?.Event ?? g.Event ?? Event;
  el.dispatchEvent(new EventCtor('input', { bubbles: true }));
  el.dispatchEvent(new EventCtor('change', { bubbles: true }));
  return converted;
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
  __FABUSHI_WEBMCP_OBSERVE_HOST_RPC__?: (msg: unknown) => void;
  Telegram?: {
    WebApp?: Record<string, unknown>;
  };
  TelegramWebviewProxy?: {
    postEvent(eventType: string, eventData?: string): void;
  };
  FabushiMiniApp?: WebMcpRegistryLike;
  navigator?: {
    modelContext?: WebMcpRegistryLike;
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
        const liveHandler = env.webkit?.messageHandlers?.fabushiHost ?? iosHandler;
        liveHandler.postMessage(message);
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
  /** Optional global runtime object override (defaults to `globalThis`) used for WebMCP mirroring. */
  globalEnv?: GlobalBridgeEnv;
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

const MINIAPP_SCOPE_SET: ReadonlySet<string> = new Set(CANONICAL_MINIAPP_SCOPES);
const MINIAPP_RAIL_SET: ReadonlySet<string> = new Set(MINIAPP_PAYMENT_RAILS);

function normalizeAuthLoginParams(params?: AuthLoginParams): Record<string, unknown> {
  if (!params) return {};
  const out: Record<string, unknown> = {};
  if (params.codeChallenge !== undefined) {
    const challenge = String(params.codeChallenge).trim();
    if (!challenge || challenge.length > 256) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: 'auth.login codeChallenge must be a non-empty string (<= 256 chars)',
      });
    }
    const method = params.codeChallengeMethod ?? 'S256';
    if (method !== 'S256') {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: `Unsupported PKCE codeChallengeMethod "${String(method)}" (expected "S256")`,
      });
    }
    out.codeChallenge = challenge;
    out.codeChallengeMethod = method;
  } else if (params.codeChallengeMethod !== undefined) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
      kind: 'INVALID_PARAMS',
      message: 'auth.login codeChallengeMethod requires a matching codeChallenge',
    });
  }
  if (params.state !== undefined) {
    const state = String(params.state).trim();
    if (state.length > 256) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: 'auth.login state must be <= 256 chars',
      });
    }
    if (state.length > 0) {
      out.state = state;
    }
  }
  return out;
}

function normalizeAuthScopeParams(scopes: MiniAppAuthScope[], reason?: string): Record<string, unknown> {
  if (!Array.isArray(scopes) || scopes.length === 0) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
      kind: 'INVALID_PARAMS',
      message: 'auth.requestScope requires at least one canonical scope',
    });
  }
  const uniqueScopes: MiniAppAuthScope[] = [];
  const seen = new Set<string>();
  for (const rawScope of scopes) {
    if (typeof rawScope !== 'string' || !MINIAPP_SCOPE_SET.has(rawScope)) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: `Unknown MiniApp auth scope "${String(rawScope)}"`,
      });
    }
    if (!seen.has(rawScope)) {
      seen.add(rawScope);
      uniqueScopes.push(rawScope as MiniAppAuthScope);
    }
  }
  const out: Record<string, unknown> = { scopes: uniqueScopes };
  if (reason !== undefined) {
    const trimmed = String(reason).trim();
    if (trimmed.length > 256) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: 'auth.requestScope reason must be <= 256 chars',
      });
    }
    if (trimmed.length > 0) {
      out.reason = trimmed;
    }
  }
  return out;
}

function normalizePaymentRequestParams(params: RequestPaymentParams): Record<string, unknown> {
  const payToken = typeof params?.payToken === 'string' ? params.payToken.trim() : '';
  if (!payToken || payToken.length > 4096) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
      kind: 'INVALID_PARAMS',
      message: 'payments request requires a non-empty signed payToken (<= 4096 chars)',
    });
  }
  // Security boundary: allowlist ONLY payToken and optional preferredRail.
  // Never forward untrusted amount/currency/balance/approval overrides to host.
  const out: Record<string, unknown> = { payToken };
  if (params.preferredRail !== undefined) {
    if (typeof params.preferredRail !== 'string' || !MINIAPP_RAIL_SET.has(params.preferredRail)) {
      throw new FabushiBridgeError({
        code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
        kind: 'INVALID_PARAMS',
        message: `Unsupported preferredRail "${String(params.preferredRail)}"`,
      });
    }
    out.preferredRail = params.preferredRail;
  }
  return out;
}

function normalizeOrderId(orderId: string): string {
  const trimmed = typeof orderId === 'string' ? orderId.trim() : '';
  if (!trimmed || trimmed.length > 128) {
    throw new FabushiBridgeError({
      code: BRIDGE_ERROR_CODES.INVALID_PARAMS,
      kind: 'INVALID_PARAMS',
      message: 'payments.getOrderStatus requires a non-empty orderId (<= 128 chars)',
    });
  }
  return trimmed;
}

export class FabushiHostClient {
  readonly appId: string;
  readonly transport: HostBridgeTransport;
  private readonly timeoutMs: number;
  private readonly globalEnv: GlobalBridgeEnv;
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
  private readonly mirroredWebMcpTools = new Set<string>();
  private lastEmittedState: Record<string, unknown> = {};
  private webMcpStateProviderAttached = false;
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

  readonly auth: {
    getInitData: () => Promise<AuthInitDataResult>;
    login: (params?: AuthLoginParams) => Promise<AuthLoginResult>;
    requestScope: (scopes: MiniAppAuthScope[], reason?: string) => Promise<AuthScopesResult>;
    getScopes: () => Promise<AuthScopesResult>;
  };

  readonly payments: {
    requestPayment: (params: RequestPaymentParams) => Promise<PaymentOrderResult>;
    getOrderStatus: (orderId: string) => Promise<PaymentOrderStatusResult>;
    requestSubscription: (params: RequestPaymentParams) => Promise<PaymentOrderResult>;
    getEntitlement: (deviceId?: string) => Promise<PaymentEntitlementResult>;
  };

  constructor(options: FabushiHostClientOptions) {
    this.appId = options.appId;
    this.globalEnv = options.globalEnv ?? (globalThis as unknown as GlobalBridgeEnv);
    this.transport = options.transport ?? detectTransport(this.globalEnv);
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
        this.mirrorRegisterToolsToWebMcp(tools, executor);
        return this.call<{ registered: string[] }>('ai.registerTools', { tools });
      },
      unregisterTools: async (names) => {
        for (const name of names) {
          this.aiToolHandlers.delete(name);
        }
        this.mirrorUnregisterToolsFromWebMcp(names);
        return this.call<{ unregistered: string[] }>('ai.unregisterTools', { names });
      },
      emitState: (state) => {
        this.mirrorStateToWebMcp(state);
        return this.call('ai.emitState', { state });
      },
    };

    this.workflow = {
      trigger: (workflowId, inputs = {}) => this.call('workflow.trigger', { workflowId, inputs }),
    };

    this.auth = {
      getInitData: () => this.call<AuthInitDataResult>('auth.getInitData', {}),
      login: async (params) => this.call<AuthLoginResult>('auth.login', normalizeAuthLoginParams(params)),
      requestScope: async (scopes, reason) =>
        this.call<AuthScopesResult>('auth.requestScope', normalizeAuthScopeParams(scopes, reason)),
      getScopes: () => this.call<AuthScopesResult>('auth.getScopes', {}),
    };

    this.payments = {
      requestPayment: async (params) =>
        this.call<PaymentOrderResult>('payments.requestPayment', normalizePaymentRequestParams(params)),
      getOrderStatus: async (orderId) =>
        this.call<PaymentOrderStatusResult>('payments.getOrderStatus', { orderId: normalizeOrderId(orderId) }),
      requestSubscription: async (params) =>
        this.call<PaymentOrderResult>('payments.requestSubscription', normalizePaymentRequestParams(params)),
      getEntitlement: async (deviceId) =>
        this.call<PaymentEntitlementResult>(
          'payments.getEntitlement',
          deviceId && deviceId.trim() ? { deviceId: deviceId.trim() } : {},
        ),
    };
  }

  private resolveWebMcpRegistries(): WebMcpRegistryLike[] {
    const out: WebMcpRegistryLike[] = [];
    const seen = new Set<WebMcpRegistryLike>();
    const add = (candidate: WebMcpRegistryLike | undefined) => {
      if (!candidate || typeof candidate !== 'object') return;
      const target =
        candidate.modelContext && typeof candidate.modelContext === 'object'
          ? candidate.modelContext
          : candidate;
      if (seen.has(target)) return;
      if (
        typeof target.registerTool === 'function' ||
        typeof target.unregisterTool === 'function' ||
        typeof target.reportStatus === 'function'
      ) {
        seen.add(target);
        out.push(target);
      }
    };
    add(this.globalEnv.FabushiMiniApp);
    add(this.globalEnv.navigator?.modelContext);
    return out;
  }

  private mirrorRegisterToolsToWebMcp(tools: AiToolContribution[], executor?: AiToolExecutor): void {
    const registries = this.resolveWebMcpRegistries();
    if (registries.length === 0) return;
    let mirroredAny = false;
    for (const reg of registries) {
      if (typeof reg.registerTool !== 'function') continue;
      if (!this.webMcpStateProviderAttached && typeof reg.setStateProvider === 'function') {
        this.webMcpStateProviderAttached = true;
        reg.setStateProvider(() => ({ appId: this.appId, ...this.lastEmittedState }));
      }
      for (const tool of tools) {
        const handler = executor ?? this.aiToolHandlers.get(tool.name);
        if (!handler) continue;
        this.mirroredWebMcpTools.add(tool.name);
        mirroredAny = true;
        reg.registerTool({
          name: tool.name,
          description: tool.description,
          inputSchema: tool.inputSchema,
          annotations: {
            requires_approval: tool.requiresApproval ? 'always' : 'never',
            destructiveHint: tool.riskLevel === 'high' || tool.riskLevel === 'critical',
          },
          execute: (args) =>
            handler(tool.name, args && typeof args === 'object' ? args : {}),
        });
      }
      if (mirroredAny && typeof reg.notifyReady === 'function') {
        try {
          reg.notifyReady();
        } catch {
          // Isolate bridge hook failures
        }
      }
    }
  }

  private mirrorUnregisterToolsFromWebMcp(names: string[]): void {
    const registries = this.resolveWebMcpRegistries();
    for (const name of names) {
      this.mirroredWebMcpTools.delete(name);
      for (const reg of registries) {
        if (typeof reg.unregisterTool === 'function') {
          try {
            reg.unregisterTool(name);
          } catch {
            // Isolate bridge hook failures
          }
        }
      }
    }
  }

  private mirrorStateToWebMcp(state: Record<string, unknown>): void {
    if (!state || typeof state !== 'object') return;
    const keys = Object.keys(state);
    if (keys.length === 1 && keys[0] === '__aiToolResult') {
      return;
    }
    const publicState: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(state)) {
      if (k !== '__aiToolResult') {
        publicState[k] = v;
      }
    }
    this.lastEmittedState = { ...this.lastEmittedState, ...publicState };
    const registries = this.resolveWebMcpRegistries();
    for (const reg of registries) {
      if (!this.webMcpStateProviderAttached && typeof reg.setStateProvider === 'function') {
        this.webMcpStateProviderAttached = true;
        reg.setStateProvider(() => ({ appId: this.appId, ...this.lastEmittedState }));
      }
      if (typeof reg.reportStatus === 'function') {
        try {
          reg.reportStatus(publicState);
        } catch {
          // Isolate bridge hook failures
        }
      }
    }
  }

  dispose(): void {
    this.unsubscribeTransport();
    if (this.mirroredWebMcpTools.size > 0) {
      this.mirrorUnregisterToolsFromWebMcp([...this.mirroredWebMcpTools]);
    }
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
        try {
          this.globalEnv.__FABUSHI_WEBMCP_OBSERVE_HOST_RPC__?.(req);
        } catch {
          // Isolate WebMCP observer hook failures
        }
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

  /**
   * Subscribes to `host.stateInvalidated` emitted whenever headless WASM execution
   * mutates shared app storage, so a live WebView can re-hydrate without losing focus.
   */
  onStateInvalidated(listener: (payload: StateInvalidatedEventPayload) => void): () => void {
    return this.on(HOST_EVENT_STATE_INVALIDATED, (payload) => {
      listener(payload as StateInvalidatedEventPayload);
    });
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
    const toolName =
      typeof payload.toolName === 'string'
        ? payload.toolName
        : typeof payload.name === 'string'
          ? payload.name
          : typeof payload.tool === 'string'
            ? payload.tool
            : '';
    const rawArgs = payload.arguments ?? payload.args ?? payload.params;
    const args =
      rawArgs && typeof rawArgs === 'object' && !Array.isArray(rawArgs)
        ? (rawArgs as Record<string, unknown>)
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

export { FabushiHostClient as FabushiHostBridge };

function normalizeInvoiceStatus(rawStatus: unknown): InvoiceClosedStatus {
  const s = typeof rawStatus === 'string' ? rawStatus.trim().toLowerCase() : '';
  if (s === 'paid') return 'paid';
  if (s === 'cancelled' || s === 'canceled' || s === 'closed' || s === 'expired') return 'cancelled';
  if (s === 'pending' || s === 'pending_pay' || s === 'pre_checkout' || s === 'created') return 'pending';
  return 'failed';
}

function parseInvoiceTarget(urlOrToken: string): {
  payToken: string;
  preferredRail?: MiniAppPaymentRail;
} {
  const trimmed = typeof urlOrToken === 'string' ? urlOrToken.trim() : '';
  if (!trimmed) {
    return { payToken: '' };
  }
  if (trimmed.includes('://')) {
    try {
      const parsed = new URL(trimmed);
      const tokenParam =
        parsed.searchParams.get('pay_token') ??
        parsed.searchParams.get('payToken') ??
        parsed.searchParams.get('token');
      const railParam =
        parsed.searchParams.get('preferred_rail') ??
        parsed.searchParams.get('preferredRail') ??
        parsed.searchParams.get('rail');
      const preferredRail =
        railParam && MINIAPP_RAIL_SET.has(railParam.toLowerCase())
          ? (railParam.toLowerCase() as MiniAppPaymentRail)
          : undefined;
      if (tokenParam && tokenParam.trim()) {
        return preferredRail
          ? { payToken: tokenParam.trim(), preferredRail }
          : { payToken: tokenParam.trim() };
      }
      return preferredRail ? { payToken: trimmed, preferredRail } : { payToken: trimmed };
    } catch {
      return { payToken: trimmed };
    }
  }
  return { payToken: trimmed };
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
  openInvoice(urlOrToken: string, cb?: (status: InvoiceClosedStatus) => void): void;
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
  const pendingInvoiceCallbacks = new Map<string, Set<(status: InvoiceClosedStatus) => void>>();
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
    openInvoice(urlOrToken: string, cb?: (status: InvoiceClosedStatus) => void) {
      const target = parseInvoiceTarget(urlOrToken);
      if (!target.payToken) {
        const failedPayload: InvoiceClosedEventPayload = { url: urlOrToken, status: 'failed' };
        cb?.('failed');
        emitTg('invoiceClosed', failedPayload);
        return;
      }

      let settled = false;
      const finish = (status: InvoiceClosedStatus, extra?: { orderId?: string; rail?: string; receiptId?: string | null }) => {
        if (settled) return;
        settled = true;
        if (cb) {
          pendingInvoiceCallbacks.get(urlOrToken)?.delete(cb);
          try {
            cb(status);
          } catch {
            // ignore callback failure
          }
        }
        const payload: InvoiceClosedEventPayload = {
          url: urlOrToken,
          status,
          ...(extra?.orderId ? { orderId: extra.orderId } : {}),
          ...(extra?.rail ? { rail: extra.rail } : {}),
          ...(extra?.receiptId !== undefined ? { receiptId: extra.receiptId } : {}),
        };
        emitTg('invoiceClosed', payload);
      };

      void client.payments
        .requestPayment(target)
        .then((res) => {
          const status = normalizeInvoiceStatus(res.status);
          finish(status, {
            ...(res.orderId ? { orderId: res.orderId } : {}),
            ...(res.rail ? { rail: String(res.rail) } : {}),
            ...(res.receiptId !== undefined ? { receiptId: res.receiptId } : {}),
          });
        })
        .catch((err: unknown) => {
          if (
            err instanceof FabushiBridgeError &&
            err.code === BRIDGE_ERROR_CODES.METHOD_NOT_FOUND &&
            typeof targetGlobal.TelegramWebviewProxy?.postEvent === 'function'
          ) {
            if (cb) {
              let set = pendingInvoiceCallbacks.get(urlOrToken);
              if (!set) {
                set = new Set();
                pendingInvoiceCallbacks.set(urlOrToken, set);
              }
              set.add((status) => {
                settled = true;
                cb(status);
              });
            }
            targetGlobal.TelegramWebviewProxy.postEvent(
              'web_app_open_invoice',
              JSON.stringify({ slug: target.payToken, url: urlOrToken }),
            );
            return;
          }
          const status: InvoiceClosedStatus =
            err instanceof FabushiBridgeError && err.isPaymentCancelled() ? 'cancelled' : 'failed';
          finish(status);
        });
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

  client.on('host.invoiceClosed', (payload) => {
    const status = normalizeInvoiceStatus(payload.status);
    const url =
      typeof payload.url === 'string'
        ? payload.url
        : typeof payload.slug === 'string'
          ? payload.slug
          : '';
    const orderId = typeof payload.orderId === 'string' ? payload.orderId : undefined;
    const rail = typeof payload.rail === 'string' ? payload.rail : undefined;
    const receiptId =
      typeof payload.receiptId === 'string' || payload.receiptId === null
        ? payload.receiptId
        : undefined;
    const normalized: InvoiceClosedEventPayload = {
      url,
      status,
      ...(orderId ? { orderId } : {}),
      ...(rail ? { rail } : {}),
      ...(receiptId !== undefined ? { receiptId } : {}),
    };
    if (url) {
      const cbs = pendingInvoiceCallbacks.get(url);
      if (cbs) {
        pendingInvoiceCallbacks.delete(url);
        for (const fn of [...cbs]) {
          try {
            fn(status);
          } catch {
            // ignore callback failure
          }
        }
      }
    }
    emitTg('invoiceClosed', normalized);
  });

  client.on('host.authScopeChanged', (payload) => {
    emitTg('authScopeChanged', payload);
  });

  if (!targetGlobal.Telegram) {
    targetGlobal.Telegram = {};
  }
  targetGlobal.Telegram.WebApp = shim as unknown as Record<string, unknown>;
  return shim;
}

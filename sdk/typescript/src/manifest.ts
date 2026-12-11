/**
 * Fabushi Installable Mini-App Manifest (`fabushi.app/v1`)
 *
 * Canonical types, strict runtime validation, SemVer & capability negotiation,
 * and Permission Diff Gate calculation aligned 1:1 with `fabushi_harness::apps`.
 */

export const FABUSHI_APP_SCHEMA_V1 = 'fabushi.app/v1' as const;
export const FABUSHI_DEFAULT_HOST_API_VERSION = '1.0.0' as const;

export const TRUST_TIERS = ['official', 'verified', 'community', 'localDev'] as const;
export type TrustTier = (typeof TRUST_TIERS)[number];

export const TRUST_TIER_RANK: Readonly<Record<TrustTier, number>> = {
  official: 4,
  verified: 3,
  community: 2,
  localDev: 1,
};

export const FABUSHI_PLATFORMS = ['desktop', 'ios', 'android', 'web', 'extension'] as const;
export type FabushiPlatform = (typeof FABUSHI_PLATFORMS)[number];

export const CANONICAL_CAPABILITIES = [
  'identity.read',
  'identity.profile',
  'identity.email',
  'identity.phone',
  'theme.read',
  'ui.toast',
  'ui.modal',
  'ui.chrome',
  'ui.haptics',
  'ui.openExternal',
  'storage.local',
  'storage.sync',
  'vault.secrets',
  'net.fetch',
  'chat.readContext',
  'chat.sendCard',
  'chat.sendMessage',
  'ai.tools',
  'ai.invoke',
  'workflow.trigger',
  'clipboard.read',
  'clipboard.write',
  'media.camera',
  'media.microphone',
  'device.location',
  'payments',
] as const;

export const CANONICAL_APP_CAPABILITIES = CANONICAL_CAPABILITIES;

export const HIGH_RISK_CAPABILITIES = [
  'payments',
  'identity.email',
  'identity.phone',
  'chat.sendMessage',
  'workflow.trigger',
  'ui.openExternal',
] as const;

export type FabushiCapability = (typeof CANONICAL_CAPABILITIES)[number];
export type HighRiskCapability = (typeof HIGH_RISK_CAPABILITIES)[number];

export const APP_DISTRIBUTION_KINDS = ['fappBundle', 'hostedUrl'] as const;
export type AppDistributionKind = (typeof APP_DISTRIBUTION_KINDS)[number];

export const HOSTED_WEB_OWNERSHIP_MODES = ['thirdPartyDirectory', 'verifiedDomainOwner'] as const;
export type HostedWebOwnershipMode = (typeof HOSTED_WEB_OWNERSHIP_MODES)[number];

export const HOSTED_WEB_BRIDGE_MODES = ['none', 'compatReadOnly'] as const;
export type HostedWebBridgeMode = (typeof HOSTED_WEB_BRIDGE_MODES)[number];

export const APP_SOURCE_TRACKS = ['thirdPartyUrl', 'botCoCreated', 'sdkUploaded'] as const;
export type AppSourceTrack = (typeof APP_SOURCE_TRACKS)[number];

export const AI_TOOL_EXECUTION_MODES = ['auto', 'wasm_only', 'web_mcp_only'] as const;
export type AiToolExecutionMode = (typeof AI_TOOL_EXECUTION_MODES)[number] | 'wasmOnly' | 'webMcpOnly';

const CAPABILITY_SET: ReadonlySet<string> = new Set(CANONICAL_CAPABILITIES);
const PLATFORM_SET: ReadonlySet<string> = new Set(FABUSHI_PLATFORMS);
const TRUST_TIER_SET: ReadonlySet<string> = new Set(TRUST_TIERS);
const RISK_LEVEL_SET: ReadonlySet<string> = new Set(['low', 'medium', 'high', 'critical']);
const EXECUTION_MODE_SET: ReadonlySet<string> = new Set([
  ...AI_TOOL_EXECUTION_MODES,
  'wasmOnly',
  'webMcpOnly',
]);
const DISTRIBUTION_KIND_SET: ReadonlySet<string> = new Set(APP_DISTRIBUTION_KINDS);
const OWNERSHIP_MODE_SET: ReadonlySet<string> = new Set(HOSTED_WEB_OWNERSHIP_MODES);
const BRIDGE_MODE_SET: ReadonlySet<string> = new Set(HOSTED_WEB_BRIDGE_MODES);
const SOURCE_TRACK_SET: ReadonlySet<string> = new Set(APP_SOURCE_TRACKS);

export const APP_ID_REGEX =
  /^[a-z](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/;
export const APP_SLUG_REGEX = /^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$/;
export const SEMVER_REGEX =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
export const SLASH_COMMAND_REGEX = /^\/?[a-z][a-z0-9_-]{0,31}$/;

export interface AppAuthorSpec {
  name: string;
  url?: string;
  publicKeyId?: string;
}

export interface AppLocalizationEntry {
  name?: string;
  description?: string;
}

export interface AppEntrySpec {
  logicWasm?: string;
  uiSchema?: string;
  webDir?: string;
  webIndex?: string;
  fallbackWebUrl?: string;
}

export interface AppCapabilitiesSpec {
  required: FabushiCapability[];
  optional: FabushiCapability[];
}

export interface AppNetworkPolicy {
  allowHosts: string[];
  allowSubdomains?: boolean;
  allowLocalhost?: boolean;
}

export interface NavRailContribution {
  id: string;
  title: string;
  icon: string;
  order?: number;
}

export interface SlashCommandContribution {
  command: string;
  description: string;
  argsHint?: string;
  handler: string;
}

export interface MessageCardContribution {
  cardType: string;
  title: string;
  schemaPath?: string;
}

export interface ContextInspectorContribution {
  id: string;
  title: string;
  schemaPath?: string;
}

export interface FloatingPipContribution {
  enabled: boolean;
  defaultWidth?: number;
  defaultHeight?: number;
}

export interface AiToolContribution {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  outputSchema: Record<string, unknown>;
  riskLevel: 'low' | 'medium' | 'high' | 'critical';
  requiresApproval: boolean;
  requiresUi?: boolean;
  executionMode?: AiToolExecutionMode;
}

export interface SkillContribution {
  slug: string;
  path: string;
}

export interface WorkflowContribution {
  id: string;
  path: string;
}

export interface HookContribution {
  event: string;
  handler: string;
}

export interface AppContributions {
  navRail?: NavRailContribution[];
  slashCommands?: SlashCommandContribution[];
  messageCards?: MessageCardContribution[];
  contextInspector?: ContextInspectorContribution[];
  floatingPip?: FloatingPipContribution;
  aiTools?: AiToolContribution[];
  skills?: SkillContribution[];
  workflows?: WorkflowContribution[];
  hooks?: HookContribution[];
}

export interface AppCompatSpec {
  botUsername?: string;
  shortName?: string;
  peerTypes?: string[];
}

export interface HostedWebEmbeddability {
  xFrameOptions?: string;
  cspFrameAncestors?: string;
  prefersNativeWebview?: boolean;
  viewportResponsive?: boolean;
}

export interface HostedWebAppSpec {
  launchUrl: string;
  canonicalOrigin: string;
  allowedNavOrigins: string[];
  ownershipMode?: HostedWebOwnershipMode;
  attributionText: string;
  iconUrl?: string;
  coverImageUrl?: string;
  themeColor?: string;
  pwaManifestUrl?: string;
  embeddability?: HostedWebEmbeddability;
  bridgeInjection?: HostedWebBridgeMode;
}

export interface AppReviewBadgeSpec {
  rubricVersion: string;
  overallScore: number;
  reviewedAt: string;
  reviewerModel?: string;
}

export const APP_SOURCE_VISIBILITIES = ['closed', 'inspectOnly', 'open'] as const;
export type AppSourceVisibility = (typeof APP_SOURCE_VISIBILITIES)[number];

export interface AppSourcePolicySpec {
  visibility: AppSourceVisibility;
  allowAiRead?: boolean;
  allowAiDerive?: boolean;
  requireAttribution?: boolean;
}

export const APP_PRICING_MODELS = ['free', 'oneTime', 'subscription', 'freemium'] as const;
export type AppPricingModel = (typeof APP_PRICING_MODELS)[number];

export interface AppMonetizationSpec {
  pricingModel: AppPricingModel;
  priceMinor?: number;
  currency?: string;
  subscriptionPeriodSecs?: number;
  requireEntitlementForDownload?: boolean;
  requireEntitlementForLaunch?: boolean;
  entitlementLeaseSecs?: number;
}

export interface AppStoreListingSpec {
  tagline?: string;
  tags?: string[];
  screenshots?: string[];
  releaseNotes?: string;
  privacyDisclosure?: string;
  sourceTrack?: AppSourceTrack;
  reviewBadge?: AppReviewBadgeSpec;
  repositoryUrl?: string;
  allowRemix?: boolean;
}

export interface FabushiAppManifestV1 {
  schema: typeof FABUSHI_APP_SCHEMA_V1;
  id: string;
  slug: string;
  name: string;
  version: string;
  description: string;
  author: AppAuthorSpec;
  license?: string;
  icon?: string;
  iconEmoji?: string;
  category: string;
  trustTier: TrustTier;
  minHostApi: string;
  targetHostApi: string;
  platforms: FabushiPlatform[];
  i18n?: Record<string, AppLocalizationEntry>;
  entry: AppEntrySpec;
  capabilities: AppCapabilitiesSpec;
  network: AppNetworkPolicy;
  contributions: AppContributions;
  compat?: AppCompatSpec;
  distributionKind?: AppDistributionKind;
  hostedWeb?: HostedWebAppSpec;
  listing?: AppStoreListingSpec;
  sourcePolicy?: AppSourcePolicySpec;
  monetization?: AppMonetizationSpec;
}

export interface TrustTierChange {
  from: TrustTier;
  to: TrustTier;
  downgraded: boolean;
}

export interface PermissionDiffReport {
  appId: string;
  fromVersion: string;
  toVersion: string;
  addedRequired: FabushiCapability[];
  addedOptional: FabushiCapability[];
  removedCapabilities: FabushiCapability[];
  addedHosts: string[];
  removedHosts: string[];
  trustTierChanged?: TrustTierChange;
  requiresUserApproval: boolean;
}

export interface HostCapabilityProfile {
  hostApiVersion: string;
  platform: FabushiPlatform;
  supportedCapabilities: readonly string[];
  grantedCapabilities?: readonly string[];
}

export interface NegotiatedCapabilities {
  compatible: boolean;
  reason?: string;
  hostApiVersion: string;
  granted: FabushiCapability[];
  missingRequired: FabushiCapability[];
  missingOptional: FabushiCapability[];
}

export interface InstalledAppDesiredState {
  appId: string;
  version: string;
  enabled: boolean;
  pinnedNavRail: boolean;
  grantedCapabilities: string[];
  trustTier: TrustTier;
  updatedAtMs: number;
  deleted: boolean;
}

export interface InstalledAppsStateResponse {
  revision: number;
  updatedAt: string;
  apps: InstalledAppDesiredState[];
}

export interface AppSyncEntry {
  key: string;
  value?: string;
  deleted: boolean;
  revision: number;
  updatedAtMs: number;
  deviceId: string;
}

export interface AppSyncDeltaBatch {
  appId: string;
  baseRevision: number;
  headRevision: number;
  entries: AppSyncEntry[];
}

export interface AppCatalogVersionSummary {
  version: string;
  sha256: string;
  sizeBytes: number;
  downloadUrl: string;
  publishedAt: string;
  minHostApi: string;
}

export interface AppCatalogItemDto {
  id: string;
  slug: string;
  name: string;
  version: string;
  description: string;
  category: string;
  iconEmoji?: string;
  trustTier: TrustTier;
  platforms: FabushiPlatform[];
  sha256: string;
  downloadUrl: string;
  installCount: number;
  manifest?: FabushiAppManifestV1;
  versions?: AppCatalogVersionSummary[];
  distributionKind?: AppDistributionKind;
  hostedWeb?: HostedWebAppSpec;
  listing?: AppStoreListingSpec;
  reviewBadge?: AppReviewBadgeSpec;
  publisherUserId?: number;
  status?: string;
}

export interface AppCatalogResponse {
  schemaVersion: number;
  etag: string;
  items: AppCatalogItemDto[];
}

export interface ManifestValidationIssue {
  path: string;
  message: string;
}

export interface ManifestValidationResult {
  valid: boolean;
  manifest?: FabushiAppManifestV1;
  errors: ManifestValidationIssue[];
  warnings: ManifestValidationIssue[];
}

export interface SemVer {
  major: number;
  minor: number;
  patch: number;
  prerelease: string[];
  build: string[];
}

export function parseSemVer(raw: string): SemVer | null {
  const m = SEMVER_REGEX.exec(raw);
  if (!m) return null;
  return {
    major: Number(m[1]),
    minor: Number(m[2]),
    patch: Number(m[3]),
    prerelease: m[4] ? m[4].split('.') : [],
    build: m[5] ? m[5].split('.') : [],
  };
}

export function compareSemVer(a: string, b: string): number {
  const pa = parseSemVer(a);
  const pb = parseSemVer(b);
  if (!pa || !pb) {
    throw new Error(`Invalid SemVer comparison: '${a}' vs '${b}'`);
  }
  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;

  if (pa.prerelease.length === 0 && pb.prerelease.length === 0) return 0;
  if (pa.prerelease.length === 0) return 1;
  if (pb.prerelease.length === 0) return -1;

  const len = Math.max(pa.prerelease.length, pb.prerelease.length);
  for (let i = 0; i < len; i++) {
    const ai = pa.prerelease[i];
    const bi = pb.prerelease[i];
    if (ai === undefined) return -1;
    if (bi === undefined) return 1;
    if (ai === bi) continue;
    const aNum = /^\d+$/.test(ai);
    const bNum = /^\d+$/.test(bi);
    if (aNum && bNum) {
      return Number(ai) < Number(bi) ? -1 : 1;
    }
    if (aNum) return -1;
    if (bNum) return 1;
    return ai < bi ? -1 : 1;
  }
  return 0;
}

export function isSafeRelativeArchivePath(relPath: string): boolean {
  if (!relPath || relPath.length > 512) return false;
  if (relPath.includes('\0') || relPath.includes('\\')) return false;
  if (relPath.startsWith('/') || /^[A-Za-z]:/.test(relPath)) return false;
  const parts = relPath.split('/');
  for (const seg of parts) {
    if (seg === '' || seg === '.' || seg === '..') {
      return false;
    }
  }
  return true;
}

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function isNonEmptyString(v: unknown): v is string {
  return typeof v === 'string' && v.trim().length > 0;
}

const FORBIDDEN_HOST_LITERAL_SET = new Set([
  '169.254.169.254',
  'metadata.google.internal',
  'metadata.goog',
  '0.0.0.0',
  '::1',
  '[::1]',
]);

const HOSTNAME_LABEL_REGEX = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i;

export function normalizeAllowHost(rawHost: string): string {
  return rawHost.trim().toLowerCase().replace(/\.$/, '');
}

export function isValidAllowHost(rawHost: string, allowLocalhost = false): boolean {
  const host = normalizeAllowHost(rawHost);
  if (!host || host.length > 253) return false;
  if (host.includes('*') || host.includes('/') || host.includes(':') || host.includes('@') || host.includes(' ')) {
    return false;
  }
  if (FORBIDDEN_HOST_LITERAL_SET.has(host)) return false;
  if (host === 'localhost' || host === '127.0.0.1' || host.endsWith('.localhost')) {
    return allowLocalhost;
  }
  // Reject raw IPv4 private/link-local/loopback/multicast/reserved/octal/decimal/hex/short obfuscated IPs
  const labels = host.split('.');
  if (labels.every((label) => /^(?:\d+|0x[0-9a-f]+)$/i.test(label))) {
    if (labels.length !== 4) return false;
    if (labels.some((part) => !/^\d{1,3}$/.test(part) || (part.length > 1 && part.startsWith('0')))) {
      return false;
    }
    const octets = labels.map((s) => Number(s));
    if (octets.some((o) => Number.isNaN(o) || o > 255)) return false;
    const [a, b] = octets as [number, number, number, number];
    if (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      a >= 224 ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      (a === 100 && b >= 64 && b <= 127)
    ) {
      return false;
    }
    return true;
  }
  if (labels.length < 2) return false;
  // Valid DNS TLDs cannot be purely numeric
  if (/^\d+$/.test(labels[labels.length - 1]!)) return false;
  return labels.every((label) => HOSTNAME_LABEL_REGEX.test(label));
}

function isSafeFallbackUrl(rawUrl: string): boolean {
  try {
    const u = new URL(rawUrl);
    if (u.protocol === 'https:') return true;
    if (u.protocol === 'http:' && (u.hostname === 'localhost' || u.hostname === '127.0.0.1')) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

export function isPublicHttpsUrl(rawUrl: string): boolean {
  if (typeof rawUrl !== 'string' || rawUrl.trim().length === 0) return false;
  try {
    const u = new URL(rawUrl);
    if (u.protocol !== 'https:') return false;
    if (u.username !== '' || u.password !== '') return false;
    if (u.hostname.startsWith('[')) return false;
    return isValidAllowHost(u.hostname, false);
  } catch {
    return false;
  }
}

export function isValidPublicHttpsOrigin(rawOrigin: string): boolean {
  if (!isPublicHttpsUrl(rawOrigin)) return false;
  try {
    const u = new URL(rawOrigin);
    return u.origin === rawOrigin;
  } catch {
    return false;
  }
}

export function validateManifest(input: unknown): ManifestValidationResult {
  const errors: ManifestValidationIssue[] = [];
  const warnings: ManifestValidationIssue[] = [];

  if (!isPlainObject(input)) {
    return {
      valid: false,
      errors: [{ path: '$', message: 'Manifest must be a JSON object' }],
      warnings,
    };
  }

  const pushErr = (path: string, message: string) => errors.push({ path, message });
  const pushWarn = (path: string, message: string) => warnings.push({ path, message });

  if (input.schema !== FABUSHI_APP_SCHEMA_V1) {
    pushErr('schema', `Expected schema "${FABUSHI_APP_SCHEMA_V1}"`);
  }

  if (typeof input.id !== 'string' || input.id.length < 3 || input.id.length > 96 || !APP_ID_REGEX.test(input.id)) {
    pushErr(
      'id',
      'App id must be a reverse-DNS identifier matching ^[a-z][a-z0-9-]*(\\.[a-z0-9][a-z0-9-]*)+$ (3..=96 chars)',
    );
  }

  if (typeof input.slug !== 'string' || !APP_SLUG_REGEX.test(input.slug)) {
    pushErr('slug', 'App slug must match ^[a-z0-9][a-z0-9-]{0,63}$');
  }

  if (!isNonEmptyString(input.name) || input.name.length > 120) {
    pushErr('name', 'App name must be a non-empty string (<= 120 chars)');
  }

  if (typeof input.version !== 'string' || !parseSemVer(input.version)) {
    pushErr('version', 'App version must be a valid SemVer string (e.g. "1.0.0")');
  }

  if (typeof input.description !== 'string' || input.description.trim().length === 0) {
    pushErr('description', 'App description must be a non-empty string');
  }

  if (!isPlainObject(input.author) || !isNonEmptyString(input.author.name)) {
    pushErr('author.name', 'author.name must be a non-empty string');
  } else if (input.author.url !== undefined && (typeof input.author.url !== 'string' || !isSafeFallbackUrl(input.author.url))) {
    pushErr('author.url', 'author.url must be a valid https:// URL');
  }

  if (input.icon !== undefined && (typeof input.icon !== 'string' || !isSafeRelativeArchivePath(input.icon))) {
    pushErr('icon', 'icon must be a safe relative archive path');
  }

  if (!isNonEmptyString(input.category)) {
    pushErr('category', 'category must be a non-empty string');
  }

  if (typeof input.trustTier !== 'string' || !TRUST_TIER_SET.has(input.trustTier)) {
    pushErr('trustTier', `trustTier must be one of: ${TRUST_TIERS.join(', ')}`);
  }

  let distributionKind: AppDistributionKind = 'fappBundle';
  if (input.distributionKind !== undefined) {
    if (typeof input.distributionKind !== 'string' || !DISTRIBUTION_KIND_SET.has(input.distributionKind)) {
      pushErr('distributionKind', `distributionKind must be one of: ${APP_DISTRIBUTION_KINDS.join(', ')}`);
    } else {
      distributionKind = input.distributionKind as AppDistributionKind;
    }
  }

  const validMin = typeof input.minHostApi === 'string' && parseSemVer(input.minHostApi) !== null;
  const validTarget = typeof input.targetHostApi === 'string' && parseSemVer(input.targetHostApi) !== null;
  if (!validMin) {
    pushErr('minHostApi', 'minHostApi must be a valid SemVer string');
  }
  if (!validTarget) {
    pushErr('targetHostApi', 'targetHostApi must be a valid SemVer string');
  }
  if (validMin && validTarget && compareSemVer(input.minHostApi as string, input.targetHostApi as string) > 0) {
    pushErr('minHostApi', 'minHostApi cannot exceed targetHostApi');
  }

  if (!Array.isArray(input.platforms) || input.platforms.length === 0) {
    pushErr('platforms', 'platforms must be a non-empty array');
  } else {
    const seenPlat = new Set<string>();
    for (let i = 0; i < input.platforms.length; i++) {
      const p = input.platforms[i];
      if (typeof p !== 'string' || !PLATFORM_SET.has(p)) {
        pushErr(`platforms[${i}]`, `Unknown platform "${String(p)}"`);
      } else if (seenPlat.has(p)) {
        pushErr(`platforms[${i}]`, `Duplicate platform "${p}"`);
      } else {
        seenPlat.add(p);
      }
    }
  }

  // Entrypoints (required for fappBundle; optional/omittable for hostedUrl)
  if (input.entry === undefined && distributionKind === 'hostedUrl') {
    // Allowed: hostedUrl launches via hostedWeb.launchUrl without bundle entrypoints.
  } else if (!isPlainObject(input.entry)) {
    pushErr('entry', 'entry must be an object');
  } else {
    const e = input.entry;
    const hasAnyEntry = Boolean(e.logicWasm || e.uiSchema || e.webDir || e.webIndex || e.fallbackWebUrl);
    if (distributionKind === 'fappBundle' && !hasAnyEntry) {
      pushErr('entry', 'At least one entry point (logicWasm, uiSchema, webDir/webIndex, or fallbackWebUrl) is required');
    }
    for (const key of ['logicWasm', 'uiSchema', 'webDir', 'webIndex'] as const) {
      const val = e[key];
      if (val !== undefined) {
        if (typeof val !== 'string' || !isSafeRelativeArchivePath(val)) {
          pushErr(`entry.${key}`, `entry.${key} must be a safe relative archive path`);
        }
      }
    }
    if (e.fallbackWebUrl !== undefined) {
      if (typeof e.fallbackWebUrl !== 'string' || !isSafeFallbackUrl(e.fallbackWebUrl)) {
        pushErr('entry.fallbackWebUrl', 'entry.fallbackWebUrl must be a valid https:// URL');
      }
    }
  }

  // Capabilities
  const declaredCaps = new Set<string>();
  if (!isPlainObject(input.capabilities)) {
    pushErr('capabilities', 'capabilities must be an object with required and optional arrays');
  } else {
    const req = input.capabilities.required;
    const opt = input.capabilities.optional;
    const reqSet = new Set<string>();
    if (!Array.isArray(req)) {
      pushErr('capabilities.required', 'capabilities.required must be an array');
    } else {
      for (let i = 0; i < req.length; i++) {
        const cap = req[i];
        if (typeof cap !== 'string' || !CAPABILITY_SET.has(cap)) {
          pushErr(`capabilities.required[${i}]`, `Unknown capability "${String(cap)}"`);
        } else if (reqSet.has(cap)) {
          pushErr(`capabilities.required[${i}]`, `Duplicate required capability "${cap}"`);
        } else {
          reqSet.add(cap);
          declaredCaps.add(cap);
        }
      }
    }
    if (!Array.isArray(opt)) {
      pushErr('capabilities.optional', 'capabilities.optional must be an array');
    } else {
      const optSet = new Set<string>();
      for (let i = 0; i < opt.length; i++) {
        const cap = opt[i];
        if (typeof cap !== 'string' || !CAPABILITY_SET.has(cap)) {
          pushErr(`capabilities.optional[${i}]`, `Unknown capability "${String(cap)}"`);
        } else if (optSet.has(cap)) {
          pushErr(`capabilities.optional[${i}]`, `Duplicate optional capability "${cap}"`);
        } else if (reqSet.has(cap)) {
          pushErr(`capabilities.optional[${i}]`, `Capability "${cap}" cannot appear in both required and optional`);
        } else {
          optSet.add(cap);
          declaredCaps.add(cap);
        }
      }
    }
  }

  // Network policy
  if (!isPlainObject(input.network)) {
    pushErr('network', 'network policy must be an object');
  } else {
    const allowLocalhost = input.network.allowLocalhost === true;
    if (!Array.isArray(input.network.allowHosts)) {
      pushErr('network.allowHosts', 'network.allowHosts must be an array of hostnames');
    } else {
      const seenHosts = new Set<string>();
      for (let i = 0; i < input.network.allowHosts.length; i++) {
        const rawHost = input.network.allowHosts[i];
        if (typeof rawHost !== 'string' || !isValidAllowHost(rawHost, allowLocalhost)) {
          pushErr(`network.allowHosts[${i}]`, `Invalid or unsafe allowHost "${String(rawHost)}"`);
        } else {
          const norm = normalizeAllowHost(rawHost);
          if (seenHosts.has(norm)) {
            pushWarn(`network.allowHosts[${i}]`, `Duplicate host "${norm}"`);
          }
          seenHosts.add(norm);
        }
      }
      if (input.network.allowHosts.length > 0 && !declaredCaps.has('net.fetch')) {
        pushWarn('network.allowHosts', 'allowHosts is non-empty but "net.fetch" capability is not declared');
      }
    }
  }

  // Contributions
  if (!isPlainObject(input.contributions)) {
    pushErr('contributions', 'contributions must be an object');
  } else {
    const c = input.contributions;
    if (c.navRail !== undefined) {
      if (!Array.isArray(c.navRail)) {
        pushErr('contributions.navRail', 'navRail must be an array');
      } else {
        c.navRail.forEach((item, idx) => {
          if (!isPlainObject(item) || !isNonEmptyString(item.id) || !isNonEmptyString(item.title) || !isNonEmptyString(item.icon)) {
            pushErr(`contributions.navRail[${idx}]`, 'navRail entry requires non-empty id, title, and icon');
          }
        });
      }
    }
    if (c.slashCommands !== undefined) {
      if (!Array.isArray(c.slashCommands)) {
        pushErr('contributions.slashCommands', 'slashCommands must be an array');
      } else {
        c.slashCommands.forEach((item, idx) => {
          if (
            !isPlainObject(item) ||
            typeof item.command !== 'string' ||
            !SLASH_COMMAND_REGEX.test(item.command) ||
            !isNonEmptyString(item.description) ||
            !isNonEmptyString(item.handler)
          ) {
            pushErr(`contributions.slashCommands[${idx}]`, 'Invalid slashCommand entry');
          }
        });
      }
    }
    if (c.messageCards !== undefined) {
      if (!Array.isArray(c.messageCards)) {
        pushErr('contributions.messageCards', 'messageCards must be an array');
      } else {
        c.messageCards.forEach((item, idx) => {
          if (!isPlainObject(item) || !isNonEmptyString(item.cardType) || !isNonEmptyString(item.title)) {
            pushErr(`contributions.messageCards[${idx}]`, 'messageCards entry requires cardType and title');
          } else if (item.schemaPath !== undefined && (typeof item.schemaPath !== 'string' || !isSafeRelativeArchivePath(item.schemaPath))) {
            pushErr(`contributions.messageCards[${idx}].schemaPath`, 'schemaPath must be a safe relative path');
          }
        });
      }
    }
    if (c.contextInspector !== undefined) {
      if (!Array.isArray(c.contextInspector)) {
        pushErr('contributions.contextInspector', 'contextInspector must be an array');
      } else {
        c.contextInspector.forEach((item, idx) => {
          if (!isPlainObject(item) || !isNonEmptyString(item.id) || !isNonEmptyString(item.title)) {
            pushErr(`contributions.contextInspector[${idx}]`, 'contextInspector entry requires id and title');
          } else if (item.schemaPath !== undefined && (typeof item.schemaPath !== 'string' || !isSafeRelativeArchivePath(item.schemaPath))) {
            pushErr(`contributions.contextInspector[${idx}].schemaPath`, 'schemaPath must be a safe relative path');
          }
        });
      }
    }
    if (c.floatingPip !== undefined) {
      if (!isPlainObject(c.floatingPip) || typeof c.floatingPip.enabled !== 'boolean') {
        pushErr('contributions.floatingPip', 'floatingPip requires boolean enabled');
      }
    }
    if (c.aiTools !== undefined) {
      if (!Array.isArray(c.aiTools)) {
        pushErr('contributions.aiTools', 'aiTools must be an array');
      } else {
        c.aiTools.forEach((tool, idx) => {
          if (
            !isPlainObject(tool) ||
            !isNonEmptyString(tool.name) ||
            !isNonEmptyString(tool.description) ||
            !isPlainObject(tool.inputSchema) ||
            !isPlainObject(tool.outputSchema) ||
            typeof tool.riskLevel !== 'string' ||
            !RISK_LEVEL_SET.has(tool.riskLevel) ||
            typeof tool.requiresApproval !== 'boolean'
          ) {
            pushErr(`contributions.aiTools[${idx}]`, 'Invalid aiTool declaration');
          } else {
            if (tool.requiresUi !== undefined && typeof tool.requiresUi !== 'boolean') {
              pushErr(`contributions.aiTools[${idx}].requiresUi`, 'requiresUi must be a boolean');
            }
            if (
              tool.executionMode !== undefined &&
              (typeof tool.executionMode !== 'string' || !EXECUTION_MODE_SET.has(tool.executionMode))
            ) {
              pushErr(
                `contributions.aiTools[${idx}].executionMode`,
                `executionMode must be one of: ${AI_TOOL_EXECUTION_MODES.join(', ')}`,
              );
            } else if (
              tool.requiresUi === true &&
              (tool.executionMode === 'wasm_only' || tool.executionMode === 'wasmOnly')
            ) {
              pushErr(
                `contributions.aiTools[${idx}].executionMode`,
                'requiresUi=true cannot be combined with executionMode="wasm_only"',
              );
            }
          }
        });
        if (c.aiTools.length > 0 && !declaredCaps.has('ai.tools')) {
          pushWarn('contributions.aiTools', 'aiTools declared without "ai.tools" capability');
        }
      }
    }
    if (c.skills !== undefined) {
      if (!Array.isArray(c.skills)) {
        pushErr('contributions.skills', 'skills must be an array');
      } else {
        c.skills.forEach((skill, idx) => {
          if (
            !isPlainObject(skill) ||
            !isNonEmptyString(skill.slug) ||
            typeof skill.path !== 'string' ||
            !isSafeRelativeArchivePath(skill.path) ||
            !skill.path.endsWith('.md')
          ) {
            pushErr(`contributions.skills[${idx}]`, 'Skill entry requires slug and safe relative .md path');
          }
        });
      }
    }
    if (c.workflows !== undefined) {
      if (!Array.isArray(c.workflows)) {
        pushErr('contributions.workflows', 'workflows must be an array');
      } else {
        c.workflows.forEach((wf, idx) => {
          if (
            !isPlainObject(wf) ||
            !isNonEmptyString(wf.id) ||
            typeof wf.path !== 'string' ||
            !isSafeRelativeArchivePath(wf.path) ||
            !wf.path.endsWith('.json')
          ) {
            pushErr(`contributions.workflows[${idx}]`, 'Workflow entry requires id and safe relative .json path');
          }
        });
      }
    }
    if (c.hooks !== undefined) {
      if (!Array.isArray(c.hooks)) {
        pushErr('contributions.hooks', 'hooks must be an array');
      } else {
        c.hooks.forEach((hook, idx) => {
          if (!isPlainObject(hook) || !isNonEmptyString(hook.event) || !isNonEmptyString(hook.handler)) {
            pushErr(`contributions.hooks[${idx}]`, 'Hook entry requires non-empty event and handler');
          }
        });
      }
    }
  }

  // Hosted website specification (required for hostedUrl track)
  if (distributionKind === 'hostedUrl') {
    if (!isPlainObject(input.hostedWeb)) {
      pushErr('hostedWeb', 'hostedWeb is required when distributionKind is "hostedUrl"');
    } else {
      const hw = input.hostedWeb;
      const launchValid = typeof hw.launchUrl === 'string' && isPublicHttpsUrl(hw.launchUrl);
      if (!launchValid) {
        pushErr('hostedWeb.launchUrl', 'hostedWeb.launchUrl must be a public https:// URL without credentials');
      }
      const originValid = typeof hw.canonicalOrigin === 'string' && isValidPublicHttpsOrigin(hw.canonicalOrigin);
      if (!originValid) {
        pushErr(
          'hostedWeb.canonicalOrigin',
          'hostedWeb.canonicalOrigin must be a canonical public https:// origin (no path, query, or wildcard)',
        );
      } else if (launchValid && new URL(hw.launchUrl as string).origin !== hw.canonicalOrigin) {
        pushErr('hostedWeb.canonicalOrigin', 'hostedWeb.canonicalOrigin must match the origin of hostedWeb.launchUrl');
      }

      if (!Array.isArray(hw.allowedNavOrigins) || hw.allowedNavOrigins.length === 0) {
        pushErr('hostedWeb.allowedNavOrigins', 'hostedWeb.allowedNavOrigins must be a non-empty array of public https:// origins');
      } else {
        let includesCanonical = false;
        for (let i = 0; i < hw.allowedNavOrigins.length; i++) {
          const orig = hw.allowedNavOrigins[i];
          if (typeof orig !== 'string' || !isValidPublicHttpsOrigin(orig)) {
            pushErr(`hostedWeb.allowedNavOrigins[${i}]`, `Invalid or unsafe navigation origin "${String(orig)}"`);
          } else if (originValid && orig === hw.canonicalOrigin) {
            includesCanonical = true;
          }
        }
        if (originValid && !includesCanonical) {
          pushWarn('hostedWeb.allowedNavOrigins', 'allowedNavOrigins should include canonicalOrigin');
        }
      }

      let ownershipMode: HostedWebOwnershipMode = 'thirdPartyDirectory';
      if (hw.ownershipMode !== undefined) {
        if (typeof hw.ownershipMode !== 'string' || !OWNERSHIP_MODE_SET.has(hw.ownershipMode)) {
          pushErr(
            'hostedWeb.ownershipMode',
            `ownershipMode must be one of: ${HOSTED_WEB_OWNERSHIP_MODES.join(', ')}`,
          );
        } else {
          ownershipMode = hw.ownershipMode as HostedWebOwnershipMode;
        }
      }

      let bridgeInjection: HostedWebBridgeMode = 'none';
      if (hw.bridgeInjection !== undefined) {
        if (typeof hw.bridgeInjection !== 'string' || !BRIDGE_MODE_SET.has(hw.bridgeInjection)) {
          pushErr(
            'hostedWeb.bridgeInjection',
            `bridgeInjection must be one of: ${HOSTED_WEB_BRIDGE_MODES.join(', ')}`,
          );
        } else {
          bridgeInjection = hw.bridgeInjection as HostedWebBridgeMode;
        }
      }

      if (hw.attributionText !== undefined && typeof hw.attributionText !== 'string') {
        pushErr('hostedWeb.attributionText', 'attributionText must be a string');
      }

      for (const urlField of ['iconUrl', 'coverImageUrl', 'pwaManifestUrl'] as const) {
        const val = hw[urlField];
        if (val !== undefined && (typeof val !== 'string' || !isPublicHttpsUrl(val))) {
          pushErr(`hostedWeb.${urlField}`, `hostedWeb.${urlField} must be a public https:// URL`);
        }
      }

      if (hw.themeColor !== undefined && typeof hw.themeColor !== 'string') {
        pushErr('hostedWeb.themeColor', 'hostedWeb.themeColor must be a string');
      }

      if (hw.embeddability !== undefined) {
        if (!isPlainObject(hw.embeddability)) {
          pushErr('hostedWeb.embeddability', 'hostedWeb.embeddability must be an object');
        } else {
          const em = hw.embeddability;
          if (em.xFrameOptions !== undefined && typeof em.xFrameOptions !== 'string') {
            pushErr('hostedWeb.embeddability.xFrameOptions', 'xFrameOptions must be a string');
          }
          if (em.cspFrameAncestors !== undefined && typeof em.cspFrameAncestors !== 'string') {
            pushErr('hostedWeb.embeddability.cspFrameAncestors', 'cspFrameAncestors must be a string');
          }
          if (em.prefersNativeWebview !== undefined && typeof em.prefersNativeWebview !== 'boolean') {
            pushErr('hostedWeb.embeddability.prefersNativeWebview', 'prefersNativeWebview must be a boolean');
          }
          if (em.viewportResponsive !== undefined && typeof em.viewportResponsive !== 'boolean') {
            pushErr('hostedWeb.embeddability.viewportResponsive', 'viewportResponsive must be a boolean');
          }
        }
      }

      if (ownershipMode === 'thirdPartyDirectory') {
        if (bridgeInjection !== 'none') {
          pushErr(
            'hostedWeb.bridgeInjection',
            'thirdPartyDirectory hostedUrl apps must set bridgeInjection to "none"',
          );
        }
        if (declaredCaps.size > 0) {
          pushErr(
            'capabilities',
            'thirdPartyDirectory hostedUrl apps cannot request required or optional host capabilities',
          );
        }
      }
    }
  } else if (input.hostedWeb !== undefined) {
    pushWarn('hostedWeb', 'hostedWeb is ignored when distributionKind is "fappBundle"');
  }

  // Optional store listing metadata
  if (input.listing !== undefined) {
    if (!isPlainObject(input.listing)) {
      pushErr('listing', 'listing must be an object');
    } else {
      const l = input.listing;
      if (l.tagline !== undefined) {
        if (typeof l.tagline !== 'string' || l.tagline.length > 160) {
          pushErr('listing.tagline', 'listing.tagline must be a string (<= 160 chars)');
        }
      }
      if (l.tags !== undefined) {
        if (!Array.isArray(l.tags) || l.tags.length > 8) {
          pushErr('listing.tags', 'listing.tags must be an array of at most 8 tags');
        } else {
          l.tags.forEach((tag, idx) => {
            if (!isNonEmptyString(tag) || tag.length > 40) {
              pushErr(`listing.tags[${idx}]`, 'Each listing tag must be a non-empty string (<= 40 chars)');
            }
          });
        }
      }
      if (l.screenshots !== undefined) {
        if (!Array.isArray(l.screenshots)) {
          pushErr('listing.screenshots', 'listing.screenshots must be an array');
        } else {
          l.screenshots.forEach((shot, idx) => {
            if (typeof shot !== 'string' || (!isSafeRelativeArchivePath(shot) && !isPublicHttpsUrl(shot))) {
              pushErr(
                `listing.screenshots[${idx}]`,
                'Screenshot must be a safe relative archive path or public https:// URL',
              );
            }
          });
        }
      }
      if (l.releaseNotes !== undefined && typeof l.releaseNotes !== 'string') {
        pushErr('listing.releaseNotes', 'listing.releaseNotes must be a string');
      }
      if (l.privacyDisclosure !== undefined && typeof l.privacyDisclosure !== 'string') {
        pushErr('listing.privacyDisclosure', 'listing.privacyDisclosure must be a string');
      }
      if (l.sourceTrack !== undefined) {
        if (typeof l.sourceTrack !== 'string' || !SOURCE_TRACK_SET.has(l.sourceTrack)) {
          pushErr('listing.sourceTrack', `sourceTrack must be one of: ${APP_SOURCE_TRACKS.join(', ')}`);
        }
      }
      if (l.reviewBadge !== undefined) {
        if (
          !isPlainObject(l.reviewBadge) ||
          !isNonEmptyString(l.reviewBadge.rubricVersion) ||
          typeof l.reviewBadge.overallScore !== 'number' ||
          !Number.isInteger(l.reviewBadge.overallScore) ||
          l.reviewBadge.overallScore < 0 ||
          l.reviewBadge.overallScore > 100 ||
          !isNonEmptyString(l.reviewBadge.reviewedAt)
        ) {
          pushErr(
            'listing.reviewBadge',
            'reviewBadge requires rubricVersion, integer overallScore (0..=100), and reviewedAt',
          );
        }
      }
    }
  }

  // Optional sourcePolicy validation
  if (input.sourcePolicy !== undefined) {
    if (!isPlainObject(input.sourcePolicy)) {
      pushErr('sourcePolicy', 'sourcePolicy must be an object');
    } else {
      const sp = input.sourcePolicy;
      const vis = sp.visibility;
      if (typeof vis !== 'string' || !(APP_SOURCE_VISIBILITIES as readonly string[]).includes(vis)) {
        pushErr('sourcePolicy.visibility', `visibility must be one of: ${APP_SOURCE_VISIBILITIES.join(', ')}`);
      }
      const allowRead = sp.allowAiRead === true;
      const allowDerive = sp.allowAiDerive === true;
      if (allowDerive && !allowRead) {
        pushErr('sourcePolicy.allowAiDerive', 'allowAiDerive=true requires allowAiRead=true');
      }
      if (vis === 'closed' && (allowRead || allowDerive)) {
        pushErr('sourcePolicy.visibility', 'visibility="closed" cannot enable allowAiRead or allowAiDerive');
      }
      if (vis === 'inspectOnly' && allowDerive) {
        pushErr('sourcePolicy.visibility', 'visibility="inspectOnly" cannot enable allowAiDerive');
      }
    }
  }

  // Optional monetization validation
  if (input.monetization !== undefined) {
    if (!isPlainObject(input.monetization)) {
      pushErr('monetization', 'monetization must be an object');
    } else {
      const mon = input.monetization;
      const model = mon.pricingModel;
      if (typeof model !== 'string' || !(APP_PRICING_MODELS as readonly string[]).includes(model)) {
        pushErr('monetization.pricingModel', `pricingModel must be one of: ${APP_PRICING_MODELS.join(', ')}`);
      }
      if (mon.priceMinor !== undefined && (typeof mon.priceMinor !== 'number' || !Number.isInteger(mon.priceMinor) || mon.priceMinor < 0)) {
        pushErr('monetization.priceMinor', 'priceMinor must be a non-negative integer');
      }
      if (
        mon.entitlementLeaseSecs !== undefined &&
        (typeof mon.entitlementLeaseSecs !== 'number' ||
          !Number.isInteger(mon.entitlementLeaseSecs) ||
          mon.entitlementLeaseSecs < 3600 ||
          mon.entitlementLeaseSecs > 2592000)
      ) {
        pushErr('monetization.entitlementLeaseSecs', 'entitlementLeaseSecs must be an integer between 3600 and 2592000');
      }
    }
  }

  if (errors.length > 0) {
    return { valid: false, errors, warnings };
  }
  return {
    valid: true,
    manifest: input as unknown as FabushiAppManifestV1,
    errors,
    warnings,
  };
}

export interface EffectiveAppSourcePolicy {
  visibility: AppSourceVisibility;
  license: string;
  allowAiRead: boolean;
  allowAiDerive: boolean;
  allowRemix: boolean;
  requireAttribution: boolean;
}

/**
 * Resolves the effective fail-closed source policy for a manifest (mirroring `fabushi_harness`).
 */
export function resolveEffectiveSourcePolicy(manifest: FabushiAppManifestV1): EffectiveAppSourcePolicy {
  const license = manifest.license?.trim() || 'LicenseRef-Proprietary';
  const listingRemix = manifest.listing?.allowRemix === true;
  if (manifest.sourcePolicy) {
    const sp = manifest.sourcePolicy;
    const allowAiRead = sp.visibility !== 'closed' && sp.allowAiRead === true;
    const allowAiDerive = sp.visibility === 'open' && allowAiRead && sp.allowAiDerive === true;
    return {
      visibility: sp.visibility,
      license,
      allowAiRead,
      allowAiDerive,
      allowRemix: listingRemix && allowAiDerive,
      requireAttribution: sp.requireAttribution !== false,
    };
  }
  const proprietary =
    license.toLowerCase().includes('proprietary') || license.toLowerCase() === 'all-rights-reserved';
  if (listingRemix && !proprietary) {
    return {
      visibility: 'open',
      license,
      allowAiRead: true,
      allowAiDerive: true,
      allowRemix: true,
      requireAttribution: true,
    };
  }
  return {
    visibility: 'closed',
    license,
    allowAiRead: false,
    allowAiDerive: false,
    allowRemix: false,
    requireAttribution: true,
  };
}

/**
 * Permission Diff Gate calculator.
 *
 * Blocks silent privilege escalation on app upgrade: `requiresUserApproval` is
 * set to `true` whenever any required or optional capability is added, any
 * network host or wildcard/localhost relaxation is added, or trustTier downgrades.
 */
export function computePermissionDiff(
  prev: FabushiAppManifestV1,
  next: FabushiAppManifestV1,
): PermissionDiffReport {
  if (prev.id !== next.id) {
    throw new Error(`Cannot compute permission diff across different appIds: "${prev.id}" vs "${next.id}"`);
  }

  const prevReq = new Set<FabushiCapability>(prev.capabilities.required);
  const prevOpt = new Set<FabushiCapability>(prev.capabilities.optional);
  const prevAll = new Set<FabushiCapability>([...prevReq, ...prevOpt]);

  const nextReq = new Set<FabushiCapability>(next.capabilities.required);
  const nextOpt = new Set<FabushiCapability>(next.capabilities.optional);
  const nextAll = new Set<FabushiCapability>([...nextReq, ...nextOpt]);

  // Note: promoting a previously optional capability to required is also recorded in addedRequired
  const addedRequired: FabushiCapability[] = [];
  for (const cap of nextReq) {
    if (!prevReq.has(cap)) {
      addedRequired.push(cap);
    }
  }

  const addedOptional: FabushiCapability[] = [];
  for (const cap of nextOpt) {
    if (!prevAll.has(cap)) {
      addedOptional.push(cap);
    }
  }

  const removedCapabilities: FabushiCapability[] = [];
  for (const cap of prevAll) {
    if (!nextAll.has(cap)) {
      removedCapabilities.push(cap);
    }
  }

  const prevHosts = new Set((prev.network.allowHosts ?? []).map(normalizeAllowHost));
  const nextHosts = new Set((next.network.allowHosts ?? []).map(normalizeAllowHost));

  const addedHosts: string[] = [];
  for (const host of nextHosts) {
    if (!prevHosts.has(host)) {
      addedHosts.push(host);
    }
  }
  if (!prev.network.allowSubdomains && next.network.allowSubdomains && nextHosts.size > 0) {
    for (const host of nextHosts) {
      addedHosts.push(`*.${host}`);
    }
  }
  if (!prev.network.allowLocalhost && next.network.allowLocalhost) {
    addedHosts.push('localhost');
  }

  const removedHosts: string[] = [];
  for (const host of prevHosts) {
    if (!nextHosts.has(host)) {
      removedHosts.push(host);
    }
  }

  let trustTierChanged: TrustTierChange | undefined;
  if (prev.trustTier !== next.trustTier) {
    trustTierChanged = {
      from: prev.trustTier,
      to: next.trustTier,
      downgraded: TRUST_TIER_RANK[next.trustTier] < TRUST_TIER_RANK[prev.trustTier],
    };
  }

  addedRequired.sort();
  addedOptional.sort();
  removedCapabilities.sort();
  addedHosts.sort();
  removedHosts.sort();

  const requiresUserApproval =
    addedRequired.length > 0 ||
    addedOptional.length > 0 ||
    addedHosts.length > 0 ||
    Boolean(trustTierChanged?.downgraded);

  const report: PermissionDiffReport = {
    appId: next.id,
    fromVersion: prev.version,
    toVersion: next.version,
    addedRequired,
    addedOptional,
    removedCapabilities,
    addedHosts,
    removedHosts,
    requiresUserApproval,
  };
  if (trustTierChanged) {
    report.trustTierChanged = trustTierChanged;
  }
  return report;
}

export function negotiateCapabilities(
  manifest: FabushiAppManifestV1,
  host: HostCapabilityProfile,
): NegotiatedCapabilities {
  if (!manifest.platforms.includes(host.platform)) {
    return {
      compatible: false,
      reason: `App "${manifest.id}" does not declare support for platform "${host.platform}"`,
      hostApiVersion: host.hostApiVersion,
      granted: [],
      missingRequired: [...manifest.capabilities.required],
      missingOptional: [...manifest.capabilities.optional],
    };
  }

  if (compareSemVer(host.hostApiVersion, manifest.minHostApi) < 0) {
    return {
      compatible: false,
      reason: `Host API ${host.hostApiVersion} is below app minHostApi ${manifest.minHostApi}`,
      hostApiVersion: host.hostApiVersion,
      granted: [],
      missingRequired: [...manifest.capabilities.required],
      missingOptional: [...manifest.capabilities.optional],
    };
  }

  const supportedSet = new Set(host.supportedCapabilities);
  const grantedSet = host.grantedCapabilities ? new Set(host.grantedCapabilities) : supportedSet;

  const granted: FabushiCapability[] = [];
  const missingRequired: FabushiCapability[] = [];
  const missingOptional: FabushiCapability[] = [];

  for (const cap of manifest.capabilities.required) {
    if (supportedSet.has(cap) && grantedSet.has(cap)) {
      granted.push(cap);
    } else {
      missingRequired.push(cap);
    }
  }

  for (const cap of manifest.capabilities.optional) {
    if (supportedSet.has(cap) && grantedSet.has(cap)) {
      granted.push(cap);
    } else {
      missingOptional.push(cap);
    }
  }

  if (missingRequired.length > 0) {
    return {
      compatible: false,
      reason: `Missing required capabilities: ${missingRequired.join(', ')}`,
      hostApiVersion: host.hostApiVersion,
      granted,
      missingRequired,
      missingOptional,
    };
  }

  return {
    compatible: true,
    hostApiVersion: host.hostApiVersion,
    granted,
    missingRequired,
    missingOptional,
  };
}

export function resolveLocalizedMetadata(
  manifest: FabushiAppManifestV1,
  locale: string,
): { name: string; description: string } {
  if (!manifest.i18n) {
    return { name: manifest.name, description: manifest.description };
  }
  const normalized = locale.trim();
  const baseLang = normalized.split('-')[0] ?? normalized;
  const exact = manifest.i18n[normalized];
  const fallback = manifest.i18n[baseLang];
  return {
    name: exact?.name ?? fallback?.name ?? manifest.name,
    description: exact?.description ?? fallback?.description ?? manifest.description,
  };
}

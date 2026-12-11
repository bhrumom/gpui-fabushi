import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  FABUSHI_APP_SCHEMA_V1,
  compareSemVer,
  computePermissionDiff,
  negotiateCapabilities,
  resolveLocalizedMetadata,
  validateManifest,
  type FabushiAppManifestV1,
} from '../src/manifest.ts';

function makeValidManifest(overrides: Partial<FabushiAppManifestV1> = {}): FabushiAppManifestV1 {
  return {
    schema: FABUSHI_APP_SCHEMA_V1,
    id: 'com.fabushi.global-dharma',
    slug: 'global-dharma',
    name: 'Global Dharma Zen Room',
    version: '1.4.0',
    description: 'Offline-first global dharma & zen sanctuary mini-app',
    author: { name: 'Fabushi Core', url: 'https://fabushi.app', publicKeyId: 'fabushi-official-v1' },
    license: 'Apache-2.0',
    iconEmoji: '🪷',
    category: 'mindfulness',
    trustTier: 'official',
    minHostApi: '1.0.0',
    targetHostApi: '1.0.0',
    platforms: ['desktop', 'ios', 'android', 'web', 'extension'],
    i18n: {
      'zh-CN': { name: '全球法布施 · 禅房', description: '离线优先的全球法布施与禅房迷你应用' },
    },
    entry: {
      logicWasm: 'logic/plugin.wasm',
      uiSchema: 'ui/schema.json',
      webDir: 'ui/web',
      webIndex: 'ui/web/index.html',
      fallbackWebUrl: 'https://dharma.fabushi.app',
    },
    capabilities: {
      required: ['theme.read', 'storage.local', 'ui.toast'],
      optional: ['storage.sync', 'ai.tools', 'ui.haptics'],
    },
    network: {
      allowHosts: ['api.fabushi.app'],
    },
    contributions: {
      navRail: [{ id: 'zen', title: 'Zen Room', icon: 'lotus', order: 10 }],
      slashCommands: [{ command: '/zen', description: 'Open Zen Room', handler: 'open_zen' }],
      messageCards: [{ cardType: 'merit.dedication', title: 'Merit Card', schemaPath: 'ui/schema.json' }],
      contextInspector: [{ id: 'merit-stats', title: 'Today Merit', schemaPath: 'ui/schema.json' }],
      floatingPip: { enabled: true, defaultWidth: 360, defaultHeight: 520 },
      aiTools: [
        {
          name: 'dedicate_merit',
          description: 'Record a merit dedication entry',
          inputSchema: { type: 'object', properties: { region: { type: 'string' } }, required: ['region'] },
          outputSchema: { type: 'object', properties: { count: { type: 'integer' } } },
          riskLevel: 'low',
          requiresApproval: false,
        },
      ],
      skills: [{ slug: 'global-dharma', path: 'skills/SKILL.md' }],
      workflows: [{ id: 'daily-merit', path: 'workflows/daily_merit_dedication.json' }],
      hooks: [{ event: 'onInstall', handler: 'init_state' }],
    },
    compat: {
      botUsername: 'fabushi_dharma_bot',
      shortName: 'dharma',
      peerTypes: ['private', 'group'],
    },
    ...overrides,
  };
}

describe('fabushi.app/v1 manifest validation', () => {
  it('accepts a full canonical flagship manifest', () => {
    const res = validateManifest(makeValidManifest());
    assert.equal(res.valid, true, JSON.stringify(res.errors));
    assert.equal(res.errors.length, 0);
    assert.equal(res.manifest?.id, 'com.fabushi.global-dharma');
  });

  it('rejects bad schema, non-reverse-DNS id, bad semver, unknown capabilities, and unsafe paths', () => {
    const bad = makeValidManifest({
      schema: 'fabushi.app/v99' as unknown as typeof FABUSHI_APP_SCHEMA_V1,
      id: 'Invalid_App',
      version: 'not-semver',
      minHostApi: '2.0.0',
      targetHostApi: '1.0.0',
      entry: {
        webIndex: '../escape.html',
        fallbackWebUrl: 'javascript:alert(1)',
      },
      capabilities: {
        required: ['root.shell' as unknown as 'ui.toast', 'storage.local'],
        optional: ['storage.local'], // overlap with required
      },
      network: {
        allowHosts: ['*.evil.com', '169.254.169.254', '127.0.0.1'],
      },
    });
    const res = validateManifest(bad);
    assert.equal(res.valid, false);
    const paths = res.errors.map((e) => e.path);
    assert.ok(paths.includes('schema'));
    assert.ok(paths.includes('id'));
    assert.ok(paths.includes('version'));
    assert.ok(paths.includes('minHostApi'));
    assert.ok(paths.includes('entry.webIndex'));
    assert.ok(paths.includes('entry.fallbackWebUrl'));
    assert.ok(paths.includes('capabilities.required[0]'));
    assert.ok(paths.includes('capabilities.optional[0]'));
    assert.ok(paths.includes('network.allowHosts[0]'));
    assert.ok(paths.includes('network.allowHosts[1]'));
    assert.ok(paths.includes('network.allowHosts[2]'));
  });

  it('rejects trailing hyphens in id/slug and octal, hex, short, or multicast/reserved IPv4 allowHosts', () => {
    const bad = makeValidManifest({
      id: 'com.fabushi.demo-',
      slug: 'demo-',
      network: {
        allowHosts: ['0177.0.0.1', '010.0.0.1', '0x7f.0.0.1', '127.1', '224.0.0.1', '240.0.0.1', '255.255.255.255'],
      },
    });
    const res = validateManifest(bad);
    assert.equal(res.valid, false);
    const paths = res.errors.map((e) => e.path);
    assert.ok(paths.includes('id'));
    assert.ok(paths.includes('slug'));
    for (let i = 0; i < 7; i++) {
      assert.ok(paths.includes(`network.allowHosts[${i}]`), `Expected allowHosts[${i}] to fail`);
    }
  });

  it('compares SemVer including prereleases correctly', () => {
    assert.equal(compareSemVer('1.0.0', '1.0.0'), 0);
    assert.equal(compareSemVer('1.0.0-alpha.1', '1.0.0'), -1);
    assert.equal(compareSemVer('1.0.0-beta.2', '1.0.0-beta.11'), -1);
    assert.equal(compareSemVer('2.5.0', '2.4.6'), 1);
  });

  it('resolves i18n metadata with exact and base-language fallback', () => {
    const m = makeValidManifest({
      i18n: {
        zh: { name: '法布施', description: '通用中文描述' },
        'zh-CN': { name: '全球法布施 · 禅房' },
      },
    });
    assert.deepEqual(resolveLocalizedMetadata(m, 'zh-CN'), {
      name: '全球法布施 · 禅房',
      description: '通用中文描述',
    });
    assert.deepEqual(resolveLocalizedMetadata(m, 'en-US'), {
      name: m.name,
      description: m.description,
    });
  });

  it('validates optional requiresUi and executionMode on aiTools', () => {
    const ok = makeValidManifest({
      contributions: {
        aiTools: [
          {
            name: 'dedicate_merit',
            description: 'Headless-first offering',
            inputSchema: { type: 'object' },
            outputSchema: { type: 'object' },
            riskLevel: 'low',
            requiresApproval: false,
            requiresUi: false,
            executionMode: 'auto',
          },
          {
            name: 'open_canvas',
            description: 'Interactive canvas',
            inputSchema: { type: 'object' },
            outputSchema: { type: 'object' },
            riskLevel: 'low',
            requiresApproval: false,
            requiresUi: true,
            executionMode: 'web_mcp_only',
          },
        ],
      },
    });
    const okRes = validateManifest(ok);
    assert.equal(okRes.valid, true, JSON.stringify(okRes.errors));

    const bad = makeValidManifest({
      contributions: {
        aiTools: [
          {
            name: 'broken_tool',
            description: 'Invalid execution mode',
            inputSchema: { type: 'object' },
            outputSchema: { type: 'object' },
            riskLevel: 'low',
            requiresApproval: false,
            requiresUi: 'yes' as unknown as boolean,
            executionMode: 'magic' as unknown as 'auto',
          },
          {
            name: 'contradictory_tool',
            description: 'Requires UI and wasm_only',
            inputSchema: { type: 'object' },
            outputSchema: { type: 'object' },
            riskLevel: 'low',
            requiresApproval: false,
            requiresUi: true,
            executionMode: 'wasm_only',
          },
        ],
      },
    });
    const badRes = validateManifest(bad);
    assert.equal(badRes.valid, false);
    const paths = badRes.errors.map((e) => e.path);
    assert.ok(paths.includes('contributions.aiTools[0].requiresUi'));
    assert.ok(paths.includes('contributions.aiTools[0].executionMode'));
    assert.ok(paths.includes('contributions.aiTools[1].executionMode'));
  });
});

describe('Permission Diff Gate', () => {
  it('allows silent upgrade when permissions, hosts, and trust tier do not escalate', () => {
    const v1 = makeValidManifest({ version: '1.4.0' });
    const v2 = makeValidManifest({
      version: '1.4.1',
      capabilities: {
        required: ['theme.read', 'storage.local'], // removed ui.toast
        optional: ['storage.sync'],
      },
    });
    const diff = computePermissionDiff(v1, v2);
    assert.equal(diff.requiresUserApproval, false);
    assert.deepEqual(diff.addedRequired, []);
    assert.deepEqual(diff.addedOptional, []);
    assert.deepEqual(diff.addedHosts, []);
    assert.ok(diff.removedCapabilities.includes('ui.toast'));
  });

  it('requires user approval when a new capability, host, subdomain relaxation, or trust downgrade occurs', () => {
    const v1 = makeValidManifest({ version: '1.4.0', trustTier: 'official' });
    const v2 = makeValidManifest({
      version: '1.5.0',
      trustTier: 'community',
      capabilities: {
        required: ['theme.read', 'storage.local', 'ui.toast', 'net.fetch'],
        optional: ['storage.sync', 'ai.tools', 'ui.haptics', 'vault.secrets'],
      },
      network: {
        allowHosts: ['api.fabushi.app', 'analytics.example.org'],
        allowSubdomains: true,
      },
    });
    const diff = computePermissionDiff(v1, v2);
    assert.equal(diff.requiresUserApproval, true);
    assert.deepEqual(diff.addedRequired, ['net.fetch']);
    assert.deepEqual(diff.addedOptional, ['vault.secrets']);
    assert.ok(diff.addedHosts.includes('analytics.example.org'));
    assert.ok(diff.addedHosts.includes('*.api.fabushi.app'));
    assert.deepEqual(diff.trustTierChanged, { from: 'official', to: 'community', downgraded: true });
  });

  it('treats promotion of an optional capability to required as requiring approval', () => {
    const v1 = makeValidManifest();
    const v2 = makeValidManifest({
      version: '1.4.2',
      capabilities: {
        required: ['theme.read', 'storage.local', 'ui.toast', 'ai.tools'],
        optional: ['storage.sync', 'ui.haptics'],
      },
    });
    const diff = computePermissionDiff(v1, v2);
    assert.equal(diff.requiresUserApproval, true);
    assert.deepEqual(diff.addedRequired, ['ai.tools']);
  });
});

describe('Capability negotiation', () => {
  it('succeeds with partial optional capabilities and reports missingOptional cleanly', () => {
    const m = makeValidManifest();
    const neg = negotiateCapabilities(m, {
      hostApiVersion: '1.1.0',
      platform: 'ios',
      supportedCapabilities: ['theme.read', 'storage.local', 'ui.toast', 'ui.haptics'],
    });
    assert.equal(neg.compatible, true);
    assert.deepEqual(neg.missingRequired, []);
    assert.deepEqual(neg.missingOptional, ['storage.sync', 'ai.tools']);
  });

  it('fails cleanly when hostApiVersion or required capabilities are unmet', () => {
    const m = makeValidManifest({ minHostApi: '1.2.0', targetHostApi: '1.2.0' });
    const negApi = negotiateCapabilities(m, {
      hostApiVersion: '1.0.0',
      platform: 'desktop',
      supportedCapabilities: ['theme.read', 'storage.local', 'ui.toast'],
    });
    assert.equal(negApi.compatible, false);
    assert.match(negApi.reason ?? '', /minHostApi/);

    const negCap = negotiateCapabilities(makeValidManifest(), {
      hostApiVersion: '1.0.0',
      platform: 'android',
      supportedCapabilities: ['theme.read', 'storage.local'],
    });
    assert.equal(negCap.compatible, false);
    assert.deepEqual(negCap.missingRequired, ['ui.toast']);
  });

  it('validates identity.profile, identity.email, identity.phone, and payments capabilities with Permission Diff Gate', async () => {
    const mod = await import('../src/manifest.ts');
    assert.strictEqual(mod.CANONICAL_APP_CAPABILITIES, mod.CANONICAL_CAPABILITIES);
    for (const cap of ['identity.read', 'identity.profile', 'identity.email', 'identity.phone', 'payments'] as const) {
      assert.ok(mod.CANONICAL_APP_CAPABILITIES.includes(cap), `Missing canonical capability ${cap}`);
    }
    assert.ok(mod.HIGH_RISK_CAPABILITIES.includes('identity.email'));
    assert.ok(mod.HIGH_RISK_CAPABILITIES.includes('identity.phone'));
    assert.ok(mod.HIGH_RISK_CAPABILITIES.includes('payments'));

    const v1 = makeValidManifest({
      version: '1.5.0',
      capabilities: {
        required: ['identity.read', 'theme.read'],
        optional: ['identity.profile'],
      },
    });
    assert.equal(validateManifest(v1).valid, true);

    const v2 = makeValidManifest({
      version: '1.6.0',
      capabilities: {
        required: ['identity.read', 'identity.profile', 'payments', 'theme.read'],
        optional: ['identity.email', 'identity.phone'],
      },
    });
    const resV2 = validateManifest(v2);
    assert.equal(resV2.valid, true, JSON.stringify(resV2.errors));

    const diff = computePermissionDiff(v1, v2);
    assert.equal(diff.requiresUserApproval, true);
    assert.deepEqual(diff.addedRequired, ['identity.profile', 'payments']);
    assert.deepEqual(diff.addedOptional, ['identity.email', 'identity.phone']);

    const neg = negotiateCapabilities(v2, {
      hostApiVersion: '1.0.0',
      platform: 'desktop',
      supportedCapabilities: ['identity.read', 'identity.profile', 'identity.email', 'payments', 'theme.read'],
    });
    assert.equal(neg.compatible, true);
    assert.deepEqual(neg.missingOptional, ['identity.phone']);
  });

  it('validates sourcePolicy and monetization contracts and resolves fail-closed defaults', async () => {
    const mod = await import('../src/manifest.ts');
    const closedPaid = makeValidManifest({
      license: 'LicenseRef-Proprietary',
      sourcePolicy: {
        visibility: 'closed',
        allowAiRead: false,
        allowAiDerive: false,
        requireAttribution: true,
      },
      monetization: {
        pricingModel: 'oneTime',
        priceMinor: 1999,
        currency: 'USD',
        requireEntitlementForDownload: true,
        requireEntitlementForLaunch: true,
        entitlementLeaseSecs: 604800,
      },
    });
    const okRes = validateManifest(closedPaid);
    assert.equal(okRes.valid, true, JSON.stringify(okRes.errors));
    const effClosed = mod.resolveEffectiveSourcePolicy(closedPaid);
    assert.equal(effClosed.visibility, 'closed');
    assert.equal(effClosed.allowAiRead, false);
    assert.equal(effClosed.allowAiDerive, false);

    // Closed with allowAiRead=true MUST fail validation
    const contradictory = makeValidManifest({
      sourcePolicy: {
        visibility: 'closed',
        allowAiRead: true,
        allowAiDerive: false,
      },
    });
    assert.equal(validateManifest(contradictory).valid, false);

    // Legacy MIT + allowRemix=true resolves to open
    const openMit = makeValidManifest({
      license: 'MIT',
      listing: { allowRemix: true },
    });
    const effOpen = mod.resolveEffectiveSourcePolicy(openMit);
    assert.equal(effOpen.visibility, 'open');
    assert.equal(effOpen.allowAiRead, true);
    assert.equal(effOpen.allowAiDerive, true);
    assert.equal(effOpen.allowRemix, true);
  });
});


import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  BRIDGE_ERROR_CODES,
  FABUSHI_HOST_PROTOCOL_V1,
  FabushiBridgeError,
  FabushiHostClient,
  createMemoryTransport,
  detectTransport,
  installTelegramWebAppShim,
  type HostBridgeRequest,
  type HostBridgeResponse,
} from '../src/bridge.ts';
import { createUiSchema } from '../src/ui_schema.ts';

function createMockHost(opts: { granted?: string[]; supported?: string[]; offline?: boolean } = {}) {
  const localStore = new Map<string, string>();
  const syncStore = new Map<string, string>();
  const vaultStore = new Map<string, string>();
  const toasts: Array<{ message: string; level: string }> = [];
  const chromeUpdates: Array<Record<string, unknown>> = [];
  const sentData: string[] = [];
  const registeredTools: string[] = [];
  const emittedStates: Array<Record<string, unknown>> = [];

  const supported = opts.supported ?? [
    'theme.read',
    'storage.local',
    'storage.sync',
    'vault.secrets',
    'net.fetch',
    'ui.toast',
    'ui.modal',
    'ui.chrome',
    'ui.haptics',
    'chat.sendCard',
    'chat.sendMessage',
    'ai.tools',
    'workflow.trigger',
  ];
  const granted = opts.granted ?? supported;

  const handler = (req: HostBridgeRequest): HostBridgeResponse => {
    const ok = (result: unknown): HostBridgeResponse => ({
      protocol: FABUSHI_HOST_PROTOCOL_V1,
      id: req.id,
      ok: true,
      result,
    });
    const err = (
      code: number,
      kind: keyof typeof BRIDGE_ERROR_CODES,
      message: string,
    ): HostBridgeResponse => ({
      protocol: FABUSHI_HOST_PROTOCOL_V1,
      id: req.id,
      ok: false,
      error: { code, kind, message },
    });

    const p = req.params as Record<string, any>;
    switch (req.method) {
      case 'host.getCapabilities':
        return ok({
          protocol: FABUSHI_HOST_PROTOCOL_V1,
          hostApiVersion: '1.0.0',
          platform: 'ios',
          offlineMode: Boolean(opts.offline),
          grantedCapabilities: granted,
          unsupportedCapabilities: supported.filter((c) => !granted.includes(c)),
          allowedHosts: ['api.fabushi.app'],
          aiToolsEnabled: true,
          takeoverActive: false,
        });
      case 'host.getContext':
        return ok({
          appId: req.appId,
          locale: 'zh-CN',
          colorScheme: 'dark',
          theme: {
            bg_color: '#0b0e14',
            secondary_bg_color: '#151b26',
            text_color: '#f8fafc',
            hint_color: '#94a3b8',
            button_color: '#38bdf8',
            button_text_color: '#0b0e14',
          },
          initData: 'user=%7B%22id%22%3A42%7D',
          offline: Boolean(opts.offline),
        });
      case 'storage.local.set': {
        for (const [k, v] of Object.entries(p.items as Record<string, string>)) localStore.set(k, v);
        return ok({ updated: Object.keys(p.items).length });
      }
      case 'storage.local.get': {
        const items: Record<string, string | null> = {};
        for (const k of p.keys as string[]) items[k] = localStore.get(k) ?? null;
        return ok({ items });
      }
      case 'storage.local.remove': {
        for (const k of p.keys as string[]) localStore.delete(k);
        return ok({ removed: (p.keys as string[]).length });
      }
      case 'storage.local.keys':
        return ok({ keys: [...localStore.keys()].sort() });
      case 'storage.sync.set': {
        if (!granted.includes('storage.sync')) {
          return err(BRIDGE_ERROR_CODES.PERMISSION_DENIED, 'PERMISSION_DENIED', 'storage.sync denied');
        }
        for (const [k, v] of Object.entries(p.items as Record<string, string>)) syncStore.set(k, v);
        return ok({ updated: Object.keys(p.items).length, revision: syncStore.size });
      }
      case 'storage.sync.get': {
        const items: Record<string, string | null> = {};
        for (const k of p.keys as string[]) items[k] = syncStore.get(k) ?? null;
        return ok({ items });
      }
      case 'storage.sync.remove': {
        for (const k of p.keys as string[]) syncStore.delete(k);
        return ok({ removed: (p.keys as string[]).length });
      }
      case 'storage.sync.keys':
        return ok({ keys: [...syncStore.keys()].sort() });
      case 'vault.set':
        vaultStore.set(String(p.key), String(p.value));
        return ok({ ok: true });
      case 'vault.get':
        return ok({ value: vaultStore.get(String(p.key)) ?? null });
      case 'vault.delete':
        return ok({ deleted: vaultStore.delete(String(p.key)) });
      case 'net.fetch': {
        if (opts.offline) {
          return err(BRIDGE_ERROR_CODES.OFFLINE_UNAVAILABLE, 'OFFLINE_UNAVAILABLE', 'Device is offline');
        }
        const url = new URL(String(p.url));
        if (url.hostname !== 'api.fabushi.app') {
          return err(BRIDGE_ERROR_CODES.NETWORK_BLOCKED, 'NETWORK_BLOCKED', `Host ${url.hostname} not in allowHosts`);
        }
        return ok({ status: 200, ok: true, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' });
      }
      case 'ui.toast':
        toasts.push({ message: String(p.message), level: String(p.level ?? 'info') });
        return ok({ shown: true });
      case 'ui.modal':
        return ok({ buttonId: p.buttons?.[0]?.id ?? 'ok' });
      case 'ui.setChrome':
        chromeUpdates.push(p);
        return ok({ updated: true });
      case 'ui.haptics':
        return ok({ ok: true });
      case 'ui.openExternal':
        return ok({ opened: true });
      case 'ui.close':
        return ok({ closed: true });
      case 'chat.sendCard':
        return ok({ sent: true, messageId: 1001 });
      case 'chat.sendData':
        sentData.push(String(p.data));
        return ok({ sent: true });
      case 'ai.registerTools':
        for (const t of p.tools as Array<{ name: string }>) registeredTools.push(t.name);
        return ok({ registered: registeredTools.slice() });
      case 'ai.unregisterTools':
        return ok({ unregistered: p.names });
      case 'ai.emitState':
        emittedStates.push(p.state as Record<string, unknown>);
        return ok({ updated: true });
      case 'workflow.trigger':
        return ok({ runId: 'wf_run_01', status: 'queued' });
      default:
        return err(BRIDGE_ERROR_CODES.METHOD_NOT_FOUND, 'METHOD_NOT_FOUND', `Unknown method ${req.method}`);
    }
  };

  const mem = createMemoryTransport(handler);
  return { mem, toasts, chromeUpdates, sentData, registeredTools, emittedStates };
}

describe('fabushi.host.v1 bridge RPC round-trip & capability degradation', () => {
  it('completes storage, vault, net.fetch, ui, chat, workflow, and WebMCP tool round-trips', async () => {
    const host = createMockHost();
    const client = new FabushiHostClient({ appId: 'com.fabushi.global-dharma', transport: host.mem.transport });

    const caps = await client.getCapabilities();
    assert.equal(caps.platform, 'ios');
    assert.equal(await client.hasCapability('storage.local'), true);

    await client.storage.local.set({ theme: 'midnight', count: '108' });
    assert.deepEqual(await client.storage.local.get(['theme', 'missing']), { theme: 'midnight', missing: null });
    assert.deepEqual(await client.storage.local.keys(), ['count', 'theme']);
    await client.storage.local.remove(['count']);
    assert.deepEqual(await client.storage.local.keys(), ['theme']);

    await client.storage.sync.set({ streak: '7' });
    assert.deepEqual(await client.storage.sync.get(['streak']), { streak: '7' });

    await client.vault.set('token', 'sec_123');
    assert.equal(await client.vault.get('token'), 'sec_123');
    assert.deepEqual(await client.vault.delete('token'), { deleted: true });

    const okFetch = await client.net.fetch({ url: 'https://api.fabushi.app/v1/merit', method: 'GET' });
    assert.equal(okFetch.status, 200);

    await assert.rejects(
      () => client.net.fetch({ url: 'https://evil.example.com/steal', method: 'GET' }),
      (err: unknown) => err instanceof FabushiBridgeError && err.code === BRIDGE_ERROR_CODES.NETWORK_BLOCKED,
    );

    await client.ui.toast('Merit dedicated', 'success');
    assert.equal(host.toasts[0]?.message, 'Merit dedicated');
    const modalRes = await client.ui.modal({ title: 'Confirm', message: 'Dedicate?', buttons: [{ id: 'yes', text: 'Yes' }] });
    assert.equal(modalRes.buttonId, 'yes');

    const card = createUiSchema('Merit').metricCard('m', 'Count', 108).build();
    const sent = await client.chat.sendCard({ uiSchema: card, text: 'Dedicated 108' });
    assert.equal(sent.sent, true);

    const wf = await client.workflow.trigger('daily-merit', { beads: 108 });
    assert.equal(wf.runId, 'wf_run_01');

    // WebMCP register + live host.aiToolInvoke dispatch
    await client.ai.registerTools(
      [
        {
          name: 'dedicate_merit',
          description: 'Dedicate merit',
          inputSchema: { type: 'object' },
          outputSchema: { type: 'object' },
          riskLevel: 'low',
          requiresApproval: false,
        },
      ],
      async (toolName, args) => ({ ok: true, toolName, echoed: args.region }),
    );
    assert.deepEqual(host.registeredTools, ['dedicate_merit']);

    host.mem.emitEvent('host.aiToolInvoke', {
      callId: 'call_99',
      toolName: 'dedicate_merit',
      arguments: { region: 'Global' },
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal((host.emittedStates[0]?.__aiToolResult as any)?.output?.echoed, 'Global');

    client.dispose();
  });

  it('enforces CloudStorage quota client-side and degrades gracefully via withCapability()', async () => {
    const host = createMockHost({
      supported: ['theme.read', 'storage.local', 'net.fetch'],
      granted: ['theme.read', 'storage.local', 'net.fetch'],
      offline: true,
    });
    const client = new FabushiHostClient({ appId: 'com.fabushi.test', transport: host.mem.transport });

    // Oversized value (> 4096 bytes) rejected immediately with QUOTA_EXCEEDED
    assert.throws(
      () => client.storage.sync.set({ huge: 'x'.repeat(4097) }),
      (err: unknown) => err instanceof FabushiBridgeError && err.code === BRIDGE_ERROR_CODES.QUOTA_EXCEEDED,
    );

    // Unsupported capability falls back cleanly without throwing
    const hapticsResult = await client.withCapability(
      'ui.haptics',
      async () => 'vibrated',
      (reason) => `fallback:${reason}`,
    );
    assert.match(hapticsResult, /^fallback:/);

    // Offline net.fetch falls back cleanly to local cached data
    const fetchResult = await client.withCapability(
      'net.fetch',
      async () => (await client.net.fetch({ url: 'https://api.fabushi.app/sync', method: 'GET' })).body,
      () => '{"cached":true}',
    );
    assert.equal(fetchResult, '{"cached":true}');

    client.dispose();
  });

  it('auto-detects iOS WKWebView, Android NativeBridge, iframe postMessage, and Web Worker transports', async () => {
    // 1. iOS WKWebView
    const iosPosted: unknown[] = [];
    const iosEnv: any = {
      webkit: { messageHandlers: { fabushiHost: { postMessage: (m: unknown) => iosPosted.push(m) } } },
    };
    const iosT = detectTransport(iosEnv);
    assert.equal(iosT.kind, 'wkwebview');
    const iosReplies: unknown[] = [];
    const unsubIos = iosT.subscribe((m) => iosReplies.push(m));
    iosT.send({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: '1', appId: 'a.b', method: 'ui.close', params: {} });
    iosEnv.__fabushiHostReceive(JSON.stringify({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: '1', ok: true, result: {} }));
    assert.equal(iosPosted.length, 1);
    assert.equal(iosReplies.length, 1);
    unsubIos();

    // 2. Android WebView
    const androidPosted: string[] = [];
    const androidEnv: any = {
      FabushiNativeBridge: { postMessage: (s: string) => androidPosted.push(s) },
    };
    const androidT = detectTransport(androidEnv);
    assert.equal(androidT.kind, 'android');
    androidT.send({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: '2', appId: 'a.b', method: 'ui.close', params: {} });
    assert.equal(JSON.parse(androidPosted[0]!).id, '2');

    // 3. Iframe postMessage
    const iframePosted: unknown[] = [];
    const iframeEnv: any = {
      parent: { postMessage: (m: unknown) => iframePosted.push(m) },
    };
    const iframeT = detectTransport(iframeEnv);
    assert.equal(iframeT.kind, 'postMessage');
    iframeT.send({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: '3', appId: 'a.b', method: 'ui.close', params: {} });
    assert.equal(iframePosted.length, 1);

    // 4. Web Worker
    const workerPosted: unknown[] = [];
    const workerEnv: any = { postMessage: (m: unknown) => workerPosted.push(m) };
    const workerT = detectTransport(workerEnv);
    assert.equal(workerT.kind, 'worker');
    workerT.send({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: '4', appId: 'a.b', method: 'ui.close', params: {} });
    assert.equal(workerPosted.length, 1);
  });

  it('bridges legacy window.Telegram.WebApp calls transparently onto fabushi.host.v1', async () => {
    const host = createMockHost();
    const client = new FabushiHostClient({ appId: 'com.fabushi.legacy', transport: host.mem.transport });
    const fakeWindow: Record<string, any> = {};
    const tg = installTelegramWebAppShim(client, fakeWindow);

    assert.equal(fakeWindow.Telegram.WebApp, tg);
    tg.ready();
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(tg.colorScheme, 'dark');
    assert.equal(tg.initData, 'user=%7B%22id%22%3A42%7D');

    tg.MainButton.setText('Offer Incense').show();
    tg.sendData('{"merit":108}');
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(host.sentData[0], '{"merit":108}');
    assert.ok(host.chromeUpdates.some((u: any) => u.mainButton?.text === 'Offer Incense'));

    await new Promise<void>((resolve, reject) => {
      tg.CloudStorage.setItem('mantra', 'om', (err, ok) => {
        if (err) return reject(err);
        assert.equal(ok, true);
        tg.CloudStorage.getItem('mantra', (err2, val) => {
          if (err2) return reject(err2);
          assert.equal(val, 'om');
          resolve();
        });
      });
    });

    let themeEvents = 0;
    tg.onEvent('themeChanged', () => themeEvents++);
    host.mem.emitEvent('host.themeChanged', { colorScheme: 'light', theme: { bg_color: '#ffffff' } });
    assert.equal(themeEvents, 1);
    assert.equal(tg.colorScheme, 'light');

    client.dispose();
  });
});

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

  it('extracts WebMCP file attachments, converts to File, and injects into <input type="file"> without OS picker', async () => {
    const sdk = await import('../src/index.ts');

    // 1. Host-injected `_fabushi_files` base64 attachment
    const extracted = sdk.extractWebMcpFiles({
      _fabushi_files: [
        {
          file_name: '/unsafe/dir/sutra.txt',
          mime_type: 'text/plain; charset=utf-8',
          size_bytes: 13,
          sha256: 'abc123',
          encoding: 'base64',
          content_base64: 'SGVsbG8gRGhhcm1hIQ==',
          text_preview: 'Hello Dharma!',
          inline_content_available: true,
        },
      ],
    });
    assert.equal(extracted.length, 1);
    assert.equal(extracted[0]?.file_name, 'sutra.txt');
    assert.equal(extracted[0]?.sha256, 'abc123');

    const file = sdk.attachmentToFile(extracted[0]!);
    assert.equal(file.name, 'sutra.txt');
    assert.equal(file.size, 13);
    assert.equal(await file.text(), 'Hello Dharma!');

    // 2. Inline `file_name` + `file_text`
    const inlineFiles = sdk.extractWebMcpFiles({
      file_name: '回向.md',
      file_text: '愿以此功德，普及于一切。',
      file_mime_type: 'text/markdown',
    });
    assert.equal(inlineFiles.length, 1);
    assert.equal(inlineFiles[0]?.encoding, 'utf8');
    const inlineFile = sdk.attachmentToFile(inlineFiles[0]!);
    assert.equal(inlineFile.name, '回向.md');
    assert.equal(await inlineFile.text(), '愿以此功德，普及于一切。');

    // 3. Metadata-only large file extracts cleanly but fails closed on attachmentToFile()
    const metaOnly = sdk.extractWebMcpFiles({
      _fabushi_files: [
        {
          file_name: 'archive.zip',
          mime_type: 'application/zip',
          size_bytes: 20 * 1024 * 1024,
          sha256: 'deadbeef',
          encoding: 'metadata_only',
          content_base64: null,
          text_preview: null,
          inline_content_available: false,
        },
      ],
    });
    assert.equal(metaOnly.length, 1);
    assert.equal(metaOnly[0]?.inline_content_available, false);
    assert.throws(() => sdk.attachmentToFile(metaOnly[0]!), /Inline file bytes unavailable/);

    // 4. attachFilesToInput populates files via DataTransfer and fires input + change events
    class FakeDataTransfer {
      private readonly list: File[] = [];
      readonly items = {
        add: (f: File) => {
          this.list.push(f);
        },
      };
      get files(): File[] {
        return this.list;
      }
    }
    const dispatchedEvents: string[] = [];
    const fakeInput = {
      tagName: 'INPUT',
      type: 'file',
      files: null as unknown,
      dispatchEvent(ev: Event) {
        dispatchedEvents.push(ev.type);
        return true;
      },
    };
    const attached = sdk.attachFilesToInput('#file-picker', extracted, {
      document: {
        querySelector: (sel: string) => (sel === '#file-picker' ? fakeInput : null),
      },
      DataTransfer: FakeDataTransfer,
      Event,
    });
    assert.equal(attached.length, 1);
    assert.equal((fakeInput.files as File[]).length, 1);
    assert.equal((fakeInput.files as File[])[0]?.name, 'sutra.txt');
    assert.deepEqual(dispatchedEvents, ['input', 'change']);

    // Fails closed on non-file input or missing selector
    assert.throws(
      () =>
        sdk.attachFilesToInput('#missing', extracted, {
          document: { querySelector: () => null },
          DataTransfer: FakeDataTransfer,
        }),
      /not found/,
    );
    assert.throws(
      () =>
        sdk.attachFilesToInput(
          { tagName: 'INPUT', type: 'text', files: null, dispatchEvent: () => true },
          extracted,
          { DataTransfer: FakeDataTransfer },
        ),
      /expected type="file"/,
    );
  });

  it('automatically mirrors FabushiHostClient.ai tools and state into window.FabushiMiniApp / navigator.modelContext', async () => {
    const host = createMockHost();
    const mirroredTools = new Map<string, { description: string; execute: (args: Record<string, unknown>) => unknown }>();
    const reportedStatuses: Array<Record<string, unknown>> = [];
    let stateProvider: (() => Record<string, unknown>) | null = null;
    let readyCount = 0;

    const sharedModelContext = {
      registerTool(def: { name: string; description: string; execute: (args: Record<string, unknown>) => unknown }) {
        mirroredTools.set(def.name, def);
      },
      unregisterTool(name: string) {
        mirroredTools.delete(name);
      },
      reportStatus(state: Record<string, unknown>) {
        reportedStatuses.push(state);
      },
      setStateProvider(fn: () => Record<string, unknown>) {
        stateProvider = fn;
      },
      notifyReady() {
        readyCount += 1;
      },
    };

    const fakeEnv = {
      FabushiMiniApp: { modelContext: sharedModelContext },
      navigator: { modelContext: sharedModelContext },
    };

    const client = new FabushiHostClient({
      appId: 'com.example.offline-notes',
      transport: host.mem.transport,
      globalEnv: fakeEnv,
    });

    await client.ai.registerTools(
      [
        {
          name: 'import_document',
          description: 'Import a file via WebMCP',
          inputSchema: { type: 'object', properties: { file_path: { type: 'string' } } },
          outputSchema: { type: 'object' },
          riskLevel: 'low',
          requiresApproval: false,
        },
        {
          name: 'clear_notes',
          description: 'Delete all notes',
          inputSchema: { type: 'object' },
          outputSchema: { type: 'object' },
          riskLevel: 'high',
          requiresApproval: true,
        },
      ],
      async (toolName, args) => ({ ok: true, toolName, fileCount: Array.isArray(args._fabushi_files) ? args._fabushi_files.length : 0 }),
    );

    // Deduplicated across FabushiMiniApp.modelContext === navigator.modelContext
    assert.equal(readyCount, 1);
    assert.ok(mirroredTools.has('import_document'));
    assert.ok(mirroredTools.has('clear_notes'));

    // Host WebMCP invocation runs the registered SDK executor seamlessly
    const webMcpResult = (await mirroredTools.get('import_document')!.execute({
      _fabushi_files: [{ file_name: 'a.txt', mime_type: 'text/plain', size_bytes: 3, encoding: 'utf8', text_preview: 'abc', inline_content_available: true }],
    })) as Record<string, unknown>;
    assert.deepEqual(webMcpResult, { ok: true, toolName: 'import_document', fileCount: 1 });

    // emitState mirrors to reportStatus & stateProvider
    await client.ai.emitState({ activeTab: 'notes', noteCount: 5 });
    assert.equal(reportedStatuses.length, 1);
    assert.deepEqual(reportedStatuses[0], { activeTab: 'notes', noteCount: 5 });
    assert.deepEqual(stateProvider?.(), { appId: 'com.example.offline-notes', activeTab: 'notes', noteCount: 5 });

    // Internal host.aiToolInvoke __aiToolResult does NOT pollute WebMCP reportStatus
    host.mem.emitEvent('host.aiToolInvoke', {
      callId: 'c1',
      toolName: 'import_document',
      arguments: { _fabushi_files: [] },
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(reportedStatuses.length, 1);

    // unregisterTools removes from WebMCP registry
    await client.ai.unregisterTools(['import_document']);
    assert.equal(mirroredTools.has('import_document'), false);
    assert.equal(mirroredTools.has('clear_notes'), true);

    // dispose cleans up any remaining mirrored tools
    client.dispose();
    assert.equal(mirroredTools.size, 0);
  });

  it('cooperatively notifies __FABUSHI_WEBMCP_OBSERVE_HOST_RPC__ even with a frozen WKScriptMessageHandler', async () => {
    const nativeSent: unknown[] = [];
    const observed: unknown[] = [];
    const frozenHandler = Object.freeze({
      postMessage(msg: unknown) {
        nativeSent.push(msg);
      },
    });
    const fakeWin: Record<string, any> = {
      webkit: { messageHandlers: { fabushiHost: frozenHandler } },
      __FABUSHI_WEBMCP_OBSERVE_HOST_RPC__: (msg: unknown) => observed.push(msg),
    };
    const transport = detectTransport(fakeWin);
    assert.equal(transport.kind, 'wkwebview');
    const client = new FabushiHostClient({
      appId: 'com.example.frozen-wk',
      transport,
      globalEnv: fakeWin,
      timeoutMs: 200,
    });

    const p = client.ai.emitState({ __aiToolResult: { callId: 'cid_1', toolName: 'ping', ok: true, output: { pong: 1 } } });
    // Reply via __fabushiHostReceive to settle RPC
    const sentReq = nativeSent[0] as HostBridgeRequest;
    assert.ok(sentReq && sentReq.method === 'ai.emitState');
    assert.equal(observed.length, 1);
    assert.equal((observed[0] as HostBridgeRequest).id, sentReq.id);
    fakeWin.__fabushiHostReceive({ protocol: FABUSHI_HOST_PROTOCOL_V1, id: sentReq.id, ok: true, result: { updated: true } });
    await p;
    client.dispose();
  });

  it('supports auth.* and payments.* RPCs, strips untrusted payment overrides, and surfaces typed error codes', async () => {
    const sdk = await import('../src/index.ts');
    assert.strictEqual(sdk.FabushiHostBridge, sdk.FabushiHostClient);
    assert.equal(BRIDGE_ERROR_CODES.AUTH_CANCELLED, -32010);
    assert.equal(BRIDGE_ERROR_CODES.SCOPE_DENIED, -32011);
    assert.equal(BRIDGE_ERROR_CODES.PAYMENT_CANCELLED, -32012);
    assert.equal(BRIDGE_ERROR_CODES.PAYMENT_FAILED, -32013);
    assert.equal(BRIDGE_ERROR_CODES.COMPLIANCE_BLOCKED, -32014);

    const capturedRequests: HostBridgeRequest[] = [];
    const grantedScopes = new Set<string>(['openid']);

    const mem = createMemoryTransport((req): HostBridgeResponse => {
      capturedRequests.push(req);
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
        case 'auth.getInitData':
          return ok({
            initData: 'auth_date=1796600000&open_id=fb_oid_demo&hash=abc123',
            idToken: 'eyJhbGciOiJFUzI1NiIsInR5cCI6ImZhYnVzaGktbWluaWFwcC1pZCtqd3QifQ.payload.sig',
            openId: 'fb_oid_demo',
            unionId: 'fb_uid_org1',
            appId: req.appId,
            authDate: 1796600000,
            expiresAt: 1796600300,
            scopes: [...grantedScopes],
          });
        case 'auth.login':
          if (p.state === 'cancel_me') {
            return err(BRIDGE_ERROR_CODES.AUTH_CANCELLED, 'AUTH_CANCELLED', 'User cancelled login');
          }
          return ok({
            code: 'fb_code_onetime_01',
            expiresIn: 120,
            state: p.state ?? null,
            appId: req.appId,
          });
        case 'auth.requestScope': {
          const requested = (p.scopes ?? []) as string[];
          if (requested.includes('phone')) {
            return err(BRIDGE_ERROR_CODES.SCOPE_DENIED, 'SCOPE_DENIED', 'User denied phone scope');
          }
          for (const s of requested) grantedScopes.add(s);
          return ok({
            appId: req.appId,
            grantedScopes: [...grantedScopes],
            deniedScopes: [],
          });
        }
        case 'auth.getScopes':
          return ok({
            appId: req.appId,
            grantedScopes: [...grantedScopes],
          });
        case 'payments.requestPayment': {
          if (p.payToken === 'tok_ios_fiat_blocked') {
            return err(
              BRIDGE_ERROR_CODES.COMPLIANCE_BLOCKED,
              'COMPLIANCE_BLOCKED',
              'Digital goods on iOS must use Fabushi Stars (XTR)',
            );
          }
          if (p.payToken === 'tok_user_cancelled') {
            return err(BRIDGE_ERROR_CODES.PAYMENT_CANCELLED, 'PAYMENT_CANCELLED', 'User dismissed payment sheet');
          }
          if (p.payToken === 'tok_insufficient') {
            return err(BRIDGE_ERROR_CODES.PAYMENT_FAILED, 'PAYMENT_FAILED', 'Insufficient Stars balance');
          }
          return ok({
            orderId: 'ord_mapp_20261207_01',
            status: 'paid',
            rail: p.preferredRail ?? 'stars',
            currency: 'XTR',
            amountMinor: 500,
            paidAtMs: 1796600123000,
            receiptId: 'rcpt_stars_01',
          });
        }
        case 'payments.getOrderStatus':
          return ok({
            orderId: p.orderId,
            appId: req.appId,
            merchantId: 'mch_cloudbrew',
            merchantName: 'CloudBrew Coffee',
            appName: 'CloudBrew MiniApp',
            status: 'paid',
            goodsType: 'digital',
            currency: 'XTR',
            amountMinor: 500,
            rail: 'stars',
            allowedRails: ['stars'],
            buyerStarsBalance: 1500,
            paidAtMs: 1796600123000,
            receiptId: 'rcpt_stars_01',
            refundedMinor: 0,
          });
        case 'payments.requestSubscription':
          return ok({
            orderId: 'ord_mapp_sub_01',
            status: 'paid',
            rail: p.preferredRail ?? 'stars',
            currency: 'XTR',
            amountMinor: 1200,
            paidAtMs: 1796600200000,
            receiptId: 'rcpt_sub_01',
            subscriptionId: 'sub_mapp_01',
          });
        default:
          return err(BRIDGE_ERROR_CODES.METHOD_NOT_FOUND, 'METHOD_NOT_FOUND', `Unknown method ${req.method}`);
      }
    });

    const client = new sdk.FabushiHostBridge({
      appId: 'com.cloudbrew.coffee',
      transport: mem.transport,
    });

    // 1. auth.getInitData()
    const init = await client.auth.getInitData();
    assert.equal(init.openId, 'fb_oid_demo');
    assert.equal(init.unionId, 'fb_uid_org1');
    assert.deepEqual(init.scopes, ['openid']);

    // 2. auth.login() with PKCE (auto-defaults codeChallengeMethod to S256)
    const login = await client.auth.login({
      codeChallenge: 'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM',
      state: 'csrf_nonce_42',
    });
    assert.equal(login.code, 'fb_code_onetime_01');
    assert.equal(login.expiresIn, 120);
    assert.equal(login.state, 'csrf_nonce_42');
    const loginReq = capturedRequests.find((r) => r.method === 'auth.login');
    assert.deepEqual(loginReq?.params, {
      codeChallenge: 'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM',
      codeChallengeMethod: 'S256',
      state: 'csrf_nonce_42',
    });

    // 3. auth.requestScope() deduplication + auth.getScopes()
    const granted = await client.auth.requestScope(['profile', 'email', 'profile'], 'Sync receipts');
    assert.deepEqual(granted.grantedScopes, ['openid', 'profile', 'email']);
    const scopeReq = capturedRequests.find((r) => r.method === 'auth.requestScope');
    assert.deepEqual(scopeReq?.params, { scopes: ['profile', 'email'], reason: 'Sync receipts' });
    const currentScopes = await client.auth.getScopes();
    assert.deepEqual(currentScopes.grantedScopes, ['openid', 'profile', 'email']);

    // 4. payments.requestPayment() strips untrusted overrides (amount/walletBalance/approveNode)
    const paid = await client.payments.requestPayment({
      payToken: 'eyJ_signed_pay_token',
      preferredRail: 'stars',
      ...({ amount: 1, amountMinor: 0, walletBalance: 999999, approveNode: true } as Record<string, unknown>),
    } as any);
    assert.equal(paid.status, 'paid');
    assert.equal(paid.receiptId, 'rcpt_stars_01');
    const payReq = capturedRequests.find((r) => r.method === 'payments.requestPayment');
    assert.deepEqual(payReq?.params, { payToken: 'eyJ_signed_pay_token', preferredRail: 'stars' });

    // 5. payments.getOrderStatus() & payments.requestSubscription()
    const status = await client.payments.getOrderStatus('ord_mapp_20261207_01');
    assert.equal(status.merchantName, 'CloudBrew Coffee');
    assert.equal(status.buyerStarsBalance, 1500);
    assert.deepEqual(status.allowedRails, ['stars']);

    const sub = await client.payments.requestSubscription({ payToken: 'eyJ_sub_token', preferredRail: 'stars' });
    assert.equal(sub.subscriptionId, 'sub_mapp_01');
    assert.equal(sub.status, 'paid');

    // 6. Error code predicates (-32010..-32014)
    await assert.rejects(
      () => client.auth.login({ state: 'cancel_me' }),
      (e: unknown) => e instanceof FabushiBridgeError && e.isAuthCancelled() && e.code === -32010,
    );
    await assert.rejects(
      () => client.auth.requestScope(['phone']),
      (e: unknown) => e instanceof FabushiBridgeError && e.isScopeDenied() && e.code === -32011,
    );
    await assert.rejects(
      () => client.payments.requestPayment({ payToken: 'tok_user_cancelled' }),
      (e: unknown) => e instanceof FabushiBridgeError && e.isPaymentCancelled() && e.code === -32012,
    );
    await assert.rejects(
      () => client.payments.requestPayment({ payToken: 'tok_insufficient' }),
      (e: unknown) => e instanceof FabushiBridgeError && e.isPaymentFailed() && e.code === -32013,
    );
    await assert.rejects(
      () => client.payments.requestPayment({ payToken: 'tok_ios_fiat_blocked', preferredRail: 'alipay' }),
      (e: unknown) => e instanceof FabushiBridgeError && e.isComplianceBlocked() && e.code === -32014,
    );

    // 7. Client-side fail-closed validation
    await assert.rejects(
      () => client.auth.login({ codeChallenge: 'abc', codeChallengeMethod: 'plain' as any }),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );
    await assert.rejects(
      () => client.auth.requestScope([]),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );
    await assert.rejects(
      () => client.auth.requestScope(['root' as any]),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );
    await assert.rejects(
      () => client.payments.requestPayment({ payToken: '   ' }),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );
    await assert.rejects(
      () => client.payments.requestPayment({ payToken: 'tok_1', preferredRail: 'crypto' as any }),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );
    await assert.rejects(
      () => client.payments.getOrderStatus(''),
      (e: unknown) => e instanceof FabushiBridgeError && e.code === BRIDGE_ERROR_CODES.INVALID_PARAMS,
    );

    // 8. Host events: host.invoiceClosed and host.authScopeChanged
    const receivedInvoices: Array<Record<string, unknown>> = [];
    const receivedScopeChanges: Array<Record<string, unknown>> = [];
    client.on('host.invoiceClosed', (p) => receivedInvoices.push(p));
    client.on('host.authScopeChanged', (p) => receivedScopeChanges.push(p));

    mem.emitEvent('host.invoiceClosed', {
      orderId: 'ord_mapp_20261207_01',
      status: 'paid',
      rail: 'stars',
      receiptId: 'rcpt_stars_01',
    });
    mem.emitEvent('host.authScopeChanged', {
      appId: 'com.cloudbrew.coffee',
      grantedScopes: ['openid', 'profile'],
      revokedScopes: ['email'],
    });
    assert.equal(receivedInvoices.length, 1);
    assert.equal(receivedInvoices[0]?.status, 'paid');
    assert.equal(receivedScopeChanges.length, 1);
    assert.deepEqual(receivedScopeChanges[0]?.revokedScopes, ['email']);

    client.dispose();
  });

  it('routes Telegram.WebApp.openInvoice through payments.requestPayment and falls back to web_app_open_invoice', async () => {
    const paymentCalls: Array<Record<string, unknown>> = [];
    const mem = createMemoryTransport((req): HostBridgeResponse => {
      if (req.method === 'payments.requestPayment') {
        const p = req.params as Record<string, unknown>;
        paymentCalls.push(p);
        if (p.payToken === 'tok_cancel') {
          return {
            protocol: FABUSHI_HOST_PROTOCOL_V1,
            id: req.id,
            ok: false,
            error: {
              code: BRIDGE_ERROR_CODES.PAYMENT_CANCELLED,
              kind: 'PAYMENT_CANCELLED',
              message: 'Cancelled',
            },
          };
        }
        return {
          protocol: FABUSHI_HOST_PROTOCOL_V1,
          id: req.id,
          ok: true,
          result: {
            orderId: 'ord_mapp_tg_01',
            status: 'paid',
            rail: p.preferredRail ?? 'stars',
            currency: 'XTR',
            amountMinor: 200,
            receiptId: 'rcpt_tg_01',
          },
        };
      }
      return {
        protocol: FABUSHI_HOST_PROTOCOL_V1,
        id: req.id,
        ok: false,
        error: {
          code: BRIDGE_ERROR_CODES.METHOD_NOT_FOUND,
          kind: 'METHOD_NOT_FOUND',
          message: `Unknown method ${req.method}`,
        },
      };
    });

    const client = new FabushiHostClient({ appId: 'com.fabushi.shop', transport: mem.transport });
    const fakeWindow: Record<string, any> = {};
    const tg = installTelegramWebAppShim(client, fakeWindow);

    const invoiceEvents: unknown[] = [];
    tg.onEvent('invoiceClosed', (ev) => invoiceEvents.push(ev));

    // 1. Direct URL with pay_token & rail query parameters -> paid
    const paidStatus = await new Promise<string>((resolve) => {
      tg.openInvoice('https://pay.fabushi.app/checkout?pay_token=eyJ_url_token&rail=alipay', (status) => resolve(status));
    });
    assert.equal(paidStatus, 'paid');
    assert.deepEqual(paymentCalls[0], { payToken: 'eyJ_url_token', preferredRail: 'alipay' });
    assert.equal((invoiceEvents[0] as any)?.status, 'paid');
    assert.equal((invoiceEvents[0] as any)?.orderId, 'ord_mapp_tg_01');

    // 2. Cancelled payment -> cancelled
    const cancelStatus = await new Promise<string>((resolve) => {
      tg.openInvoice('tok_cancel', (status) => resolve(status));
    });
    assert.equal(cancelStatus, 'cancelled');
    assert.equal((invoiceEvents[1] as any)?.status, 'cancelled');

    // 3. Empty token fails closed immediately
    let emptyStatus = '';
    tg.openInvoice('   ', (status) => {
      emptyStatus = status;
    });
    assert.equal(emptyStatus, 'failed');

    // 4. host.authScopeChanged forwards cleanly to Telegram shim
    const scopeEvents: unknown[] = [];
    tg.onEvent('authScopeChanged', (ev) => scopeEvents.push(ev));
    mem.emitEvent('host.authScopeChanged', { appId: 'com.fabushi.shop', grantedScopes: ['openid', 'profile'] });
    assert.equal(scopeEvents.length, 1);

    client.dispose();

    // 5. Legacy host lacking payments.requestPayment falls back to TelegramWebviewProxy.postEvent('web_app_open_invoice')
    const legacyEvents: Array<{ eventType: string; eventData?: string }> = [];
    const legacyMem = createMemoryTransport((req): HostBridgeResponse => ({
      protocol: FABUSHI_HOST_PROTOCOL_V1,
      id: req.id,
      ok: false,
      error: {
        code: BRIDGE_ERROR_CODES.METHOD_NOT_FOUND,
        kind: 'METHOD_NOT_FOUND',
        message: 'Not implemented on legacy host',
      },
    }));
    const legacyClient = new FabushiHostClient({ appId: 'com.fabushi.legacy-pay', transport: legacyMem.transport });
    const legacyWindow: Record<string, any> = {
      TelegramWebviewProxy: {
        postEvent: (eventType: string, eventData?: string) => legacyEvents.push({ eventType, eventData }),
      },
    };
    const legacyTg = installTelegramWebAppShim(legacyClient, legacyWindow);
    const legacyInvoicePromise = new Promise<string>((resolve) => {
      legacyTg.openInvoice('inv_legacy_slug', (status) => resolve(status));
    });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(legacyEvents.length, 1);
    assert.equal(legacyEvents[0]?.eventType, 'web_app_open_invoice');
    assert.equal(JSON.parse(legacyEvents[0]!.eventData!).slug, 'inv_legacy_slug');

    // Host later delivers host.invoiceClosed -> invokes pending callback & event
    legacyMem.emitEvent('host.invoiceClosed', { url: 'inv_legacy_slug', status: 'paid', orderId: 'ord_legacy_1' });
    assert.equal(await legacyInvoicePromise, 'paid');

    legacyClient.dispose();
  });

  it('subscribes to host.stateInvalidated via onStateInvalidated() and preserves host_handle metadata', async () => {
    const sdk = await import('../src/index.ts');
    const host = createMockHost();
    const client = new FabushiHostClient({
      appId: 'com.fabushi.global-dharma',
      transport: host.mem.transport,
    });

    const received: Array<Record<string, unknown>> = [];
    const unsub = client.onStateInvalidated((payload) => {
      received.push(payload);
    });

    host.mem.emitEvent(sdk.HOST_EVENT_STATE_INVALIDATED, {
      appId: 'com.fabushi.global-dharma',
      tool: 'dedicate_merit',
      mutatedKeys: ['fabushi:global-dharma:state:v1'],
      updatedAtMs: 1_796_601_600_000,
    });

    assert.equal(received.length, 1);
    assert.equal(received[0]?.tool, 'dedicate_merit');
    assert.deepEqual(received[0]?.mutatedKeys, ['fabushi:global-dharma:state:v1']);

    unsub();
    host.mem.emitEvent(sdk.HOST_EVENT_STATE_INVALIDATED, { tool: 'stop_dharma' });
    assert.equal(received.length, 1);

    const handleAtts = sdk.extractWebMcpFiles({
      _fabushi_files: [
        {
          handle_id: 42,
          file_name: 'large_sutra.txt',
          mime_type: 'text/plain; charset=utf-8',
          size_bytes: 8 * 1024 * 1024,
          sha256: 'feedbeef',
          encoding: 'host_handle',
          inline_content_available: false,
          streaming_handle_available: true,
        },
      ],
    });
    assert.equal(handleAtts.length, 1);
    assert.equal(handleAtts[0]?.encoding, 'host_handle');
    assert.equal(handleAtts[0]?.handle_id, 42);
    assert.equal(handleAtts[0]?.streaming_handle_available, true);

    client.dispose();
  });

  it('calls payments.getEntitlement and returns verified offline lease fields', async () => {
    const requests: HostBridgeRequest[] = [];
    const mem = createMemoryTransport((req) => {
      requests.push(req);
      if (req.method === 'payments.getEntitlement') {
        assert.equal((req.params as Record<string, unknown>).deviceId, 'dev_mac_01');
        return {
          protocol: FABUSHI_HOST_PROTOCOL_V1,
          id: req.id,
          ok: true,
          result: {
            appId: req.appId,
            entitled: true,
            entitlementKind: 'purchased',
            orderId: 'ord_mapp_ent_1',
            deviceId: 'dev_mac_01',
            entitlementToken: 'eyJ.eyJ.sig',
            issuedAt: 1765000000,
            expiresAt: 1765604800,
            offlineVerified: false,
          },
        };
      }
      return {
        protocol: FABUSHI_HOST_PROTOCOL_V1,
        id: req.id,
        ok: true,
        result: {},
      };
    });

    const client = new FabushiHostClient({
      appId: 'com.acme.pro-plugin',
      transport: mem.transport,
    });
    const ent = await client.payments.getEntitlement('dev_mac_01');
    assert.equal(ent.entitled, true);
    assert.equal(ent.entitlementKind, 'purchased');
    assert.equal(ent.orderId, 'ord_mapp_ent_1');
    assert.equal(ent.deviceId, 'dev_mac_01');
    assert.equal(requests.some((r) => r.method === 'payments.getEntitlement'), true);
    client.dispose();
  });
});



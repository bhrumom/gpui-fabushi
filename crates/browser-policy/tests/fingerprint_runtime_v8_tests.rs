//! Real V8 (Node.js) sandbox execution verification for `build_fingerprint_stealth_js`.
//!
//! Runs the exact generated JavaScript payload inside isolated `vm.createContext` sandboxes
//! with realistic browser prototype chains (`Navigator`, `Screen`, `HTMLCanvasElement`,
//! `CanvasRenderingContext2D`, `WebGLRenderingContext`, `WebGL2RenderingContext`,
//! `AudioBuffer`, `AnalyserNode`, `DOMRect`, `Element`, `Range`, `MediaDevices`,
//! `HTMLIFrameElement`, `RTCPeerConnection`) to verify zero syntax/runtime errors,
//! `[native code]` masking, idempotency, determinism, cross-seed isolation, and iframe propagation.

use std::io::Write;
use std::process::{Command, Stdio};

use browser_policy::{
    WebRtcPolicyMode, build_fingerprint_stealth_js, derive_seed_hex_from_bytes,
    derive_stable_media_device_id, instantiate_template,
};

#[test]
fn stealth_js_executes_cleanly_in_real_v8_and_enforces_all_anti_detect_invariants() {
    let node_ok = Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !node_ok {
        return;
    }

    let seed_a = derive_seed_hex_from_bytes(b"v8-sandbox-profile-a");
    let seed_b = derive_seed_hex_from_bytes(b"v8-sandbox-profile-b");

    let mut prof_a =
        instantiate_template("macos_15_m3_pro", "v8-a", "Mac A", 156, &seed_a).unwrap();
    prof_a.webrtc_mode = WebRtcPolicyMode::Disabled;
    let prof_b =
        instantiate_template("macos_15_m3_pro", "v8-b", "Mac B", 156, &seed_b).unwrap();

    let js_a = build_fingerprint_stealth_js(&prof_a);
    let js_b = build_fingerprint_stealth_js(&prof_b);
    let expected_mic_id = derive_stable_media_device_id(&seed_a, "audioinput", 0);

    let payload = serde_json::json!({
        "jsA": js_a,
        "jsB": js_b,
        "expectedMicId": expected_mic_id,
        "expectedRenderer": prof_a.webgl.unmasked_renderer,
        "expectedVendor": prof_a.webgl.unmasked_vendor,
    });

    let harness = r#"
'use strict';
const assert = require('assert');
const vm = require('vm');
const fs = require('fs');

const input = JSON.parse(fs.readFileSync(0, 'utf8'));

function makeMockWindow(includeChildIframe) {
  const sandbox = {};
  sandbox.window = sandbox;
  sandbox.Buffer = Buffer;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(`
    'use strict';
    globalThis.Function = Function;
    globalThis.Uint8Array = Uint8Array;
    globalThis.Float32Array = Float32Array;
    globalThis.RTCPeerConnection = function RTCPeerConnection() {};
    globalThis.webkitRTCPeerConnection = function webkitRTCPeerConnection() {};

    function Navigator() {}
    Object.defineProperty(Navigator.prototype, 'webdriver', { get() { return true; }, configurable: true });
    globalThis.Navigator = Navigator;
    globalThis.navigator = Object.create(Navigator.prototype);

    function MediaDevices() {}
    MediaDevices.prototype.enumerateDevices = function enumerateDevices() { return Promise.resolve([]); };
    globalThis.MediaDevices = MediaDevices;
    globalThis.navigator.mediaDevices = Object.create(MediaDevices.prototype);

    function Screen() {}
    globalThis.Screen = Screen;
    globalThis.screen = Object.create(Screen.prototype);

    // Simulate CEF OSR tell: outerHeight === innerHeight === 800 initially.
    Object.defineProperty(globalThis, 'innerWidth', { get() { return 1280; }, configurable: true });
    Object.defineProperty(globalThis, 'innerHeight', { get() { return 800; }, configurable: true });
    Object.defineProperty(globalThis, 'outerWidth', { get() { return 1280; }, configurable: true });
    Object.defineProperty(globalThis, 'outerHeight', { get() { return 800; }, configurable: true });

    function CanvasRenderingContext2D() {}
    CanvasRenderingContext2D.prototype.getImageData = function getImageData(sx, sy, sw, sh) {
      const data = new Uint8ClampedArray(sw * sh * 4);
      for (let i = 0; i < sw * sh; i++) {
        if (i >= 4) {
          data[i * 4] = 120;
          data[i * 4 + 1] = 140;
          data[i * 4 + 2] = 160;
          data[i * 4 + 3] = 255;
        }
      }
      return { width: sw, height: sh, data };
    };
    CanvasRenderingContext2D.prototype.drawImage = function drawImage(src) { this._src = src; };
    CanvasRenderingContext2D.prototype.putImageData = function putImageData(img) { this._written = img; };
    CanvasRenderingContext2D.prototype.measureText = function measureText(t) { return { width: t.length * 7.5 }; };
    globalThis.CanvasRenderingContext2D = CanvasRenderingContext2D;

    function HTMLCanvasElement() { this.width = 16; this.height = 16; this._ctx = Object.create(CanvasRenderingContext2D.prototype); }
    HTMLCanvasElement.prototype.getContext = function getContext() { return this._ctx; };
    HTMLCanvasElement.prototype.toDataURL = function toDataURL() {
      const img = this._ctx._written || this._ctx.getImageData(0, 0, this.width, this.height);
      return 'data:image/png;base64,' + Buffer.from(img.data).toString('base64');
    };
    HTMLCanvasElement.prototype.toBlob = function toBlob(cb) { cb({ size: 64 }); };
    globalThis.HTMLCanvasElement = HTMLCanvasElement;
    globalThis.document = {
      createElement(tag) {
        if (tag === 'canvas') return new HTMLCanvasElement();
        return {};
      }
    };

    function WebGLRenderingContext() {}
    WebGLRenderingContext.prototype.getParameter = function getParameter() { return 'raw-gl'; };
    WebGLRenderingContext.prototype.readPixels = function readPixels(x, y, w, h, f, t, arr) {
      for (let i = 0; i < arr.length; i += 4) { arr[i] = 100; arr[i + 1] = 110; arr[i + 2] = 120; arr[i + 3] = 255; }
    };
    globalThis.WebGLRenderingContext = WebGLRenderingContext;

    function WebGL2RenderingContext() {}
    WebGL2RenderingContext.prototype.getParameter = function getParameter() { return 'raw-gl2'; };
    WebGL2RenderingContext.prototype.readPixels = WebGLRenderingContext.prototype.readPixels;
    globalThis.WebGL2RenderingContext = WebGL2RenderingContext;

    function AudioBuffer() { this._ch0 = new Float32Array(256).fill(0.5); }
    AudioBuffer.prototype.getChannelData = function getChannelData() { return this._ch0; };
    AudioBuffer.prototype.copyFromChannel = function copyFromChannel(dest) { dest.fill(0.5); };
    globalThis.AudioBuffer = AudioBuffer;

    function AnalyserNode() {}
    AnalyserNode.prototype.getFloatFrequencyData = function getFloatFrequencyData(arr) { arr.fill(-40.0); };
    globalThis.AnalyserNode = AnalyserNode;

    function DOMRect(x, y, w, h) { this.x = x; this.y = y; this.width = w; this.height = h; this.left = x; this.top = y; this.right = x + w; this.bottom = y + h; }
    globalThis.DOMRect = DOMRect;

    function Element() {}
    Element.prototype.getBoundingClientRect = function getBoundingClientRect() { return new DOMRect(10, 20, 100, 40); };
    Element.prototype.getClientRects = function getClientRects() { return [new DOMRect(10, 20, 100, 40)]; };
    globalThis.Element = Element;

    function Range() {}
    Range.prototype.getBoundingClientRect = Element.prototype.getBoundingClientRect;
    Range.prototype.getClientRects = Element.prototype.getClientRects;
    globalThis.Range = Range;
  `, ctx);

  const childWin = includeChildIframe ? makeMockWindow(false) : null;
  ctx._childWin = childWin;
  vm.runInContext(`
    function HTMLIFrameElement() {}
    Object.defineProperty(HTMLIFrameElement.prototype, 'contentWindow', {
      get() { return globalThis._childWin; },
      configurable: true
    });
    globalThis.HTMLIFrameElement = HTMLIFrameElement;
  `, ctx);

  return ctx;
}

(async () => {
  const winA = makeMockWindow(true);
  const winB = makeMockWindow(false);

  // Execute twice on winA to verify idempotency.
  vm.runInContext(input.jsA, winA);
  vm.runInContext(input.jsA, winA);
  vm.runInContext(input.jsB, winB);

  // 1. Native toString masking + prototype cleanliness.
  assert.strictEqual(winA.Function.prototype.toString.toString(), 'function toString() { [native code] }');
  assert.strictEqual(
    Object.getOwnPropertyDescriptor(winA.Navigator.prototype, 'webdriver').get.toString(),
    'function get webdriver() { [native code] }'
  );
  assert.strictEqual(
    winA.CanvasRenderingContext2D.prototype.getImageData.toString(),
    'function getImageData() { [native code] }'
  );
  assert.strictEqual(
    winA.WebGLRenderingContext.prototype.getParameter.toString(),
    'function getParameter() { [native code] }'
  );
  assert.strictEqual(
    winA.MediaDevices.prototype.enumerateDevices.toString(),
    'function enumerateDevices() { [native code] }'
  );
  assert.throws(() => winA.Function.prototype.toString.call(null), /TypeError/);
  assert.deepStrictEqual(
    Object.getOwnPropertyNames(winA.navigator).filter((k) => k !== 'mediaDevices'),
    []
  );

  // 2. Navigator & Client Hints.
  assert.strictEqual(winA.navigator.webdriver, false);
  assert.strictEqual(winA.navigator.platform, 'MacIntel');
  assert.strictEqual(winA.navigator.hardwareConcurrency, 12);
  assert.strictEqual(winA.navigator.deviceMemory, 8);
  assert.strictEqual(winA.navigator.maxTouchPoints, 0);
  assert.strictEqual(winA.navigator.vendor, 'Google Inc.');
  assert.strictEqual(Object.isFrozen(winA.navigator.languages), true);
  assert.deepStrictEqual(Array.from(winA.navigator.languages), ['en-US', 'en']);
  const hev = await winA.navigator.userAgentData.getHighEntropyValues(['architecture', 'platformVersion']);
  assert.strictEqual(hev.architecture, 'arm');
  assert.strictEqual(hev.platformVersion, '15.2.0');

  // 3. OSR Screen & Window Geometry.
  assert.strictEqual(winA.screen.width, 1512);
  assert.strictEqual(winA.screen.height, 982);
  assert.strictEqual(winA.screen.availHeight, 919);
  assert.strictEqual(winA.devicePixelRatio, 2);
  assert.strictEqual(winA.outerHeight - winA.innerHeight, 88);

  // 4. Canvas 2D determinism, transparent pixel preservation, and seed isolation.
  const canvasA = new winA.HTMLCanvasElement();
  const canvasB = new winB.HTMLCanvasElement();
  const imgA1 = canvasA.getContext('2d').getImageData(0, 0, 16, 16);
  const imgA2 = canvasA.getContext('2d').getImageData(0, 0, 16, 16);
  const imgB = canvasB.getContext('2d').getImageData(0, 0, 16, 16);
  assert.deepStrictEqual(Array.from(imgA1.data.slice(0, 16)), new Array(16).fill(0));
  assert.deepStrictEqual(Array.from(imgA1.data), Array.from(imgA2.data));
  assert.notDeepStrictEqual(Array.from(imgA1.data), Array.from(imgB.data));
  assert.strictEqual(canvasA.toDataURL(), canvasA.toDataURL());
  assert.notStrictEqual(canvasA.toDataURL(), canvasB.toDataURL());

  // 5. WebGL & WebGL2.
  const glA = Object.create(winA.WebGLRenderingContext.prototype);
  assert.strictEqual(glA.getParameter(37445), input.expectedVendor);
  assert.strictEqual(glA.getParameter(37446), input.expectedRenderer);
  assert.strictEqual(glA.getParameter(3379), 16384);
  const glPxA = new winA.Uint8Array(256);
  const glPxB = new winB.Uint8Array(256);
  glA.readPixels(0, 0, 8, 8, 0, 0, glPxA);
  Object.create(winB.WebGL2RenderingContext.prototype).readPixels(0, 0, 8, 8, 0, 0, glPxB);
  assert.notDeepStrictEqual(Array.from(glPxA), Array.from(glPxB));

  // 6. WebAudio dedup + copyFromChannel parity.
  const abA = new winA.AudioBuffer();
  const ch1 = abA.getChannelData(0);
  const snapshot1 = ch1[0];
  const ch2 = abA.getChannelData(0);
  assert.strictEqual(ch2[0], snapshot1, 'WeakSet must prevent double perturbation');
  const copied = new winA.Float32Array(256);
  abA.copyFromChannel(copied, 0, 0);
  assert.ok(Math.abs(copied[0] - snapshot1) < 1e-12);

  // 7. DOM ClientRects mathematical consistency & seed isolation.
  const rectA = Object.create(winA.Element.prototype).getBoundingClientRect();
  const rectB = Object.create(winB.Element.prototype).getBoundingClientRect();
  assert.ok(rectA instanceof winA.DOMRect);
  assert.ok(Math.abs((rectA.right - rectA.left) - rectA.width) < 1e-12);
  assert.ok(Math.abs((rectA.bottom - rectA.top) - rectA.height) < 1e-12);
  assert.notStrictEqual(rectA.x, rectB.x);

  // 8. Font measureText noise.
  const mA = canvasA.getContext('2d').measureText('Hello World');
  const mB = canvasB.getContext('2d').measureText('Hello World');
  assert.notStrictEqual(mA.width, mB.width);

  // 9. MediaDevices enumeration matches Rust derive_stable_media_device_id.
  const devices = await winA.navigator.mediaDevices.enumerateDevices();
  assert.strictEqual(devices.length, 3);
  assert.strictEqual(devices[0].deviceId, input.expectedMicId);
  assert.strictEqual(devices[0].label, '');

  // 10. WebRTC Disabled guard on profA, preserved on profB.
  assert.strictEqual(winA.RTCPeerConnection, undefined);
  assert.strictEqual(winA.webkitRTCPeerConnection, undefined);
  assert.strictEqual(typeof winB.RTCPeerConnection, 'function');

  // 11. Same-origin iframe propagation AND cross-realm Function.prototype.toString masking.
  const iframe = Object.create(winA.HTMLIFrameElement.prototype);
  const child = iframe.contentWindow;
  assert.strictEqual(child.navigator.webdriver, false);
  assert.strictEqual(child.navigator.platform, 'MacIntel');
  assert.strictEqual(child.outerHeight - child.innerHeight, 88);
  assert.strictEqual(
    winA.Function.prototype.toString.call(child.WebGLRenderingContext.prototype.getParameter),
    'function getParameter() { [native code] }'
  );
  assert.strictEqual(
    child.Function.prototype.toString.call(child.WebGLRenderingContext.prototype.getParameter),
    'function getParameter() { [native code] }'
  );
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    let mut child = Command::new("node")
        .arg("-e")
        .arg(harness)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node");

    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .expect("write payload to node stdin");

    let output = child.wait_with_output().expect("wait node");
    assert!(
        output.status.success(),
        "V8 verification failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

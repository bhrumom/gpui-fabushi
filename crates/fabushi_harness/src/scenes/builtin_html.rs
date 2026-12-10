//! Built-in companion interactive WebGL2/Three.js code scenes, video-stage HTML wrapper,
//! and the non-invasive Fabushi Douyin Scene Bridge injector.

use serde::{Deserialize, Serialize};

/// Determines whether wheel/scroll gestures over the live WebView stage switch vertical
/// Douyin scenes (`Browse`) or pass straight into the 3D scene camera (`Explore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SceneInteractionMode {
    /// Default Douyin-style swipe/scroll browsing: vertical wheel & Up/Down keys switch scenes.
    #[default]
    Browse,
    /// Full 3D interactive exploration: drag/wheel/keyboard go straight to the code scene.
    Explore,
}

impl SceneInteractionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browse => "browse",
            Self::Explore => "explore",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("explore") {
            Self::Explore
        } else {
            Self::Browse
        }
    }
}

fn escape_html_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Rewrites external Three.js r180 CDN importmap entries to our fast local loopback vendor
/// module, guards suspended WebAudio clocks for smooth autoplay, and injects the non-invasive
/// `window.__FABUSHI_SCENE_HOST__` bridge for Douyin vertical switching and native controls.
pub fn prepare_scene_html_for_runtime(
    raw_html: &str,
    vendor_three_url: &str,
    events_url: &str,
    scene_slug: &str,
    autoplay: bool,
    interaction_mode: SceneInteractionMode,
) -> String {
    let mut html = raw_html.to_string();

    // 1. Rewire pinned Three.js r180 CDN URLs to our bundled local loopback module so
    //    `The Pilot` and Three.js scenes work offline and on restricted networks.
    for cdn_url in [
        "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.js",
        "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.min.js",
        "https://unpkg.com/three@0.180.0/build/three.module.js",
        "https://unpkg.com/three@0.180.0/build/three.module.min.js",
        "/vendor/three@0.180.0/three.module.js",
    ] {
        if html.contains(cdn_url) {
            html = html.replace(cdn_url, vendor_three_url);
        }
    }

    // 2. Guard suspended WebAudio clocks (e.g. `The Pilot` line 6262) so visual playback
    //    progresses smoothly even if autoplay begins before the first audio-unlocking click.
    let pilot_clock_pattern =
        "S.filmT = actx && node ? actx.currentTime - nodeStart : S.filmT + dt;";
    if html.contains(pilot_clock_pattern) {
        html = html.replace(
            pilot_clock_pattern,
            "S.filmT = actx && node && actx.state === 'running' ? actx.currentTime - nodeStart : S.filmT + dt;",
        );
    }

    // 3. Inject non-invasive Fabushi Douyin Scene Bridge before `</body>`.
    let slug_json = serde_json::to_string(scene_slug).unwrap_or_else(|_| "\"scene\"".to_string());
    let events_json = serde_json::to_string(events_url).unwrap_or_else(|_| "\"\"".to_string());
    let mode_json =
        serde_json::to_string(interaction_mode.as_str()).unwrap_or_else(|_| "\"browse\"".to_string());
    let autoplay_lit = if autoplay { "true" } else { "false" };

    let bridge_script = format!(
        r#"<script>
(function() {{
  if (window.__FABUSHI_SCENE_HOST__) return;
  const SLUG = {slug_json};
  const EVENTS_URL = {events_json};
  let interactionMode = {mode_json};
  let lastSwipeAt = 0;
  let wheelAcc = 0;
  let wheelTimer = null;
  let touchY0 = null;
  let autoplayStarted = false;

  function emit(kind, detail) {{
    if (!EVENTS_URL) return;
    try {{
      fetch(EVENTS_URL, {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify({{ slug: SLUG, kind: kind, detail: detail || '' }}),
        keepalive: true
      }}).catch(function() {{}});
    }} catch (_) {{}}
  }}

  function isSceneInExplore() {{
    try {{
      if (interactionMode === 'explore') return true;
      if (window.__live && window.__live.mode === 'explore') return true;
    }} catch (_) {{}}
    return false;
  }}

  function triggerSwipe(dir) {{
    const now = performance.now();
    if (now - lastSwipeAt < 340) return;
    lastSwipeAt = now;
    wheelAcc = 0;
    emit(dir > 0 ? 'swipe_next' : 'swipe_prev', '');
  }}

  window.addEventListener('wheel', function(e) {{
    if (isSceneInExplore()) return;
    const dy = e.deltaMode === 1 ? e.deltaY * 32 : e.deltaY;
    if (Math.abs(dy) < 4) return;
    e.preventDefault();
    wheelAcc += dy;
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(function() {{ wheelAcc = 0; }}, 180);
    if (Math.abs(wheelAcc) >= 56) {{
      triggerSwipe(wheelAcc > 0 ? 1 : -1);
    }}
  }}, {{ passive: false, capture: true }});

  window.addEventListener('touchstart', function(e) {{
    if (isSceneInExplore() || !e.touches || !e.touches.length) return;
    touchY0 = e.touches[0].clientY;
  }}, {{ passive: true }});

  window.addEventListener('touchend', function(e) {{
    if (isSceneInExplore() || touchY0 === null || !e.changedTouches || !e.changedTouches.length) return;
    const dy = touchY0 - e.changedTouches[0].clientY;
    touchY0 = null;
    if (Math.abs(dy) >= 52) triggerSwipe(dy > 0 ? 1 : -1);
  }}, {{ passive: true }});

  window.addEventListener('keydown', function(e) {{
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    if (e.key === 'ArrowDown' || e.key === 'PageDown') {{
      e.preventDefault();
      triggerSwipe(1);
    }} else if (e.key === 'ArrowUp' || e.key === 'PageUp') {{
      e.preventDefault();
      triggerSwipe(-1);
    }}
  }}, true);

  function dispatchSceneKey(key, code) {{
    window.dispatchEvent(new KeyboardEvent('keydown', {{ key: key, code: code || key, bubbles: true, cancelable: true }}));
  }}

  window.__FABUSHI_SCENE_HOST__ = {{
    setInteractionMode: function(nextMode) {{
      interactionMode = (nextMode === 'explore') ? 'explore' : 'browse';
      emit('mode_changed', interactionMode);
      if (interactionMode === 'explore' && window.__live && window.__live.mode !== 'explore') {{
        dispatchSceneKey('e', 'KeyE');
      }}
    }},
    command: function(cmd) {{
      if (cmd === 'play') {{
        const btn = document.getElementById('play');
        if (btn && btn.classList.contains('on')) {{ btn.click(); return; }}
        const vid = document.querySelector('video');
        if (vid) {{ vid.play().catch(function() {{}}); return; }}
        if (window.__live && window.__live.paused) dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'toggle_pause') {{
        const vid = document.querySelector('video');
        if (vid) {{ if (vid.paused) vid.play().catch(function() {{}}); else vid.pause(); return; }}
        const bp = document.getElementById('bPause');
        if (bp) {{ bp.click(); return; }}
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'replay') {{
        const vid = document.querySelector('video');
        if (vid) {{ vid.currentTime = 0; vid.play().catch(function() {{}}); return; }}
        const br = document.getElementById('bReplay');
        if (br) {{ br.click(); return; }}
        dispatchSceneKey('t', 'KeyT');
      }} else if (cmd === 'explore') {{
        interactionMode = 'explore';
        dispatchSceneKey('e', 'KeyE');
        emit('mode_changed', 'explore');
      }} else if (cmd === 'gesture') {{
        const bh = document.getElementById('bHand');
        if (bh) {{ bh.click(); return; }}
        dispatchSceneKey('g', 'KeyG');
      }}
    }}
  }};

  function tryAutoStart() {{
    if (!{autoplay_lit} || autoplayStarted) return;
    if (document.body && document.body.classList.contains('ready')) {{
      const playBtn = document.getElementById('play');
      if (playBtn && playBtn.classList.contains('on')) {{
        autoplayStarted = true;
        emit('ready', 'film');
        setTimeout(function() {{ playBtn.click(); }}, 120);
      }}
    }}
  }}

  const readyPoll = setInterval(function() {{
    tryAutoStart();
    if (autoplayStarted) clearInterval(readyPoll);
  }}, 180);
  setTimeout(function() {{ clearInterval(readyPoll); emit('ready', 'live'); }}, 18000);
}})();
</script>"#
    );

    if let Some(idx) = html.rfind("</body>") {
        html.insert_str(idx, &bridge_script);
    } else {
        html.push_str(&bridge_script);
    }
    html
}

/// Renders a clean 4:5 vertical cinema HTML5 video wrapper for scenes that also provide an MP4
/// showcase render (such as *The Pilot*'s `the-pilot_share.mp4`), sharing the exact same Douyin
/// vertical swipe bridge.
pub fn render_video_stage_html(
    video_url: &str,
    poster_url: Option<&str>,
    title: &str,
    events_url: &str,
    scene_slug: &str,
) -> String {
    let safe_video = escape_html_attr(video_url);
    let safe_title = escape_html_attr(title);
    let poster_attr = poster_url
        .map(|p| format!(r#" poster="{}""#, escape_html_attr(p)))
        .unwrap_or_default();
    let base = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{safe_title}</title>
<style>
  html,body{{margin:0;padding:0;width:100%;height:100%;background:#06070c;overflow:hidden;font-family:-apple-system,BlinkMacSystemFont,sans-serif;color:#eef2ff}}
  #wrap{{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;background:radial-gradient(circle at 50% 30%,#15192b 0%,#05060a 72%)}}
  video{{width:100%;height:100%;object-fit:contain;display:block;outline:none;background:#000}}
  #fallback{{position:absolute;bottom:18px;left:50%;transform:translateX(-50%);padding:8px 14px;border-radius:999px;background:rgba(12,14,22,.82);border:1px solid rgba(255,255,255,.16);font-size:12px;color:#cbd5f5;display:none;white-space:nowrap}}
</style>
</head>
<body>
<div id="wrap">
  <video id="v" src="{safe_video}"{poster_attr} autoplay loop playsinline controls></video>
  <div id="fallback">视频流加载中或受网络限制，可切换至「实时代码场景」本地 60fps 渲染</div>
</div>
<script>
  const v = document.getElementById('v');
  const fb = document.getElementById('fallback');
  v.addEventListener('error', () => {{ fb.style.display = 'block'; }});
  v.play().catch(() => {{ v.muted = true; v.play().catch(() => {{}}); }});
</script>
</body>
</html>"#
    );
    prepare_scene_html_for_runtime(
        &base,
        "",
        events_url,
        scene_slug,
        false,
        SceneInteractionMode::Browse,
    )
}

/// Companion Scene #2: Orbital Pendulum Symphony (Three.js WebGL2 + WebAudio pentatonic chimes).
pub const ORBITAL_PENDULUM_SYMPHONY_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Orbital Pendulum Symphony</title>
<style>
  html,body{margin:0;padding:0;width:100%;height:100%;background:#040611;overflow:hidden}
  canvas{width:100%;height:100%;display:block;touch-action:none}
</style>
<script type="importmap">{"imports":{"three":"/vendor/three@0.180.0/three.module.js"}}</script>
</head>
<body>
<canvas id="c"></canvas>
<script type="module">
import * as THREE from 'three';
const canvas = document.getElementById('c');
const renderer = new THREE.WebGLRenderer({ canvas, antialias: true, powerPreference: 'high-performance' });
renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
renderer.toneMapping = THREE.ACESFilmicToneMapping;
renderer.toneMappingExposure = 1.25;

const scene = new THREE.Scene();
scene.background = new THREE.Color(0x040611);
scene.fog = new THREE.FogExp2(0x050816, 0.022);

const camera = new THREE.PerspectiveCamera(42, 4 / 5, 0.1, 200);
let yaw = 0.42, pitch = 0.24, dist = 24, targetDist = 24, paused = false, pulse = 0;

function resize() {
  const w = Math.max(1, window.innerWidth), h = Math.max(1, window.innerHeight);
  renderer.setSize(w, h, false);
  camera.aspect = w / h;
  camera.updateProjectionMatrix();
}
resize();
window.addEventListener('resize', resize);

scene.add(new THREE.AmbientLight(0x3a4a7a, 1.3));
const keyLight = new THREE.PointLight(0xffb454, 95, 65, 1.6);
keyLight.position.set(8, 12, 10);
scene.add(keyLight);
const rimLight = new THREE.PointLight(0x38bdf8, 85, 65, 1.6);
rimLight.position.set(-10, -4, -9);
scene.add(rimLight);

// Starfield backdrop
const starGeo = new THREE.BufferGeometry();
const starPos = new Float32Array(1200 * 3);
for (let i = 0; i < 1200; i++) {
  const r = 32 + Math.random() * 55;
  const th = Math.random() * Math.PI * 2;
  const ph = Math.acos(2 * Math.random() - 1);
  starPos[i * 3] = r * Math.sin(ph) * Math.cos(th);
  starPos[i * 3 + 1] = r * Math.cos(ph);
  starPos[i * 3 + 2] = r * Math.sin(ph) * Math.sin(th);
}
starGeo.setAttribute('position', new THREE.BufferAttribute(starPos, 3));
scene.add(new THREE.Points(starGeo, new THREE.PointsMaterial({ color: 0x9ec5ff, size: 0.18, transparent: true, opacity: 0.72 })));

// Spine beam
const spine = new THREE.Mesh(
  new THREE.CylinderGeometry(0.08, 0.08, 22, 16),
  new THREE.MeshStandardMaterial({ color: 0x26324d, metalness: 0.9, roughness: 0.2 })
);
spine.rotation.x = Math.PI / 2;
spine.position.y = 6.2;
scene.add(spine);

// 36 harmonic pendulums
const COUNT = 36;
const pendulums = [];
const bobGeo = new THREE.SphereGeometry(0.42, 24, 24);
const rodGeo = new THREE.CylinderGeometry(0.025, 0.025, 1, 8);
const ringGeo = new THREE.TorusGeometry(0.62, 0.04, 10, 28);
const SCALE_HZ = [261.63, 293.66, 329.63, 392.0, 440.0, 523.25, 587.33, 659.25, 783.99, 880.0];
let actx = null;
function chime(idx) {
  if (!actx || actx.state !== 'running') return;
  const now = actx.currentTime;
  const osc = actx.createOscillator();
  const gain = actx.createGain();
  osc.type = 'sine';
  osc.frequency.setValueAtTime(SCALE_HZ[idx % SCALE_HZ.length] * (idx > 18 ? 1.5 : 1.0), now);
  gain.gain.setValueAtTime(0.0001, now);
  gain.gain.exponentialRampToValueAtTime(0.032, now + 0.02);
  gain.gain.exponentialRampToValueAtTime(0.0001, now + 0.95);
  osc.connect(gain); gain.connect(actx.destination);
  osc.start(now); osc.stop(now + 1.0);
}

for (let i = 0; i < COUNT; i++) {
  const f = i / (COUNT - 1);
  const z = (f - 0.5) * 20;
  const len = 5.4 + f * 3.8;
  const hue = (0.55 + f * 0.42) % 1.0;
  const color = new THREE.Color().setHSL(hue, 0.88, 0.58);
  const pivot = new THREE.Group();
  pivot.position.set(0, 6.2, z);
  const rod = new THREE.Mesh(rodGeo, new THREE.MeshStandardMaterial({ color: 0x475569, metalness: 0.85, roughness: 0.3 }));
  rod.scale.y = len; rod.position.y = -len * 0.5;
  const bobMat = new THREE.MeshStandardMaterial({ color, emissive: color, emissiveIntensity: 0.45, metalness: 0.72, roughness: 0.18 });
  const bob = new THREE.Mesh(bobGeo, bobMat);
  bob.position.y = -len;
  const halo = new THREE.Mesh(ringGeo, new THREE.MeshBasicMaterial({ color, transparent: true, opacity: 0.32 }));
  halo.position.y = -len;
  pivot.add(rod, bob, halo);
  scene.add(pivot);
  pendulums.push({ pivot, bobMat, halo, freq: 0.42 + i * 0.028, prevSign: 1, glow: 0 });
}

// Orbit & interaction
let drag = null;
canvas.addEventListener('pointerdown', (e) => {
  if (!actx) { try { actx = new (window.AudioContext || window.webkitAudioContext)(); } catch (_) {} }
  if (actx && actx.state === 'suspended') actx.resume();
  drag = { x: e.clientX, y: e.clientY, moved: 0 };
});
window.addEventListener('pointermove', (e) => {
  if (!drag) return;
  const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
  drag.moved += Math.hypot(dx, dy);
  drag.x = e.clientX; drag.y = e.clientY;
  yaw -= dx * 0.006;
  pitch = Math.max(-1.0, Math.min(1.1, pitch + dy * 0.005));
});
window.addEventListener('pointerup', () => {
  if (drag && drag.moved < 6) pulse = 1.0;
  drag = null;
});
window.addEventListener('keydown', (e) => {
  const k = e.key.toLowerCase();
  if (e.code === 'Space') { e.preventDefault(); paused = !paused; }
  else if (k === 'g') { pulse = 1.0; }
  else if (k === 't') { simT = 0; yaw = 0.42; pitch = 0.24; targetDist = 24; }
});
window.addEventListener('wheel', (e) => {
  if (window.__live && window.__live.mode === 'explore') {
    e.preventDefault();
    targetDist = Math.max(11, Math.min(40, targetDist + e.deltaY * 0.012));
  }
}, { passive: false });

window.__live = { mode: 'film', paused: false };
let simT = 0, last = performance.now();
function loop(now) {
  requestAnimationFrame(loop);
  const dt = Math.min(0.05, (now - last) / 1000);
  last = now;
  window.__live.paused = paused;
  if (!paused) {
    simT += dt;
    if (!drag) yaw += dt * 0.14;
  }
  pulse = Math.max(0, pulse - dt * 1.4);
  dist += (targetDist - dist) * (1 - Math.exp(-dt * 7));
  const amp = 0.78 + pulse * 0.28;
  for (let i = 0; i < COUNT; i++) {
    const p = pendulums[i];
    const ang = Math.sin(simT * p.freq * Math.PI * 2) * amp;
    p.pivot.rotation.z = ang;
    const s = ang >= 0 ? 1 : -1;
    if (s !== p.prevSign) {
      p.prevSign = s;
      p.glow = 1.0;
      if (i % 4 === 0) chime(i);
    }
    p.glow = Math.max(0, p.glow - dt * 2.2);
    p.bobMat.emissiveIntensity = 0.42 + p.glow * 1.4 + pulse * 0.8;
    const sc = 1 + p.glow * 0.45 + pulse * 0.3;
    p.halo.scale.setScalar(sc);
    p.halo.rotation.x = simT * 1.1 + i * 0.2;
  }
  camera.position.set(
    Math.sin(yaw) * Math.cos(pitch) * dist,
    Math.sin(pitch) * dist + 1.2,
    Math.cos(yaw) * Math.cos(pitch) * dist
  );
  camera.lookAt(0, 0.2, 0);
  renderer.render(scene, camera);
}
document.body.classList.add('ready');
requestAnimationFrame(loop);
</script>
</body>
</html>"#;

/// Companion Scene #3: Cyber Ink Fluid (Raw WebGL2 GLSL Curl-Noise 28K Particle Field).
pub const CYBER_INK_FLUID_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Cyber Ink Fluid</title>
<style>
  html,body{margin:0;padding:0;width:100%;height:100%;background:#04040a;overflow:hidden}
  canvas{width:100%;height:100%;display:block;touch-action:none}
</style>
</head>
<body>
<canvas id="c"></canvas>
<script>
const canvas = document.getElementById('c');
const gl = canvas.getContext('webgl2', { antialias: true, alpha: false });
const N = 28000;
let paletteIdx = 0, paused = false, pulse = 0, mx = 0, my = 0;

function resize() {
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  canvas.width = Math.max(1, Math.floor(window.innerWidth * dpr));
  canvas.height = Math.max(1, Math.floor(window.innerHeight * dpr));
  if (gl) gl.viewport(0, 0, canvas.width, canvas.height);
}
resize();
window.addEventListener('resize', resize);

if (gl) {
  const vs = `#version 300 es
  layout(location=0) in vec4 aSeed;
  uniform float uTime;
  uniform float uPulse;
  uniform vec2 uMouse;
  uniform vec2 uAspect;
  uniform float uPalette;
  out vec3 vCol;
  out float vAlpha;
  vec3 pal(float t, float p) {
    if (p < 0.5) return mix(vec3(0.05,0.88,0.78), vec3(0.24,0.48,1.0), t) + vec3(0.95,0.68,0.18)*pow(t,3.0);
    if (p < 1.5) return mix(vec3(1.0,0.28,0.18), vec3(1.0,0.82,0.24), t) + vec3(0.95,0.2,0.72)*pow(1.0-t,2.5);
    return mix(vec3(0.68,0.28,1.0), vec3(0.14,0.92,0.95), t) + vec3(1.0,0.32,0.68)*pow(t,2.0);
  }
  void main() {
    float id = aSeed.x;
    float ang = aSeed.y + uTime * (0.22 + aSeed.z * 0.35);
    float rad = 0.14 + 0.72 * aSeed.w;
    vec2 p = vec2(cos(ang), sin(ang * 1.3 + id * 6.283)) * rad;
    float curl1 = sin(p.y * 4.2 + uTime * 0.9 + id * 3.1) * 0.22;
    float curl2 = cos(p.x * 4.4 - uTime * 0.8 + aSeed.z * 5.0) * 0.22;
    p += vec2(curl1, curl2) * (1.0 + uPulse * 0.7);
    vec2 d = p - uMouse;
    float dist = max(0.08, length(d));
    p += normalize(d) * (0.045 / dist) * (0.35 + uPulse);
    p.x /= uAspect.x;
    gl_Position = vec4(p, 0.0, 1.0);
    gl_PointSize = 1.6 + aSeed.z * 2.4 + uPulse * 2.0;
    vCol = pal(fract(id + uTime * 0.06 + length(p) * 0.35), uPalette);
    vAlpha = 0.28 + 0.45 * aSeed.z;
  }`;
  const fs = `#version 300 es
  precision highp float;
  in vec3 vCol;
  in float vAlpha;
  out vec4 frag;
  void main() {
    float r = length(gl_PointCoord - 0.5);
    if (r > 0.5) discard;
    float g = smoothstep(0.5, 0.0, r);
    frag = vec4(vCol * g, vAlpha * g);
  }`;
  function compile(type, src) {
    const s = gl.createShader(type);
    gl.shaderSource(s, src);
    gl.compileShader(s);
    return s;
  }
  const prog = gl.createProgram();
  gl.attachShader(prog, compile(gl.VERTEX_SHADER, vs));
  gl.attachShader(prog, compile(gl.FRAGMENT_SHADER, fs));
  gl.linkProgram(prog);
  gl.useProgram(prog);

  const seeds = new Float32Array(N * 4);
  for (let i = 0; i < N; i++) {
    seeds[i * 4] = i / N;
    seeds[i * 4 + 1] = Math.random() * Math.PI * 2;
    seeds[i * 4 + 2] = Math.random();
    seeds[i * 4 + 3] = Math.sqrt(Math.random());
  }
  const vbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(gl.ARRAY_BUFFER, seeds, gl.STATIC_DRAW);
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 4, gl.FLOAT, false, 0, 0);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.SRC_ALPHA, gl.ONE);

  const uTime = gl.getUniformLocation(prog, 'uTime');
  const uPulse = gl.getUniformLocation(prog, 'uPulse');
  const uMouse = gl.getUniformLocation(prog, 'uMouse');
  const uAspect = gl.getUniformLocation(prog, 'uAspect');
  const uPalette = gl.getUniformLocation(prog, 'uPalette');

  canvas.addEventListener('pointermove', (e) => {
    const r = canvas.getBoundingClientRect();
    mx = ((e.clientX - r.left) / r.width) * 2 - 1;
    my = 1 - ((e.clientY - r.top) / r.height) * 2;
  });
  canvas.addEventListener('pointerdown', () => {
    paletteIdx = (paletteIdx + 1) % 3;
    pulse = 1.0;
  });
  window.addEventListener('keydown', (e) => {
    const k = e.key.toLowerCase();
    if (e.code === 'Space') { e.preventDefault(); paused = !paused; }
    else if (k === 'g') { paletteIdx = (paletteIdx + 1) % 3; pulse = 1.0; }
    else if (k === 't') { simT = 0; paletteIdx = 0; pulse = 0.8; }
  });

  window.__live = { mode: 'film', paused: false };
  let simT = 0, last = performance.now();
  function frame(now) {
    requestAnimationFrame(frame);
    const dt = Math.min(0.05, (now - last) / 1000);
    last = now;
    if (!paused) simT += dt;
    pulse = Math.max(0, pulse - dt * 1.3);
    gl.clearColor(0.015, 0.018, 0.04, 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform1f(uTime, simT);
    gl.uniform1f(uPulse, pulse);
    gl.uniform2f(uMouse, mx, my);
    gl.uniform2f(uAspect, canvas.width / Math.max(1, canvas.height), 1.0);
    gl.uniform1f(uPalette, paletteIdx);
    gl.drawArrays(gl.POINTS, 0, N);
  }
  document.body.classList.add('ready');
  requestAnimationFrame(frame);
}
</script>
</body>
</html>"#;

/// Companion Scene #4: Infinite Torus Cathedral (Three.js WebGL2 Procedural Chromatic Tunnel).
pub const TORUS_CATHEDRAL_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Infinite Torus Cathedral</title>
<style>
  html,body{margin:0;padding:0;width:100%;height:100%;background:#03050c;overflow:hidden}
  canvas{width:100%;height:100%;display:block;touch-action:none}
</style>
<script type="importmap">{"imports":{"three":"/vendor/three@0.180.0/three.module.js"}}</script>
</head>
<body>
<canvas id="c"></canvas>
<script type="module">
import * as THREE from 'three';
const canvas = document.getElementById('c');
const renderer = new THREE.WebGLRenderer({ canvas, antialias: true, powerPreference: 'high-performance' });
renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
renderer.toneMapping = THREE.ACESFilmicToneMapping;
renderer.toneMappingExposure = 1.35;

const scene = new THREE.Scene();
scene.background = new THREE.Color(0x03050c);
scene.fog = new THREE.FogExp2(0x040714, 0.042);

const camera = new THREE.PerspectiveCamera(62, 4 / 5, 0.1, 140);
function resize() {
  const w = Math.max(1, window.innerWidth), h = Math.max(1, window.innerHeight);
  renderer.setSize(w, h, false);
  camera.aspect = w / h;
  camera.updateProjectionMatrix();
}
resize();
window.addEventListener('resize', resize);

scene.add(new THREE.AmbientLight(0x28365e, 1.4));
const pLight1 = new THREE.PointLight(0x10b981, 80, 40, 1.5);
const pLight2 = new THREE.PointLight(0xf59e0b, 70, 40, 1.5);
scene.add(pLight1, pLight2);

const RINGS = 44;
const SPACING = 2.6;
const rings = [];
const torusGeo = new THREE.TorusGeometry(4.2, 0.12, 14, 64);
const prismGeo = new THREE.OctahedronGeometry(0.32, 0);

for (let i = 0; i < RINGS; i++) {
  const grp = new THREE.Group();
  grp.position.z = -i * SPACING;
  const hue = (0.42 + i * 0.032) % 1.0;
  const col = new THREE.Color().setHSL(hue, 0.85, 0.56);
  const arch = new THREE.Mesh(
    torusGeo,
    new THREE.MeshStandardMaterial({ color: col, emissive: col, emissiveIntensity: 0.42, metalness: 0.82, roughness: 0.2 })
  );
  grp.add(arch);
  for (let k = 0; k < 6; k++) {
    const a = (k / 6) * Math.PI * 2 + i * 0.18;
    const prism = new THREE.Mesh(
      prismGeo,
      new THREE.MeshStandardMaterial({ color: 0xffffff, emissive: col, emissiveIntensity: 0.75, metalness: 0.9, roughness: 0.12 })
    );
    prism.position.set(Math.cos(a) * 3.1, Math.sin(a) * 3.1, 0);
    grp.add(prism);
  }
  scene.add(grp);
  rings.push(grp);
}

let paused = false, warp = 0, lookX = 0, lookY = 0, drag = null, simT = 0;
canvas.addEventListener('pointerdown', (e) => { drag = { x: e.clientX, y: e.clientY, m: 0 }; });
window.addEventListener('pointermove', (e) => {
  if (!drag) return;
  const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
  drag.m += Math.hypot(dx, dy);
  drag.x = e.clientX; drag.y = e.clientY;
  lookX = Math.max(-1.2, Math.min(1.2, lookX + dx * 0.005));
  lookY = Math.max(-0.9, Math.min(0.9, lookY - dy * 0.005));
});
window.addEventListener('pointerup', () => { if (drag && drag.m < 6) warp = 1.0; drag = null; });
window.addEventListener('keydown', (e) => {
  const k = e.key.toLowerCase();
  if (e.code === 'Space') { e.preventDefault(); paused = !paused; }
  else if (k === 'g') { warp = 1.0; }
  else if (k === 't') { simT = 0; lookX = 0; lookY = 0; warp = 0.6; }
});

window.__live = { mode: 'film', paused: false };
let last = performance.now();
const SPAN = RINGS * SPACING;
function tick(now) {
  requestAnimationFrame(tick);
  const dt = Math.min(0.05, (now - last) / 1000);
  last = now;
  const speed = 7.5 + warp * 22.0;
  if (!paused) simT += dt;
  warp = Math.max(0, warp - dt * 1.1);
  camera.fov = 62 + warp * 24;
  camera.updateProjectionMatrix();

  for (let i = 0; i < RINGS; i++) {
    const grp = rings[i];
    if (!paused) {
      grp.position.z += speed * dt;
      if (grp.position.z > 4) grp.position.z -= SPAN;
      grp.rotation.z = Math.sin(simT * 0.45 + i * 0.16) * 0.35 + i * 0.06;
    }
    const zNorm = grp.position.z * 0.055;
    grp.position.x = Math.sin(zNorm + simT * 0.6) * 1.35;
    grp.position.y = Math.cos(zNorm * 0.8 + simT * 0.5) * 1.15;
  }
  pLight1.position.set(Math.sin(simT) * 2.5, Math.cos(simT * 1.2) * 2.5, -12);
  pLight2.position.set(-Math.sin(simT * 0.8) * 2.5, -Math.cos(simT) * 2.5, -26);
  camera.position.set(Math.sin(simT * 0.5) * 0.5, Math.cos(simT * 0.4) * 0.4, 2.0);
  camera.lookAt(lookX * 4.5, lookY * 3.5, -16);
  renderer.render(scene, camera);
}
document.body.classList.add('ready');
requestAnimationFrame(tick);
</script>
</body>
</html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_rewrites_three_cdn_and_injects_bridge() {
        let sample = r#"<!doctype html><html><head><script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.js"}}</script></head><body><script>if (!S.paused) S.filmT = actx && node ? actx.currentTime - nodeStart : S.filmT + dt;</script></body></html>"#;
        let out = prepare_scene_html_for_runtime(
            sample,
            "/s/tok/vendor/three@0.180.0/three.module.js",
            "/s/tok/events",
            "the-pilot",
            true,
            SceneInteractionMode::Browse,
        );
        assert!(out.contains("/s/tok/vendor/three@0.180.0/three.module.js"));
        assert!(!out.contains("cdn.jsdelivr.net/npm/three@0.180.0"));
        assert!(out.contains("actx.state === 'running'"));
        assert!(out.contains("window.__FABUSHI_SCENE_HOST__"));
        assert!(out.contains("/s/tok/events"));
    }

    #[test]
    fn video_stage_html_escapes_and_injects_bridge() {
        let out = render_video_stage_html(
            "https://example.com/pilot.mp4",
            Some("/s/tok/poster/the-pilot"),
            "The Pilot <4:5>",
            "/s/tok/events",
            "the-pilot",
        );
        assert!(out.contains(r#"src="https://example.com/pilot.mp4""#));
        assert!(out.contains(r#"poster="/s/tok/poster/the-pilot""#));
        assert!(out.contains("The Pilot &lt;4:5&gt;"));
        assert!(out.contains("window.__FABUSHI_SCENE_HOST__"));
    }
}

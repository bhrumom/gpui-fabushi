//! Zero-External-Dependency HTML5 Canvas Mini-Game Starter Template
//! (`fabushi_harness::apps::game_template`).
//!
//! Used by [`super::submission_scaffold::scaffold_miniapp_project`] whenever a MiniApp's
//! normalized category is `"game"`, producing a responsive, playable arcade starter wired to
//! `fabushi.host.v1` `storage.local` (with `localStorage` fallback) that passes Stage-1 preflight
//! with zero blockers.

use super::manifest::FabushiAppManifestV1;
use super::submission::MiniAppTemplateKind;

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn escape_js_string(raw: &str) -> String {
    serde_json::to_string(raw)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Renders a responsive, playable, zero-external-dependency HTML5 Canvas mini-game starter
/// with keyboard (Arrows/WASD/Space/R), touch/pointer controls, Start/Pause/Restart overlay,
/// and best-score persistence via `fabushi.host.v1` storage with `localStorage` fallback.
pub fn render_game_starter_html(
    manifest: &FabushiAppManifestV1,
    template: MiniAppTemplateKind,
) -> String {
    let title = escape_html(&manifest.name);
    let desc = escape_html(&manifest.description);
    let app_id_html = escape_html(&manifest.id);
    let title_js = escape_js_string(&manifest.name);
    let app_id_js = escape_js_string(&manifest.id);
    let mode_label = match template {
        MiniAppTemplateKind::WebCanvas => "HTML5 Canvas",
        MiniAppTemplateKind::DeclarativeL1 => "L1 + Canvas",
        MiniAppTemplateKind::HybridWasm => "WASM + Canvas",
    };

    format!(
        r##"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no" />
  <title>{title}</title>
  <style>
    :root {{
      color-scheme: dark;
      --bg: #070b14;
      --panel: #101828;
      --panel-border: rgba(148, 163, 184, 0.22);
      --fg: #f8fafc;
      --muted: #94a3b8;
      --accent: #38bdf8;
      --accent-2: #818cf8;
      --gold: #fbbf24;
      --danger: #fb7185;
    }}
    * {{ box-sizing: border-box; -webkit-tap-highlight-color: transparent; }}
    html, body {{
      margin: 0;
      padding: 0;
      width: 100%;
      min-height: 100vh;
      background: radial-gradient(circle at top, #172554 0%, var(--bg) 62%);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", sans-serif;
    }}
    body {{
      display: flex;
      justify-content: center;
      align-items: center;
      padding: 14px;
    }}
    .shell {{
      width: 100%;
      max-width: 500px;
      background: rgba(16, 24, 40, 0.92);
      border: 1px solid var(--panel-border);
      border-radius: 18px;
      padding: 14px;
      box-shadow: 0 24px 60px rgba(0, 0, 0, 0.45);
    }}
    .header {{
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      gap: 10px;
      margin-bottom: 10px;
    }}
    .title-group h1 {{
      margin: 2px 0 2px;
      font-size: 18px;
      line-height: 1.25;
      letter-spacing: -0.01em;
    }}
    .title-group p {{
      margin: 0;
      font-size: 12px;
      color: var(--muted);
    }}
    .badge {{
      display: inline-block;
      padding: 2px 8px;
      border-radius: 999px;
      font-size: 11px;
      color: var(--accent);
      background: rgba(56, 189, 248, 0.12);
      border: 1px solid rgba(56, 189, 248, 0.3);
    }}
    .hud {{
      display: grid;
      grid-template-columns: 1fr 1fr auto auto;
      gap: 8px;
      align-items: center;
      margin-bottom: 10px;
    }}
    .stat {{
      background: rgba(15, 23, 42, 0.9);
      border: 1px solid var(--panel-border);
      border-radius: 10px;
      padding: 6px 10px;
    }}
    .stat-label {{
      display: block;
      font-size: 10px;
      text-transform: uppercase;
      letter-spacing: 0.06em;
      color: var(--muted);
    }}
    .stat-val {{
      font-size: 18px;
      font-weight: 700;
      font-variant-numeric: tabular-nums;
    }}
    .stat-val.best {{ color: var(--gold); }}
    button {{
      border: 1px solid var(--panel-border);
      border-radius: 10px;
      background: rgba(30, 41, 59, 0.92);
      color: var(--fg);
      font-size: 13px;
      font-weight: 600;
      padding: 9px 12px;
      cursor: pointer;
      transition: transform 0.08s ease, background 0.15s ease;
    }}
    button:active {{ transform: scale(0.96); }}
    button.primary {{
      background: linear-gradient(135deg, var(--accent), var(--accent-2));
      border-color: transparent;
      color: #020617;
      padding: 10px 22px;
      font-size: 15px;
    }}
    .stage-wrap {{
      position: relative;
      width: 100%;
      aspect-ratio: 4 / 5;
      max-height: 62vh;
      border-radius: 14px;
      overflow: hidden;
      border: 1px solid rgba(56, 189, 248, 0.25);
      background: #050811;
    }}
    canvas {{
      display: block;
      width: 100%;
      height: 100%;
      touch-action: none;
    }}
    .overlay {{
      position: absolute;
      inset: 0;
      display: flex;
      flex-direction: column;
      justify-content: center;
      align-items: center;
      text-align: center;
      padding: 20px;
      background: rgba(5, 8, 17, 0.78);
      backdrop-filter: blur(4px);
    }}
    .overlay.hidden {{ display: none; }}
    .overlay h2 {{
      margin: 0 0 8px;
      font-size: 22px;
    }}
    .overlay p {{
      margin: 0 0 16px;
      max-width: 300px;
      font-size: 13px;
      color: var(--muted);
      line-height: 1.45;
    }}
    .controls {{
      display: grid;
      grid-template-columns: repeat(4, 1fr);
      gap: 8px;
      margin-top: 10px;
    }}
    .ctrl-btn {{
      padding: 10px 0;
      font-size: 16px;
      user-select: none;
    }}
    .footer {{
      margin-top: 8px;
      display: flex;
      justify-content: space-between;
      font-size: 11px;
      color: var(--muted);
      gap: 8px;
    }}
  </style>
</head>
<body>
  <main class="shell">
    <header class="header">
      <div class="title-group">
        <span class="badge">Fabushi Game · {mode_label}</span>
        <h1>{title}</h1>
        <p>{desc}</p>
      </div>
    </header>
    <section class="hud" aria-label="Game status">
      <div class="stat">
        <span class="stat-label">Score</span>
        <span id="scoreValue" class="stat-val">0</span>
      </div>
      <div class="stat">
        <span class="stat-label">Best</span>
        <span id="bestScoreValue" class="stat-val best">0</span>
      </div>
      <button id="pauseBtn" type="button">Pause</button>
      <button id="restartBtn" type="button">Restart</button>
    </section>
    <section class="stage-wrap">
      <canvas id="gameCanvas" aria-label="{title} canvas"></canvas>
      <div id="overlay" class="overlay">
        <h2 id="overlayTitle">{title}</h2>
        <p id="overlayDesc">Collect golden stars, dodge red meteors. Move with Arrow keys, WASD, or touch/drag.</p>
        <button id="startBtn" class="primary" type="button">Start Game</button>
      </div>
    </section>
    <section class="controls" aria-label="Touch controls">
      <button class="ctrl-btn" data-dir="left" type="button" aria-label="Move left">◀</button>
      <button class="ctrl-btn" data-dir="up" type="button" aria-label="Move up">▲</button>
      <button class="ctrl-btn" data-dir="down" type="button" aria-label="Move down">▼</button>
      <button class="ctrl-btn" data-dir="right" type="button" aria-label="Move right">▶</button>
    </section>
    <footer class="footer">
      <span id="hostStatus">fabushi.host.v1 ({app_id_html})</span>
      <span>Space: Pause · R: Restart</span>
    </footer>
  </main>
  <script>
    (function () {{
      var APP_ID = {app_id_js};
      var APP_TITLE = {title_js};
      var STORAGE_KEY = "best_score";
      var LOCAL_KEY = "fabushi_game_best_" + APP_ID;

      var canvas = document.getElementById("gameCanvas");
      var ctx = canvas.getContext("2d");
      var scoreEl = document.getElementById("scoreValue");
      var bestEl = document.getElementById("bestScoreValue");
      var pauseBtn = document.getElementById("pauseBtn");
      var restartBtn = document.getElementById("restartBtn");
      var startBtn = document.getElementById("startBtn");
      var overlay = document.getElementById("overlay");
      var overlayTitle = document.getElementById("overlayTitle");
      var overlayDesc = document.getElementById("overlayDesc");
      var hostStatus = document.getElementById("hostStatus");

      var pendingRpc = Object.create(null);
      var rpcSeq = 1;
      function sendHostRpc(method, params, onResult) {{
        var id = "g_" + String(Date.now()) + "_" + String(rpcSeq++);
        if (typeof onResult === "function") {{ pendingRpc[id] = onResult; }}
        var payload = {{
          jsonrpc: "2.0",
          protocol: "fabushi.host.v1",
          id: id,
          appId: APP_ID,
          method: method,
          params: params
        }};
        try {{
          if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fabushiHost) {{
            window.webkit.messageHandlers.fabushiHost.postMessage(payload);
            return true;
          }}
          if (window.parent && window.parent !== window) {{
            window.parent.postMessage(payload, "*");
            return true;
          }}
        }} catch (_err) {{}}
        delete pendingRpc[id];
        return false;
      }}

      window.addEventListener("message", function (ev) {{
        var msg = ev && ev.data;
        if (!msg || typeof msg !== "object" || msg.protocol !== "fabushi.host.v1") {{ return; }}
        var cb = pendingRpc[msg.id];
        if (cb) {{
          delete pendingRpc[msg.id];
          if (msg.ok) {{ cb(msg.result); }}
        }}
      }});

      var bestScore = 0;
      function setBestScore(val) {{
        var num = Math.max(0, Math.floor(Number(val) || 0));
        if (num > bestScore) {{
          bestScore = num;
          bestEl.textContent = String(bestScore);
        }}
      }}
      try {{
        var savedLocal = window.localStorage.getItem(LOCAL_KEY);
        if (savedLocal !== null) {{ setBestScore(savedLocal); }}
      }} catch (_err) {{}}
      var bridgedLoad = sendHostRpc("storage.local.get", {{ key: STORAGE_KEY }}, function (res) {{
        if (res && res.value !== undefined && res.value !== null) {{
          setBestScore(res.value);
          hostStatus.textContent = "Synced via fabushi.host.v1";
        }}
      }});
      if (bridgedLoad) {{ hostStatus.textContent = "Host bridge active (fabushi.host.v1)"; }}

      function persistBestScore(val) {{
        try {{ window.localStorage.setItem(LOCAL_KEY, String(val)); }} catch (_err) {{}}
        sendHostRpc("storage.local.set", {{ key: STORAGE_KEY, value: String(val) }});
      }}

      var width = 360;
      var height = 450;
      function resizeCanvas() {{
        var rect = canvas.getBoundingClientRect();
        var dpr = Math.min(window.devicePixelRatio || 1, 2);
        width = Math.max(240, Math.round(rect.width));
        height = Math.max(300, Math.round(rect.height));
        canvas.width = Math.round(width * dpr);
        canvas.height = Math.round(height * dpr);
        ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      }}
      resizeCanvas();
      window.addEventListener("resize", resizeCanvas);

      var state = "ready";
      var score = 0;
      var elapsed = 0;
      var spawnStarTimer = 0;
      var spawnHazardTimer = 0;
      var player = {{ x: 180, y: 360, r: 16, speed: 270 }};
      var stars = [];
      var hazards = [];
      var keys = {{ left: false, right: false, up: false, down: false }};
      var pointerTarget = null;

      function resetGame() {{
        score = 0;
        elapsed = 0;
        spawnStarTimer = 0.2;
        spawnHazardTimer = 0.7;
        player.x = width * 0.5;
        player.y = height * 0.78;
        stars = [];
        hazards = [];
        scoreEl.textContent = "0";
      }}

      function showOverlay(titleText, descText, btnText) {{
        overlayTitle.textContent = titleText;
        overlayDesc.textContent = descText;
        startBtn.textContent = btnText;
        overlay.classList.remove("hidden");
      }}

      function startGame() {{
        if (state === "ready" || state === "gameover") {{ resetGame(); }}
        state = "running";
        pauseBtn.textContent = "Pause";
        overlay.classList.add("hidden");
      }}

      function togglePause() {{
        if (state === "running") {{
          state = "paused";
          pauseBtn.textContent = "Resume";
          showOverlay("Paused", "Press Resume or Space to continue playing.", "Resume");
        }} else if (state === "paused") {{
          startGame();
        }}
      }}

      function finishGame() {{
        state = "gameover";
        var isNewBest = score > bestScore;
        if (isNewBest) {{
          setBestScore(score);
          persistBestScore(bestScore);
          sendHostRpc("ui.toast", {{ message: APP_TITLE + " new best: " + String(bestScore) }});
        }}
        showOverlay(
          isNewBest ? "New Best: " + String(bestScore) + "!" : "Game Over",
          "Final Score: " + String(score) + " · Best: " + String(bestScore),
          "Play Again"
        );
      }}

      startBtn.addEventListener("click", startGame);
      pauseBtn.addEventListener("click", togglePause);
      restartBtn.addEventListener("click", function () {{
        resetGame();
        state = "running";
        pauseBtn.textContent = "Pause";
        overlay.classList.add("hidden");
      }});

      function setKeyDir(code, pressed) {{
        if (code === "ArrowLeft" || code === "KeyA") {{ keys.left = pressed; return true; }}
        if (code === "ArrowRight" || code === "KeyD") {{ keys.right = pressed; return true; }}
        if (code === "ArrowUp" || code === "KeyW") {{ keys.up = pressed; return true; }}
        if (code === "ArrowDown" || code === "KeyS") {{ keys.down = pressed; return true; }}
        return false;
      }}
      window.addEventListener("keydown", function (ev) {{
        if (setKeyDir(ev.code, true)) {{ ev.preventDefault(); pointerTarget = null; return; }}
        if (ev.code === "Space" || ev.code === "KeyP") {{
          ev.preventDefault();
          if (state === "ready" || state === "gameover") {{ startGame(); }} else {{ togglePause(); }}
        }} else if (ev.code === "KeyR") {{
          resetGame();
          state = "running";
          overlay.classList.add("hidden");
        }}
      }});
      window.addEventListener("keyup", function (ev) {{ setKeyDir(ev.code, false); }});

      function updatePointer(ev) {{
        var rect = canvas.getBoundingClientRect();
        pointerTarget = {{ x: ev.clientX - rect.left, y: ev.clientY - rect.top }};
      }}
      canvas.addEventListener("pointerdown", function (ev) {{
        if (state !== "running") {{ return; }}
        canvas.setPointerCapture(ev.pointerId);
        updatePointer(ev);
      }});
      canvas.addEventListener("pointermove", function (ev) {{
        if (pointerTarget && state === "running") {{ updatePointer(ev); }}
      }});
      canvas.addEventListener("pointerup", function () {{ pointerTarget = null; }});
      canvas.addEventListener("pointercancel", function () {{ pointerTarget = null; }});

      var ctrlButtons = document.querySelectorAll(".ctrl-btn");
      for (var i = 0; i < ctrlButtons.length; i++) {{
        (function (btn) {{
          var dir = btn.getAttribute("data-dir");
          btn.addEventListener("pointerdown", function (ev) {{ ev.preventDefault(); keys[dir] = true; pointerTarget = null; }});
          btn.addEventListener("pointerup", function () {{ keys[dir] = false; }});
          btn.addEventListener("pointerleave", function () {{ keys[dir] = false; }});
          btn.addEventListener("pointercancel", function () {{ keys[dir] = false; }});
        }})(ctrlButtons[i]);
      }}

      function step(dt) {{
        elapsed += dt;
        var dx = (keys.right ? 1 : 0) - (keys.left ? 1 : 0);
        var dy = (keys.down ? 1 : 0) - (keys.up ? 1 : 0);
        if (dx !== 0 || dy !== 0) {{
          var len = Math.hypot(dx, dy) || 1;
          player.x += (dx / len) * player.speed * dt;
          player.y += (dy / len) * player.speed * dt;
        }} else if (pointerTarget) {{
          var pdx = pointerTarget.x - player.x;
          var pdy = pointerTarget.y - player.y;
          var dist = Math.hypot(pdx, pdy);
          if (dist > 4) {{
            var move = Math.min(dist, player.speed * 1.25 * dt);
            player.x += (pdx / dist) * move;
            player.y += (pdy / dist) * move;
          }}
        }}
        player.x = Math.max(player.r + 6, Math.min(width - player.r - 6, player.x));
        player.y = Math.max(player.r + 6, Math.min(height - player.r - 6, player.y));

        var speedScale = 1 + Math.min(elapsed * 0.025, 1.8);
        spawnStarTimer -= dt;
        if (spawnStarTimer <= 0) {{
          spawnStarTimer = Math.max(0.45, 0.95 - elapsed * 0.008);
          stars.push({{ x: 20 + Math.random() * (width - 40), y: -14, r: 10, vy: (95 + Math.random() * 55) * speedScale }});
        }}
        spawnHazardTimer -= dt;
        if (spawnHazardTimer <= 0) {{
          spawnHazardTimer = Math.max(0.32, 0.85 - elapsed * 0.01);
          hazards.push({{ x: 20 + Math.random() * (width - 40), y: -18, r: 12 + Math.random() * 7, vy: (130 + Math.random() * 85) * speedScale }});
        }}

        for (var s = stars.length - 1; s >= 0; s--) {{
          var st = stars[s];
          st.y += st.vy * dt;
          if (Math.hypot(st.x - player.x, st.y - player.y) < st.r + player.r) {{
            score += 10;
            scoreEl.textContent = String(score);
            if (score > bestScore) {{
              setBestScore(score);
              persistBestScore(bestScore);
            }}
            stars.splice(s, 1);
          }} else if (st.y > height + 24) {{
            stars.splice(s, 1);
          }}
        }}

        for (var h = hazards.length - 1; h >= 0; h--) {{
          var hz = hazards[h];
          hz.y += hz.vy * dt;
          if (Math.hypot(hz.x - player.x, hz.y - player.y) < hz.r + player.r - 4) {{
            finishGame();
            return;
          }}
          if (hz.y > height + 30) {{
            hazards.splice(h, 1);
          }}
        }}
      }}

      function draw() {{
        ctx.fillStyle = "#050811";
        ctx.fillRect(0, 0, width, height);

        ctx.strokeStyle = "rgba(56, 189, 248, 0.08)";
        ctx.lineWidth = 1;
        for (var gx = 32; gx < width; gx += 32) {{
          ctx.beginPath(); ctx.moveTo(gx, 0); ctx.lineTo(gx, height); ctx.stroke();
        }}
        for (var gy = 32; gy < height; gy += 32) {{
          ctx.beginPath(); ctx.moveTo(0, gy); ctx.lineTo(width, gy); ctx.stroke();
        }}

        for (var s = 0; s < stars.length; s++) {{
          var st = stars[s];
          ctx.fillStyle = "#fbbf24";
          ctx.beginPath(); ctx.arc(st.x, st.y, st.r, 0, Math.PI * 2); ctx.fill();
          ctx.fillStyle = "#fef3c7";
          ctx.beginPath(); ctx.arc(st.x - 2, st.y - 2, st.r * 0.4, 0, Math.PI * 2); ctx.fill();
        }}

        for (var h = 0; h < hazards.length; h++) {{
          var hz = hazards[h];
          ctx.fillStyle = "#fb7185";
          ctx.beginPath(); ctx.arc(hz.x, hz.y, hz.r, 0, Math.PI * 2); ctx.fill();
          ctx.strokeStyle = "rgba(254, 205, 211, 0.7)";
          ctx.lineWidth = 2;
          ctx.stroke();
        }}

        ctx.fillStyle = "#38bdf8";
        ctx.beginPath(); ctx.arc(player.x, player.y, player.r, 0, Math.PI * 2); ctx.fill();
        ctx.strokeStyle = "#e0f2fe";
        ctx.lineWidth = 2.5;
        ctx.stroke();
      }}

      var lastTs = performance.now();
      function frame(ts) {{
        var dt = Math.min(0.05, Math.max(0.001, (ts - lastTs) / 1000));
        lastTs = ts;
        if (state === "running") {{ step(dt); }}
        draw();
        window.requestAnimationFrame(frame);
      }}
      resetGame();
      window.requestAnimationFrame(frame);
    }})();
  </script>
</body>
</html>
"##
    )
}

/// Renders a game-oriented declarative L1 `ui/schema.json` companion for game MiniApps.
pub fn render_game_starter_ui_schema(manifest: &FabushiAppManifestV1) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "schema": "fabushi.ui/v1",
        "title": manifest.name,
        "subtitle": manifest.description,
        "widgets": [
            {
                "id": "best_score",
                "kind": "Counter",
                "label": "Best Score",
                "count": 0
            }
        ]
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::apps::package::FappVerificationPolicy;
    use crate::apps::preflight::run_preflight_fapp;
    use crate::apps::submission_scaffold::{
        MiniAppScaffoldRequest, pack_miniapp_project_for_preview, scaffold_miniapp_project,
    };

    #[test]
    fn game_starter_template_escapes_inputs_and_passes_preflight() {
        let dir = TempDir::new().expect("tempdir");
        let scaffolded = scaffold_miniapp_project(
            dir.path(),
            &MiniAppScaffoldRequest {
                slug: "neon-star-dodge".to_string(),
                name: "Neon <Star> \"Dodge\"".to_string(),
                description: "Fast HTML5 Canvas arcade mini-game with score persistence."
                    .to_string(),
                category: "小游戏".to_string(),
                author_name: "GameMaker".to_string(),
                template: MiniAppTemplateKind::WebCanvas,
                capabilities: vec![],
                allow_hosts: vec![],
                app_id: None,
                icon_emoji: None,
                creator_bot_user_id: Some(600_011),
            },
        )
        .expect("scaffold game project");

        assert_eq!(scaffolded.manifest.category, "game");
        assert_eq!(scaffolded.manifest.icon_emoji.as_deref(), Some("🎮"));
        assert_eq!(scaffolded.manifest.author.creator_bot_user_id, Some(600_011));

        let html = std::fs::read_to_string(scaffolded.project_dir.join("ui/web/index.html"))
            .expect("read html");
        assert!(html.contains("<canvas id=\"gameCanvas\""));
        assert!(html.contains("fabushi.host.v1"));
        assert!(html.contains("localStorage"));
        assert!(html.contains("ArrowLeft"));
        assert!(html.contains("pointerdown"));
        assert!(html.contains("Neon &lt;Star&gt; &quot;Dodge&quot;"));
        assert!(!html.contains("<Star>"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));

        let (bytes, manifest) =
            pack_miniapp_project_for_preview(&scaffolded.project_dir).expect("pack preview");
        assert_eq!(manifest.category, "game");
        assert_eq!(manifest.author.creator_bot_user_id, Some(600_011));
        let policy = FappVerificationPolicy::default().allow_local_dev(true);
        let preflight = run_preflight_fapp(&bytes, &policy).expect("preflight game fapp");
        assert!(
            preflight.report.passed,
            "game starter must pass Stage-1 preflight cleanly: {:?}",
            preflight.report.blockers
        );
        assert!(preflight.report.blockers.is_empty());
    }

    #[test]
    fn non_game_scaffold_preserves_original_starter_html() {
        let dir = TempDir::new().expect("tempdir");
        let scaffolded = scaffold_miniapp_project(
            dir.path(),
            &MiniAppScaffoldRequest {
                slug: "focus-notes".to_string(),
                name: "Focus Notes".to_string(),
                description: "Minimal offline productivity check-in tracker.".to_string(),
                category: "".to_string(),
                author_name: "Alice".to_string(),
                template: MiniAppTemplateKind::WebCanvas,
                capabilities: vec![],
                allow_hosts: vec![],
                app_id: None,
                icon_emoji: None,
                creator_bot_user_id: None,
            },
        )
        .expect("scaffold productivity project");

        assert_eq!(scaffolded.manifest.category, "productivity");
        assert_eq!(scaffolded.manifest.icon_emoji.as_deref(), Some("✨"));
        let html = std::fs::read_to_string(scaffolded.project_dir.join("ui/web/index.html"))
            .expect("read html");
        assert!(html.contains("Record Check-In"));
        assert!(!html.contains("<canvas"));
    }
}

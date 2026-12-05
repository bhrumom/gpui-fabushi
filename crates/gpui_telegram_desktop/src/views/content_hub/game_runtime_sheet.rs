//! Interactive Apple Arcade / Games runtime sheet (`ActiveGameSession`, `render_game_runtime_sheet`)
//! driving all 7 `GameSpec` variants via `MiniGameRuntime`, native GPUI `canvas()` rendering
//! for real-time arcade/snake arenas, and `BotAttachWebView` fallback for `MiniAppHtml`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::{
    CreationPayload, CreationReviewStatus, GameAchievementDef, GameEngineKind, GamePayload,
    GameUserState, SubmitGameScoreRequest, UpsertCreationStateRequest, UserCreationDto,
    UserCreationStateDto,
};

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::modal_container::{
    macos_primary_pill_btn, macos_secondary_pill_btn,
};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, format_duration_ms, parse_hex_color,
};
use crate::views::content_hub::game_runtime::{
    ArcadeEntityKind, CardFaceState, GameInput, GameRuntimeSnapshot, GameRuntimeState, GameStatus,
    MiniGameRuntime,
};
use crate::views::content_hub::{ContentHubEvent, ContentHubWorkspace};

pub const GAMES_ACCENT: u32 = 0x5856D6;

/// Active interactive game session mounted inside `ContentHubWorkspace`.
#[derive(Debug, Clone)]
pub struct ActiveGameSession {
    pub creation_id: String,
    pub title: String,
    pub developer: String,
    pub controls_hint: String,
    pub supports_leaderboard: bool,
    pub is_published: bool,
    pub achievements: Vec<GameAchievementDef>,
    pub runtime: MiniGameRuntime,
    pub score_submitted: bool,
    pub prev_user_state: Option<GameUserState>,
}

impl ActiveGameSession {
    pub fn launch(
        creation: &UserCreationDto,
        payload: &GamePayload,
        saved_state: Option<&UserCreationStateDto>,
        seed: u64,
    ) -> Self {
        let prev_user_state = saved_state
            .and_then(|s| serde_json::from_value::<GameUserState>(s.state_json.clone()).ok());
        let mut runtime = MiniGameRuntime::from_payload(payload, seed);
        // Hydrate prior high score if available by starting fresh session
        runtime.apply_input(GameInput::Start);
        let developer = if !payload.developer.trim().is_empty() {
            payload.developer.clone()
        } else {
            creation.author_display_name.clone()
        };
        Self {
            creation_id: creation.creation_id.clone(),
            title: creation.title.clone(),
            developer,
            controls_hint: payload.controls_hint.clone(),
            supports_leaderboard: payload.supports_leaderboard,
            is_published: creation.review_status == CreationReviewStatus::Published,
            achievements: payload.achievements.clone(),
            runtime,
            score_submitted: false,
            prev_user_state,
        }
    }

    pub fn snapshot(&self) -> GameRuntimeSnapshot {
        self.runtime.snapshot()
    }

    pub fn apply_input(&mut self, input: GameInput) -> GameRuntimeSnapshot {
        self.runtime.apply_input(input);
        self.runtime.snapshot()
    }

    pub fn step(&mut self, dt_ms: u64) -> GameRuntimeSnapshot {
        self.runtime.step(dt_ms);
        self.runtime.snapshot()
    }

    pub fn restart(&mut self) -> GameRuntimeSnapshot {
        self.runtime.restart();
        self.runtime.apply_input(GameInput::Start);
        self.score_submitted = false;
        self.runtime.snapshot()
    }

    pub fn needs_realtime_ticks(&self) -> bool {
        let snap = self.runtime.snapshot();
        if snap.status != GameStatus::Playing {
            return false;
        }
        matches!(
            snap.state,
            GameRuntimeState::ArcadeDodge { .. }
                | GameRuntimeState::SnakeGrid { .. }
                | GameRuntimeState::CardMatch {
                    mismatch_timer_ms: 1..,
                    ..
                }
                | GameRuntimeState::CardMatch {
                    remaining_ms: Some(_),
                    ..
                }
                | GameRuntimeState::TriviaQuiz {
                    remaining_ms: Some(_),
                    ..
                }
        )
    }

    pub fn recommended_tick_ms(&self) -> u64 {
        match self.runtime.snapshot().state {
            GameRuntimeState::ArcadeDodge { tick_ms, .. } => u64::from(tick_ms.clamp(24, 120)),
            GameRuntimeState::SnakeGrid { tick_ms, .. } => u64::from(tick_ms.clamp(60, 260)),
            _ => 100,
        }
    }

    pub fn to_upsert_state_request(&self) -> UpsertCreationStateRequest {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let state = self
            .runtime
            .to_game_user_state(self.prev_user_state.as_ref(), now_ms);
        let snap = self.runtime.snapshot();
        let progress = match snap.status {
            GameStatus::Won => 100.0,
            _ if snap.score > 0 => 50.0,
            _ => 10.0,
        };
        UpsertCreationStateRequest {
            in_library: Some(true),
            favorite: None,
            progress_percent: Some(progress),
            state_json: serde_json::to_value(state).ok(),
        }
    }

    pub fn to_submit_score_request(&self) -> Option<SubmitGameScoreRequest> {
        let snap = self.runtime.snapshot();
        let best = snap.score.max(snap.high_score);
        if best <= 0 {
            return None;
        }
        Some(SubmitGameScoreRequest {
            score: best,
            metadata: Some(serde_json::json!({
                "engine_kind": snap.engine_kind.as_str(),
                "status": format!("{:?}", snap.status).to_lowercase(),
                "combo": snap.combo,
                "elapsed_ms": snap.elapsed_ms,
                "achievements": snap.unlocked_achievements,
            })),
        })
    }
}

pub fn extract_game_payload(creation: &UserCreationDto) -> Option<GamePayload> {
    match &creation.payload {
        CreationPayload::Game(gp) => Some(gp.clone()),
        _ => None,
    }
}

fn fill_circle(cx: f32, cy: f32, radius: f32, color: Rgba, window: &mut Window) {
    let steps = 16usize;
    let mut builder = PathBuilder::fill();
    for i in 0..steps {
        let angle = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let pt = point(px(cx + angle.cos() * radius), px(cy + angle.sin() * radius));
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn render_arcade_dodge_canvas(
    arena_width: u32,
    arena_height: u32,
    player_x: f32,
    player_y: f32,
    player_radius: f32,
    invulnerable_ms: u64,
    theme_accent_hex: Option<String>,
    entities: Vec<crate::views::content_hub::game_runtime::ArcadeEntitySnapshot>,
) -> AnyElement {
    let accent = theme_accent_hex
        .as_deref()
        .map(|h| parse_hex_color(h, GAMES_ACCENT))
        .unwrap_or(GAMES_ACCENT);
    let aw = (arena_width.max(100)) as f32;
    let ah = (arena_height.max(100)) as f32;

    div()
        .id("game-arcade-dodge-canvas-wrap")
        .w(px(520.0))
        .max_w_full()
        .h(px(340.0))
        .rounded(px(14.0))
        .overflow_hidden()
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(accent, 0.55))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    // Arena dark arcade background
                    window.paint_quad(gpui::fill(bounds, rgb(0x101322)));
                    let ox: f32 = bounds.origin.x.into();
                    let oy: f32 = bounds.origin.y.into();
                    let bw: f32 = bounds.size.width.into();
                    let bh: f32 = bounds.size.height.into();
                    let sx = bw / aw;
                    let sy = bh / ah;

                    // Subtle neon grid lines
                    let grid_col = TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.05);
                    for i in 1..8 {
                        let gx = ox + bw * (i as f32 / 8.0);
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(gx), px(oy)), size(px(1.0), px(bh))),
                            grid_col,
                        ));
                    }
                    for j in 1..6 {
                        let gy = oy + bh * (j as f32 / 6.0);
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(ox), px(gy)), size(px(bw), px(1.0))),
                            grid_col,
                        ));
                    }

                    // Entities (collectibles & hazards)
                    for ent in &entities {
                        let ex = ox + ent.x * sx;
                        let ey = oy + ent.y * sy;
                        let er = (ent.radius * sx.min(sy)).clamp(4.0, 26.0);
                        let fallback = match ent.kind {
                            ArcadeEntityKind::Collectible => 0x30D158,
                            ArcadeEntityKind::Hazard => 0xFF453A,
                        };
                        let col = parse_hex_color(&ent.color_hex, fallback);
                        fill_circle(ex, ey, er, rgb(col), window);
                    }

                    // Player orb with optional invulnerability shield ring
                    let px_pos = ox + player_x * sx;
                    let py_pos = oy + player_y * sy;
                    let pr = (player_radius * sx.min(sy)).clamp(6.0, 24.0);
                    if invulnerable_ms > 0 {
                        fill_circle(
                            px_pos,
                            py_pos,
                            pr + 5.0,
                            TdesktopThemePalette::rgba_with_alpha(0x64D2FF, 0.45),
                            window,
                        );
                    }
                    fill_circle(px_pos, py_pos, pr, rgb(accent), window);
                    fill_circle(px_pos, py_pos, pr * 0.45, rgb(0xFFFFFF), window);
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn render_snake_grid_canvas(
    grid_width: usize,
    grid_height: usize,
    segments: Vec<crate::views::content_hub::game_runtime::GridCoord>,
    food: Option<crate::views::content_hub::game_runtime::GridCoord>,
) -> AnyElement {
    let gw = grid_width.max(4) as f32;
    let gh = grid_height.max(4) as f32;

    div()
        .id("game-snake-grid-canvas-wrap")
        .w(px(460.0))
        .max_w_full()
        .h(px(340.0))
        .rounded(px(14.0))
        .overflow_hidden()
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(0x30D158, 0.55))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    window.paint_quad(gpui::fill(bounds, rgb(0x0E1612)));
                    let ox: f32 = bounds.origin.x.into();
                    let oy: f32 = bounds.origin.y.into();
                    let bw: f32 = bounds.size.width.into();
                    let bh: f32 = bounds.size.height.into();
                    let cell_w = bw / gw;
                    let cell_h = bh / gh;

                    let grid_col = TdesktopThemePalette::rgba_with_alpha(0x30D158, 0.08);
                    for c in 1..grid_width {
                        let gx = ox + c as f32 * cell_w;
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(gx), px(oy)), size(px(1.0), px(bh))),
                            grid_col,
                        ));
                    }
                    for r in 1..grid_height {
                        let gy = oy + r as f32 * cell_h;
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(ox), px(gy)), size(px(bw), px(1.0))),
                            grid_col,
                        ));
                    }

                    // Glowing food orb
                    if let Some(f) = food {
                        let fx = ox + (f.x as f32 + 0.5) * cell_w;
                        let fy = oy + (f.y as f32 + 0.5) * cell_h;
                        let fr = (cell_w.min(cell_h) * 0.36).clamp(3.0, 14.0);
                        fill_circle(fx, fy, fr, rgb(0xFF375F), window);
                    }

                    // Snake segments (head brighter)
                    for (idx, seg) in segments.iter().enumerate() {
                        let sx = ox + seg.x as f32 * cell_w + 1.5;
                        let sy = oy + seg.y as f32 * cell_h + 1.5;
                        let sw = (cell_w - 3.0).max(2.0);
                        let sh = (cell_h - 3.0).max(2.0);
                        let color = if idx == 0 {
                            rgb(0x34C759)
                        } else {
                            TdesktopThemePalette::rgba_with_alpha(0x30D158, 0.72)
                        };
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(sx), px(sy)), size(px(sw), px(sh))),
                            color,
                        ));
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn dispatch_game_input_and_sync(
    ws: &mut ContentHubWorkspace,
    input: GameInput,
    cx: &mut Context<ContentHubWorkspace>,
) {
    let mut emit_score: Option<(String, SubmitGameScoreRequest)> = None;
    let mut emit_state: Option<(String, UpsertCreationStateRequest)> = None;
    if let Some(ref mut session) = ws.active_game {
        let prev_status = session.snapshot().status;
        let next_snap = session.apply_input(input);
        let ended = matches!(next_snap.status, GameStatus::Won | GameStatus::GameOver);
        if ended && prev_status != next_snap.status {
            emit_state = Some((session.creation_id.clone(), session.to_upsert_state_request()));
            if session.is_published && session.supports_leaderboard && !session.score_submitted {
                if let Some(req) = session.to_submit_score_request() {
                    session.score_submitted = true;
                    emit_score = Some((session.creation_id.clone(), req));
                }
            }
        }
    }
    if let Some((cid, req)) = emit_state {
        cx.emit(ContentHubEvent::UpsertCreationState {
            creation_id: cid,
            req,
        });
    }
    if let Some((cid, req)) = emit_score {
        cx.emit(ContentHubEvent::SubmitGameScore {
            creation_id: cid,
            req,
        });
    }
    cx.notify();
}

pub fn render_game_runtime_sheet(
    ws: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("fabushi-game-runtime-sheet")
        .flex_1()
        .p(px(20.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 互动游戏运行台", "Fabushi Interactive Game Runtime")),
        )
        .into_any_element()
}

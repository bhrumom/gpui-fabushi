//! GPUI stage renderer for CrewPile; pure 240Hz physics & layout re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::crew_pile::*;
pub use fabushi_ui_specs::avatar::crew_pile_physics::*;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use gpui::prelude::FluentBuilder;
use gpui::{Div, ObjectFit, ParentElement, PathBuilder, RenderImage, Styled, StyledImage, canvas, div, img, point, px, rgb};
use parking_lot::Mutex;

use super::eyefit::expression_def;
use super::silhouettes::{Silhouette, engine_shape_radii, silhouette_gpui_path};

fn crew_asset_path(rel: &str) -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join(rel);
    if manifest_dir.is_file() {
        return Some(manifest_dir);
    }
    for cwd_base in ["crates/gpui_telegram_desktop/assets", "assets"] {
        let cwd_candidate = PathBuf::from(cwd_base).join(rel);
        if cwd_candidate.is_file() {
            return Some(cwd_candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let mac_bundle = parent.join("../Resources/assets").join(rel);
            if mac_bundle.is_file() {
                return Some(mac_bundle);
            }
            let sibling_assets = parent.join("assets").join(rel);
            if sibling_assets.is_file() {
                return Some(sibling_assets);
            }
        }
    }
    None
}

fn load_bgra_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

fn shanhaijing_beast_for_crew_slug(slug: &str) -> &'static str {
    match slug.trim().to_ascii_lowercase().as_str() {
        "nexo" | "dragon" => "dragon",
        "vita" | "qilin" => "qilin",
        "cloe" | "phoenix" => "phoenix",
        "malu" | "jiuweihu" => "jiuweihu",
        "yoshi" | "baize" => "baize",
        "fred" | "kunpeng" => "kunpeng",
        "squircle" | "baihu" => "baihu",
        "nuage" | "xuanwu" => "xuanwu",
        "fantome" | "qingluan" => "qingluan",
        "poulpe" | "fuzhu" => "fuzhu",
        _ => "dragon",
    }
}

fn cached_shanhaijing_portrait(slug: &'static str) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, Option<Arc<RenderImage>>>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = map.lock().get(slug).cloned() {
        return entry;
    }
    let beast = shanhaijing_beast_for_crew_slug(slug);
    let thumb_rel = format!("shanhaijing_avatars/{beast}/thumb.webp");
    let bg_rel = format!("shanhaijing_avatars/{beast}/bg.webp");
    let loaded = crew_asset_path(&thumb_rel)
        .or_else(|| crew_asset_path(&bg_rel))
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|raw| load_bgra_render_image(&raw));
    map.lock().insert(slug, loaded.clone());
    loaded
}

fn cached_character_corps(slug: &'static str) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, Option<Arc<RenderImage>>>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = map.lock().get(slug).cloned() {
        return entry;
    }
    let rel = format!("openbot_plush/bloub/{slug}-corps.webp");
    let loaded = crew_asset_path(&rel)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|raw| load_bgra_render_image(&raw));
    map.lock().insert(slug, loaded.clone());
    loaded
}

fn parse_rgb_u32(hex: &str) -> u32 {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() >= 6 {
        u32::from_str_radix(&clean[0..6], 16).unwrap_or(0xE45206)
    } else {
        0xE45206
    }
}

#[derive(Debug, Clone, Default)]
pub struct CrewPileStageOptions {
    pub elapsed_sec: f64,
    pub viewport: Option<CrewRoom>,
    pub custom_urls: HashMap<String, String>,
    pub failed_urls: HashSet<String>,
}

pub fn render_crew_pile_stage(
    pile: &CrewPile,
    elapsed_sec: f64,
    failed_urls: Option<&HashSet<String>>,
) -> Div {
    let opts = CrewPileStageOptions {
        elapsed_sec,
        viewport: None,
        custom_urls: HashMap::new(),
        failed_urls: failed_urls.cloned().unwrap_or_default(),
    };
    render_crew_pile_stage_with_options(pile, &opts)
}

pub fn render_crew_pile_stage_with_options(pile: &CrewPile, opts: &CrewPileStageOptions) -> Div {
    let pit = pile.pit;
    let pit_scale = match opts.viewport {
        Some(room) if pit.width > 0.0 && pit.height > 0.0 => pit
            .unit
            .max(room.width / pit.width)
            .max(room.height / pit.height),
        _ => pit.unit,
    }
    .max(0.05) as f32;

    let stage_w = (pit.width as f32) * pit_scale;
    let stage_h = (pit.height as f32) * pit_scale;
    let poses = pile.poses_at(opts.elapsed_sec);

    let mut stage = div()
        .relative()
        .w(px(stage_w))
        .h(px(stage_h))
        .overflow_hidden();

    for (idx, body) in pile.bodies.iter().enumerate() {
        if !pile.reduced && !body.active {
            continue;
        }
        let Some(pose) = poses.get(idx).copied() else {
            continue;
        };
        stage = stage.child(render_crew_member_node(body, pose, pit_scale, opts));
    }
    stage
}

fn can_use_custom_url(url: &str, failed_urls: &HashSet<String>) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || failed_urls.contains(trimmed) {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let Some((_, b64)) = rest.split_once(";base64,") else {
            return false;
        };
        use base64::Engine as _;
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            return false;
        };
        return image::guess_format(&raw).is_ok();
    }
    if trimmed.starts_with('/') || trimmed.starts_with("file://") {
        let fs_path = trimmed.strip_prefix("file://").unwrap_or(trimmed);
        return std::path::Path::new(fs_path).is_file();
    }
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

fn render_crew_member_node(
    body: &CrewBody,
    pose: CrewPose,
    pit_scale: f32,
    opts: &CrewPileStageOptions,
) -> Div {
    let member = &body.member;
    let base_px = (member.size as f32) * pit_scale;
    let disp_w = (base_px * (pose.squash_x as f32)).max(4.0);
    let disp_h = (base_px * (pose.squash_y as f32)).max(4.0);
    let left_px = (pose.x as f32) * pit_scale + (base_px - disp_w) * 0.5;
    let top_px = (pose.y as f32) * pit_scale + (base_px - disp_h) * (member.cy as f32);

    let custom_valid = opts
        .custom_urls
        .get(&member.id)
        .filter(|u| can_use_custom_url(u, &opts.failed_urls))
        .cloned();

    if let Some(url) = custom_valid {
        return div()
            .absolute()
            .left(px(left_px))
            .top(px(top_px))
            .w(px(disp_w))
            .h(px(disp_h))
            .rounded_full()
            .border_2()
            .border_color(rgb(0x1C1C1E))
            .overflow_hidden()
            .child(img(url).w_full().h_full().object_fit(ObjectFit::Cover));
    }

    if let Some(portrait) = cached_shanhaijing_portrait(member.slug) {
        let circle_px = disp_w.min(disp_h).max(4.0);
        let c_left = left_px + (disp_w - circle_px) * 0.5;
        let c_top = top_px + (disp_h - circle_px) * 0.5;
        return div()
            .absolute()
            .left(px(c_left))
            .top(px(c_top))
            .w(px(circle_px))
            .h(px(circle_px))
            .rounded_full()
            .bg(rgb(0x1C1C1E))
            .border_2()
            .border_color(rgb(0x1C1C1E))
            .overflow_hidden()
            .child(
                img(portrait)
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover),
            );
    }

    let corps_img = cached_character_corps(member.slug);
    let face = body.face;
    let engine_shape = member.engine_shape;
    let ink_rgb = parse_rgb_u32(member.ink_hex);
    let tilt = pose.tilt;
    let sx = pose.squash_x;
    let sy = pose.squash_y;

    div()
        .absolute()
        .left(px(left_px))
        .top(px(top_px))
        .w(px(disp_w))
        .h(px(disp_h))
        .when_some(corps_img.clone(), |el, render_img| {
            el.child(
                img(render_img)
                    .w(px(disp_w))
                    .h(px(disp_h))
                    .object_fit(ObjectFit::Contain),
            )
        })
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    let center = bounds.center();
                    let min_dim = bounds.size.width.min(bounds.size.height);
                    let px_per_vb = f32::from(min_dim) / 316.0;
                    if corps_img.is_none() {
                        let sil = Silhouette {
                            radii: engine_shape_radii(engine_shape),
                            rot: tilt,
                            cx: 0.0,
                            cy: 0.0,
                            sx,
                            sy,
                        };
                        if let Some(path) = silhouette_gpui_path(&sil, center, px_per_vb) {
                            window.paint_path(path, rgb(ink_rgb));
                        }
                    }

                    let side = f32::from(min_dim);
                    let face_cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.496;
                    let face_cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.400;
                    let face_rx = side * 0.164;
                    let face_ry = side * 0.138;
                    let expr_def = expression_def(face.expression());
                    let eye_spread = face_rx * 0.375;
                    let eye_scale = if face.state == CrewFaceState::Wide {
                        1.18_f32
                    } else {
                        1.0_f32
                    };
                    let base_r = (face_rx * 0.155 * eye_scale).max(1.4);

                    // Rosy porcelain cheek blush
                    let blush_col = gpui::rgba(0xF287914A);
                    for sign in [-1.0_f32, 1.0_f32] {
                        let bx = face_cx + sign * face_rx * 0.50;
                        let by = face_cy + face_ry * 0.23;
                        let brx = (face_rx * 0.21).max(1.2);
                        let bry = (face_ry * 0.14).max(1.0);
                        let mut oval = PathBuilder::fill();
                        for step in 0..=14 {
                            let ang = (step as f32 / 14.0) * std::f32::consts::TAU;
                            let pt = point(px(bx + brx * ang.cos()), px(by + bry * ang.sin()));
                            if step == 0 {
                                oval.move_to(pt);
                            } else {
                                oval.line_to(pt);
                            }
                        }
                        oval.close();
                        if let Ok(path) = oval.build() {
                            window.paint_path(path, blush_col);
                        }
                    }

                    // Glossy obsidian bead eyes (or cheerful smiling arcs) + specular catchlight
                    for (side_idx, _spec) in expr_def.eyes.iter().enumerate() {
                        let sign = if side_idx == 0 { -1.0_f32 } else { 1.0_f32 };
                        let ex = face_cx + sign * eye_spread;
                        let ey = face_cy + face_ry * 0.015;
                        let rx = base_r * 0.96;
                        let ry = base_r * 1.04;
                        if face.happy {
                            let stroke_w = (base_r * 0.44).max(1.3);
                            let mut arc = PathBuilder::stroke(px(stroke_w));
                            let p0 = point(px(ex - rx * 1.15), px(ey + ry * 0.24));
                            let ctrl = point(px(ex), px(ey - ry * 0.88));
                            let p1 = point(px(ex + rx * 1.15), px(ey + ry * 0.24));
                            arc.move_to(p0);
                            arc.curve_to(p1, ctrl);
                            if let Ok(path) = arc.build() {
                                window.paint_path(path, rgb(0x221A24));
                            }
                        } else {
                            let mut oval = PathBuilder::fill();
                            for step in 0..=16 {
                                let ang = (step as f32 / 16.0) * std::f32::consts::TAU;
                                let pt = point(px(ex + rx * ang.cos()), px(ey + ry * ang.sin()));
                                if step == 0 {
                                    oval.move_to(pt);
                                } else {
                                    oval.line_to(pt);
                                }
                            }
                            oval.close();
                            if let Ok(path) = oval.build() {
                                window.paint_path(path, rgb(0x1E1624));
                            }
                            // Studio white catchlight
                            let cr = (base_r * 0.31).max(0.75);
                            let cx_hl = ex - rx * 0.27;
                            let cy_hl = ey - ry * 0.28;
                            let mut hl = PathBuilder::fill();
                            for step in 0..=10 {
                                let ang = (step as f32 / 10.0) * std::f32::consts::TAU;
                                let pt = point(px(cx_hl + cr * ang.cos()), px(cy_hl + cr * ang.sin()));
                                if step == 0 {
                                    hl.move_to(pt);
                                } else {
                                    hl.line_to(pt);
                                }
                            }
                            hl.close();
                            if let Ok(path) = hl.build() {
                                window.paint_path(path, rgb(0xFFFFFF));
                            }
                        }
                    }

                    // Sweet approachable smile
                    let mw = face_rx * if face.happy { 0.19 } else { 0.16 };
                    let my = face_cy + face_ry * 0.24;
                    let mut smile = PathBuilder::stroke(px((face_rx * 0.045).max(1.1)));
                    smile.move_to(point(px(face_cx - mw), px(my)));
                    smile.curve_to(
                        point(px(face_cx + mw), px(my)),
                        point(px(face_cx), px(my + face_ry * if face.happy { 0.22 } else { 0.16 })),
                    );
                    if let Ok(path) = smile.build() {
                        window.paint_path(path, rgb(0x3A282E));
                    }
                },
            )
            .absolute()
            .inset_0()
            .w(px(disp_w))
            .h(px(disp_h)),
        )
}

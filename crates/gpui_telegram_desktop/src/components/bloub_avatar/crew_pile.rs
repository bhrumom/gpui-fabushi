//! GPUI stage renderer for CrewPile; pure 240Hz physics & layout re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::crew_pile::*;
pub use fabushi_ui_specs::avatar::crew_pile_physics::*;

use std::collections::{HashMap, HashSet};

use fabushi_ui_specs::avatar::{PrismColorId, PrismFinish, PrismShapeId};
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::{Div, ObjectFit, ParentElement, Styled, StyledImage, div, img, px, rgb};

use super::plush_felt::plush_pixels;
use super::prism_renderer::cached_static_prism_render_image;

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

    let shape = PrismShapeId::from_seed(member.slug);
    let color = PrismColorId::resolve(Some(member.ink_hex), shape, member.slug);
    let mood = if body.face.happy {
        AvatarMood::Responded
    } else {
        AvatarMood::Idle
    };
    let target_pixels = plush_pixels(disp_w.max(disp_h), 2.0);
    let sprite = cached_static_prism_render_image(
        shape,
        color,
        PrismFinish::SilkyHolo,
        mood,
        target_pixels,
    );

    div()
        .absolute()
        .left(px(left_px))
        .top(px(top_px))
        .w(px(disp_w))
        .h(px(disp_h))
        .child(
            img(sprite)
                .w(px(disp_w))
                .h(px(disp_h))
                .object_fit(ObjectFit::Contain),
        )
}

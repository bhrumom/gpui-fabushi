use crate::theme::TdesktopThemePalette;
use gpui::prelude::FluentBuilder;
use gpui::*;

pub use crate::components::bloub_avatar::{
    ChannelAgentBrief, ChannelAvatarLayout, FeltStatusBadgeState, SidebarFeltBadge,
    render_channel_avatar, render_channel_avatar_with_hover, render_felt_status_badge,
    resolve_channel_brief_avatar_style, set_live_avatar_group_hover,
};
pub use crate::components::grok_bot_avatar::{
    GROK_COLOR_PALETTE, GrokBotAvatarProps, GrokPersonaState, render_grok_bot_avatar,
    render_grok_persona_avatar, trigger_grok_avatar_bounce, trigger_grok_avatar_spin,
};

pub fn parse_fabushi_hex_color(hex_or_name: &str) -> Option<u32> {
    let trimmed = hex_or_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(spec) = GROK_COLOR_PALETTE.iter().find(|spec| spec.id == lower) {
        return Some(spec.swatch_rgb);
    }
    if let Some(pcol) = fabushi_ui_specs::avatar::PrismColorId::parse(&lower) {
        return Some(pcol.swatch_rgb());
    }
    if let Some(ccol) = fabushi_ui_specs::avatar::CandyColorId::parse(&lower) {
        return Some(ccol.swatch_rgb());
    }
    let clean = trimmed.trim_start_matches('#');
    if clean.len() == 6 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(clean, 16).ok()
    } else if clean.len() == 3 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        let v = u32::from_str_radix(clean, 16).ok()?;
        let r = (v >> 8) & 0xF;
        let g = (v >> 4) & 0xF;
        let b = v & 0xF;
        Some(((r * 0x11) << 16) | ((g * 0x11) << 8) | (b * 0x11))
    } else {
        None
    }
}

fn avatar_initials(label: &str) -> String {
    let mut out = String::new();
    for part in label.split_whitespace().take(2) {
        if let Some(c) = part.chars().next() {
            out.push(c);
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out.to_uppercase()
}

/// Renders a bot avatar — defaulting all Fabushi/OpenBot bot silhouettes (`plush:*`, `blob`,
/// `pebble`, `squircle`, `tablet`, `wedge`, `hex`, `cloud`, `teardrop`, `""`, etc.) to live
/// 3D Fabushi Prism or Candy Vinyl avatars, `grok2d:*` to legacy 2D vector, and `"classic"` to
/// circular initials.
pub fn render_fabushi_shape_avatar(shape: &str, bg_hex: u32, label: &str, size_px: f32) -> Div {
    let norm = shape.trim();
    if norm.eq_ignore_ascii_case("classic") {
        let initials = avatar_initials(label);
        return div()
            .relative()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgb(bg_hex))
            .border_1()
            .border_color(rgba(0xFFFFFF38))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0xFFFFFF))
            .text_size(px((size_px * 0.36).clamp(9.0, 24.0)))
            .font_weight(FontWeight::BOLD)
            .child(initials);
    }

    if norm.to_ascii_lowercase().starts_with("grok2d:") {
        return render_grok_bot_avatar(GrokBotAvatarProps::new(
            label,
            norm,
            format!("#{:06X}", bg_hex & 0xFF_FFFF),
            size_px,
        ));
    }

    render_openbot_bot_plush_or_flat(
        norm,
        Some(format!("#{:06x}", bg_hex & 0xFF_FFFF)),
        label,
        GrokPersonaState::Idle,
        size_px,
        pal_paper_default(),
    )
}

const fn pal_paper_default() -> &'static str {
    crate::components::bloub_avatar::DEFAULT_PAPER
}

fn grok_persona_to_openbot_mood_and_activity(
    state: GrokPersonaState,
) -> (
    fabushi_ui_specs::contracts::avatar::AvatarMood,
    Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
) {
    use fabushi_ui_specs::contracts::avatar::{AgentStepActivity, AvatarMood};
    let mood = match state {
        GrokPersonaState::Sleeping | GrokPersonaState::Drowsy | GrokPersonaState::PoweringDown => {
            AvatarMood::Asleep
        }
        GrokPersonaState::Thinking
        | GrokPersonaState::Searching
        | GrokPersonaState::Working
        | GrokPersonaState::Writing
        | GrokPersonaState::Sending
        | GrokPersonaState::Uploading => AvatarMood::Working,
        GrokPersonaState::Loading | GrokPersonaState::Spawning | GrokPersonaState::Receiving => {
            AvatarMood::Connecting
        }
        GrokPersonaState::Notifying
        | GrokPersonaState::Alerting
        | GrokPersonaState::Listening
        | GrokPersonaState::Dictating => AvatarMood::Waiting,
        GrokPersonaState::Sad | GrokPersonaState::Scared | GrokPersonaState::Angry => {
            AvatarMood::Failed
        }
        GrokPersonaState::Happy
        | GrokPersonaState::Laughing
        | GrokPersonaState::Celebrate
        | GrokPersonaState::Proud
        | GrokPersonaState::Excited => AvatarMood::Responded,
        _ => AvatarMood::Idle,
    };
    let activity = match state {
        GrokPersonaState::Searching => Some(AgentStepActivity::Searching),
        GrokPersonaState::Writing => Some(AgentStepActivity::Editing),
        // Generic Thinking / Working leaves activity = None so OpenBot renders PlushState::Thinking
        // (3 pulsing felt dots + up-right gaze) in stage or working_faces cycles in sidebar.
        _ => None,
    };
    (mood, activity)
}

/// Maps explicit legacy Fabushi/Grok shape identifiers onto their OpenBot [`BloubShape`] equivalent.
/// Generic `"blob"`, `"teardrop"`, `""`, and `"plush"` return `None` so deterministic FNV-1a seeding applies.
pub fn legacy_shape_to_bloub_shape(
    shape: &str,
) -> Option<fabushi_ui_specs::contracts::avatar::BloubShape> {
    use fabushi_ui_specs::contracts::avatar::BloubShape;
    match shape.trim().to_ascii_lowercase().as_str() {
        "pebble" | "galet" => Some(BloubShape::Galet),
        "squircle" => Some(BloubShape::Squircle),
        "tablet" | "capsule" => Some(BloubShape::Capsule),
        "hex" | "hexagon" | "hexagone" => Some(BloubShape::Hexagone),
        "cloud" | "nuage" => Some(BloubShape::Nuage),
        "wedge" | "triangle" => Some(BloubShape::Triangle),
        "diamond" | "losange" => Some(BloubShape::Losange),
        "circle" | "cercle" => Some(BloubShape::Cercle),
        "shield" | "pentagone" => Some(BloubShape::Pentagone),
        "carre" => Some(BloubShape::Carre),
        "fantome" => Some(BloubShape::Fantome),
        "meduse" => Some(BloubShape::Meduse),
        "poulpe" => Some(BloubShape::Poulpe),
        other => BloubShape::parse(other),
    }
}

/// Parsed representation of a Fabushi / OpenBot `avatar_shape` + `avatar_color` pair,
/// supporting `prism:<id>`, `candy:<id>`, `sutra:<id>`, `headcase:<id>`, `plush:<shape>[.<expr>]`,
/// `bloub:<shape>[.<expr>]`, legacy Grok shape aliases, Prism & Candy Vinyl colorway IDs,
/// `#rrggbb` hex colors, named hues, and empty Auto color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFabushiAvatarSpec {
    pub style_flat: bool,
    pub shape: Option<fabushi_ui_specs::contracts::avatar::BloubShape>,
    pub head_case: Option<fabushi_ui_specs::avatar::head_cases::HeadCaseId>,
    pub prism_shape: Option<fabushi_ui_specs::avatar::PrismShapeId>,
    pub prism_color: Option<fabushi_ui_specs::avatar::PrismColorId>,
    pub candy_shape: Option<fabushi_ui_specs::avatar::PrismShapeId>,
    pub candy_color: Option<fabushi_ui_specs::avatar::CandyColorId>,
    pub expression: Option<fabushi_ui_specs::contracts::avatar::BloubExpression>,
    pub hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    pub color_hex: Option<String>,
}

/// Parses a Fabushi / OpenBot `avatar_shape` and `avatar_color` pair into canonical style,
/// silhouette, optional Fabushi Prism / Candy Vinyl 3D-SDF shape & colorway, optional 2.5D
/// Head Case identity, optional expression override, named hue, and lowercase `#rrggbb` hex color.
pub fn parse_fabushi_avatar_spec(raw_shape: &str, raw_color: &str) -> ParsedFabushiAvatarSpec {
    use fabushi_ui_specs::avatar::head_cases::HeadCaseId;
    use fabushi_ui_specs::avatar::{
        CandyColorId, PrismColorId, PrismShapeId, parse_candy_shape_wire,
    };
    use fabushi_ui_specs::contracts::avatar::{AvatarHue, BloubExpression, BloubShape};

    let lower_shape = raw_shape.trim().to_ascii_lowercase();
    let style_flat = lower_shape == "bloub" || lower_shape.starts_with("bloub:");
    let is_prism_prefixed = lower_shape == "prism" || lower_shape.starts_with("prism:");
    let is_candy_prefixed = lower_shape == "candy" || lower_shape.starts_with("candy:");
    let is_head_case_prefixed = lower_shape.starts_with("sutra:")
        || lower_shape.starts_with("headcase:")
        || lower_shape.starts_with("core:");
    let stripped = lower_shape
        .strip_prefix("plush:")
        .or_else(|| lower_shape.strip_prefix("bloub:"))
        .unwrap_or(lower_shape.as_str());
    let (shape_tok, expr_tok) = match stripped.split_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (stripped, None),
    };
    let shape = if is_head_case_prefixed || is_prism_prefixed || is_candy_prefixed {
        None
    } else {
        BloubShape::parse(shape_tok)
            .or_else(|| legacy_shape_to_bloub_shape(shape_tok))
            .or_else(|| legacy_shape_to_bloub_shape(stripped))
    };
    let prism_shape = if is_prism_prefixed {
        if lower_shape == "prism" {
            Some(PrismShapeId::Bell)
        } else {
            PrismShapeId::parse(&lower_shape)
        }
    } else {
        None
    };
    let candy_shape = if is_candy_prefixed {
        if lower_shape == "candy" {
            Some(PrismShapeId::Bell)
        } else {
            parse_candy_shape_wire(&lower_shape)
        }
    } else {
        None
    };
    let head_case = if style_flat
        || is_prism_prefixed
        || is_candy_prefixed
        || lower_shape == "classic"
        || lower_shape.starts_with("grok2d:")
    {
        None
    } else if is_head_case_prefixed {
        HeadCaseId::parse(&lower_shape)
    } else if lower_shape.starts_with("plush:") {
        HeadCaseId::parse(&format!("plush:{shape_tok}"))
    } else if matches!(
        lower_shape.as_str(),
        "" | "blob" | "teardrop" | "plush" | "sutra" | "headcase"
    ) {
        None
    } else {
        HeadCaseId::parse(shape_tok).or_else(|| shape.map(HeadCaseId::from_bloub_shape))
    };
    let expression = if is_head_case_prefixed || is_prism_prefixed || is_candy_prefixed {
        None
    } else {
        expr_tok.and_then(BloubExpression::parse)
    };

    let trimmed_color = raw_color.trim();
    let prism_color = PrismColorId::from_color_spec(trimmed_color);
    let candy_color = CandyColorId::from_color_spec(trimmed_color);
    let mut hue = None;
    let mut color_hex = None;
    if !trimmed_color.is_empty() {
        let lower = trimmed_color.to_ascii_lowercase();
        hue = match lower.as_str() {
            "red" | "coral" | "crimson" => Some(AvatarHue::Red),
            "orange" | "amber" | "peach" => Some(AvatarHue::Orange),
            "yellow" | "gold" => Some(AvatarHue::Yellow),
            "lime" => Some(AvatarHue::Lime),
            "green" | "emerald" | "mint" => Some(AvatarHue::Green),
            "cyan" | "teal" | "aqua" => Some(AvatarHue::Cyan),
            "blue" | "sky" | "azure" => Some(AvatarHue::Blue),
            "indigo" => Some(AvatarHue::Indigo),
            "violet" | "purple" | "lavender" => Some(AvatarHue::Violet),
            "magenta" | "pink" | "rose" => Some(AvatarHue::Magenta),
            _ => None,
        };
        if hue.is_none() {
            if let Some(rgb_u32) = parse_fabushi_hex_color(trimmed_color) {
                let formatted = format!("#{:06x}", rgb_u32 & 0xFF_FFFF);
                if fabushi_ui_specs::contracts::avatar::is_avatar_color(&formatted) {
                    color_hex = Some(formatted);
                }
            } else if let Some(pc) = PrismColorId::parse(trimmed_color) {
                color_hex = Some(pc.swatch_hex().to_string());
            } else if let Some(cc) = CandyColorId::parse(trimmed_color) {
                color_hex = Some(cc.swatch_hex().to_string());
            }
        }
    }

    ParsedFabushiAvatarSpec {
        style_flat,
        shape,
        head_case,
        prism_shape,
        prism_color,
        candy_shape,
        candy_color,
        expression,
        hue,
        color_hex,
    }
}

/// Formats a canonical OpenBot avatar shape specification (`plush:<shape>[.<expr>]` or
/// `bloub:<shape>[.<expr>]`) that satisfies `is_valid_openbot_avatar_shape`.
pub fn format_fabushi_avatar_shape_spec(
    style_flat: bool,
    shape: fabushi_ui_specs::contracts::avatar::BloubShape,
    expression: fabushi_ui_specs::contracts::avatar::BloubExpression,
) -> String {
    use fabushi_ui_specs::contracts::avatar::BloubExpression;
    let prefix = if style_flat { "bloub" } else { "plush" };
    if expression == BloubExpression::Neutre {
        format!("{prefix}:{}", shape.as_str())
    } else {
        format!("{prefix}:{}.{}", shape.as_str(), expression.as_str())
    }
}

/// Resolves legacy `(seed, shape, character, hue, color)` inputs into an active Fabushi Prism 3D
/// or Candy Vinyl 3D avatar style so no legacy caller ever renders retired 2.5D Head Cases.
pub fn resolve_plush_args_to_3d_style(
    seed: &str,
    shape: Option<fabushi_ui_specs::contracts::avatar::BloubShape>,
    character: Option<crate::components::bloub_avatar::PlushCharacterId>,
    hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    color: Option<&str>,
) -> ResolvedFabushiAvatarStyle {
    use fabushi_ui_specs::avatar::{CandyColorId, PrismColorId, PrismShapeId};
    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let prism_shape = shape
        .map(PrismShapeId::from_bloub_shape)
        .or_else(|| character.map(|ch| PrismShapeId::from_seed(ch.as_str())))
        .unwrap_or_else(|| PrismShapeId::from_seed(clean_seed));
    let color_hint = color
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .or_else(|| hue.map(fabushi_ui_specs::contracts::avatar::AvatarHue::label));
    if let Some(cc) = color_hint.and_then(CandyColorId::parse) {
        ResolvedFabushiAvatarStyle::Candy(prism_shape, cc)
    } else {
        let pc = PrismColorId::resolve(color_hint, prism_shape, clean_seed);
        ResolvedFabushiAvatarStyle::Prism(prism_shape, pc)
    }
}

/// Renders a live interactive Fabushi Prism 3D / Candy Vinyl 3D avatar for callers passing legacy
/// plush parameters, preserving slot identity, enclosing hover group, working-face cycling,
/// ambient motion mode, pointer gaze, and cutout ring.
#[allow(clippy::too_many_arguments)]
pub fn render_plush_bot_avatar_interactive_with_expression(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    shape: Option<fabushi_ui_specs::contracts::avatar::BloubShape>,
    character: Option<crate::components::bloub_avatar::PlushCharacterId>,
    expression: Option<fabushi_ui_specs::contracts::avatar::BloubExpression>,
    hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    color: Option<&str>,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    use crate::components::bloub_avatar::{
        AgentAvatarProps, LiveAvatarSpec, render_live_agent_avatar,
    };
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let normalized_color = color
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| fabushi_ui_specs::contracts::avatar::is_avatar_color(c));

    let style_3d = resolve_plush_args_to_3d_style(clean_seed, shape, character, hue, color);
    let (prism_opt, candy_opt) = match style_3d {
        ResolvedFabushiAvatarStyle::Prism(s, c) => (Some((s, c)), None),
        ResolvedFabushiAvatarStyle::Candy(s, c) => (None, Some((s, c))),
    };

    let mut props = AgentAvatarProps::new(clean_seed)
        .with_size(safe_size)
        .with_hue_and_color(hue, normalized_color)
        .with_mood(mood)
        .with_activity(activity)
        .with_working_faces(working_faces)
        .with_motion(motion)
        .with_follow_pointer(follow_pointer)
        .with_shape_override(shape)
        .with_prism_override(prism_opt)
        .with_candy_override(candy_opt)
        .with_allow_hover_face(true);
    props.expression_override = expression;
    props.cutout_ring = cutout_ring;
    props.dark_scheme = dark_scheme;

    render_live_agent_avatar(
        LiveAvatarSpec::new(instance_key, props)
            .with_optional_hover_group(hover_group_key.map(str::to_string))
            .with_character(character)
            .with_prism(prism_opt)
            .with_candy(candy_opt),
    )
}

/// Renders a live interactive Fabushi Prism 3D / Candy Vinyl 3D avatar with explicit slot identity,
/// enclosing hover group, working-face cycling, ambient motion mode, pointer gaze, and cutout ring.
#[allow(clippy::too_many_arguments)]
pub fn render_plush_bot_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    shape: Option<fabushi_ui_specs::contracts::avatar::BloubShape>,
    character: Option<crate::components::bloub_avatar::PlushCharacterId>,
    hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    color: Option<&str>,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    render_plush_bot_avatar_interactive_with_expression(
        instance_key,
        hover_group_key,
        seed,
        shape,
        character,
        None,
        hue,
        color,
        size_px,
        mood,
        activity,
        working_faces,
        motion,
        follow_pointer,
        cutout_ring,
        dark_scheme,
    )
}

/// Renders a live interactive Fabushi Prism 3D / Candy Vinyl 3D avatar across all legacy shapes,
/// colors, 7 moods, and 8 tool activities (`PROJECT.md` M1 contract).
pub fn render_plush_bot_avatar(
    seed: &str,
    shape: Option<fabushi_ui_specs::contracts::avatar::BloubShape>,
    hue: Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
    color: Option<&str>,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
) -> Div {
    use crate::components::bloub_avatar::AvatarMotionMode;
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let instance_key = format!("plush-bot|{clean_seed}|{shape:?}|{safe_size:.1}");
    render_plush_bot_avatar_interactive(
        instance_key,
        None,
        clean_seed,
        shape,
        None,
        hue,
        color,
        safe_size,
        mood,
        activity,
        false,
        AvatarMotionMode::Hover,
        false,
        None,
        true,
    )
}

/// Compatibility shim that seamlessly upgrades any legacy [`HeadCaseId`] caller onto the active
/// Fabushi Prism 3D-SDF avatar engine.
#[allow(clippy::too_many_arguments)]
pub fn render_head_case_bot_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    head_case: fabushi_ui_specs::avatar::head_cases::HeadCaseId,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    use fabushi_ui_specs::avatar::{PrismColorId, PrismShapeId};
    let clean_seed = if seed.trim().is_empty() {
        head_case.wire_id()
    } else {
        seed.trim()
    };
    let shape = PrismShapeId::ALL[head_case.index() % PrismShapeId::ALL.len()];
    let color = PrismColorId::resolve(None, shape, clean_seed);
    render_prism_bot_avatar_interactive(
        instance_key,
        hover_group_key,
        clean_seed,
        shape,
        color,
        size_px,
        mood,
        activity,
        working_faces,
        motion,
        follow_pointer,
        cutout_ring,
        dark_scheme,
    )
}

/// Renders a live interactive Fabushi Prism 3D-SDF Rainbow & Jewel Laser avatar.
#[allow(clippy::too_many_arguments)]
pub fn render_prism_bot_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    shape: fabushi_ui_specs::avatar::PrismShapeId,
    color: fabushi_ui_specs::avatar::PrismColorId,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    use crate::components::bloub_avatar::{
        AgentAvatarProps, LiveAvatarSpec, render_live_agent_avatar,
    };
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let clean_seed = if seed.trim().is_empty() {
        shape.wire_id()
    } else {
        seed.trim()
    };
    let mut props = AgentAvatarProps::new(clean_seed)
        .with_size(safe_size)
        .with_mood(mood)
        .with_activity(activity)
        .with_working_faces(working_faces)
        .with_motion(motion)
        .with_follow_pointer(follow_pointer)
        .with_prism_override(Some((shape, color)))
        .with_allow_hover_face(true);
    props.cutout_ring = cutout_ring;
    props.dark_scheme = dark_scheme;

    render_live_agent_avatar(
        LiveAvatarSpec::new(instance_key, props)
            .with_optional_hover_group(hover_group_key.map(str::to_string))
            .with_prism(Some((shape, color))),
    )
}

/// Renders a live interactive Fabushi Candy Vinyl 3D-SDF glossy macaron balloon avatar
/// with 3D obsidian bead eyes and wet liquid-white specular highlights.
#[allow(clippy::too_many_arguments)]
pub fn render_candy_bot_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    shape: fabushi_ui_specs::avatar::PrismShapeId,
    color: fabushi_ui_specs::avatar::CandyColorId,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    use crate::components::bloub_avatar::{
        AgentAvatarProps, LiveAvatarSpec, render_live_agent_avatar,
    };
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let clean_seed = if seed.trim().is_empty() {
        shape.candy_wire_id()
    } else {
        seed.trim()
    };
    let mut props = AgentAvatarProps::new(clean_seed)
        .with_size(safe_size)
        .with_mood(mood)
        .with_activity(activity)
        .with_working_faces(working_faces)
        .with_motion(motion)
        .with_follow_pointer(follow_pointer)
        .with_candy_override(Some((shape, color)))
        .with_allow_hover_face(true);
    props.cutout_ring = cutout_ring;
    props.dark_scheme = dark_scheme;

    render_live_agent_avatar(
        LiveAvatarSpec::new(instance_key, props)
            .with_optional_hover_group(hover_group_key.map(str::to_string))
            .with_candy(Some((shape, color))),
    )
}

/// Unified live 3D avatar rendering target across Fabushi desktop surfaces:
/// either Rainbow & Jewel Laser (`Prism`) or Creamy Macaron Glossy Balloon Vinyl (`Candy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedFabushiAvatarStyle {
    Prism(
        fabushi_ui_specs::avatar::PrismShapeId,
        fabushi_ui_specs::avatar::PrismColorId,
    ),
    Candy(
        fabushi_ui_specs::avatar::PrismShapeId,
        fabushi_ui_specs::avatar::CandyColorId,
    ),
}

/// Resolves any saved `(raw_shape, raw_color, seed)` into either Fabushi Prism 3D or Fabushi
/// Candy Vinyl 3D so legacy saved bots (`sutra:*`, `headcase:*`, `plush:*`, `bloub:*`, `""`,
/// `"blob"`) upgrade seamlessly to the active 3D studios (legacy `bloub:*` upgrades to Candy Vinyl;
/// legacy `sutra:*` / `headcase:*` / `plush:*` / `""` upgrades to Prism or Candy Vinyl when a
/// Candy colorway ID is specified).
pub fn resolve_live_fabushi_avatar_style(
    raw_shape: &str,
    raw_color: &str,
    seed: &str,
) -> ResolvedFabushiAvatarStyle {
    use fabushi_ui_specs::avatar::{CandyColorId, PrismColorId, PrismShapeId};

    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let parsed = parse_fabushi_avatar_spec(raw_shape, raw_color);
    let raw_col_trim = raw_color.trim();
    let raw_col_opt = (!raw_col_trim.is_empty()).then_some(raw_col_trim);

    if let Some(candy_shape) = parsed.candy_shape {
        let color = CandyColorId::resolve(raw_col_opt, candy_shape, clean_seed);
        return ResolvedFabushiAvatarStyle::Candy(candy_shape, color);
    }

    if let Some(prism_shape) = parsed.prism_shape {
        let color = PrismColorId::resolve(raw_col_opt, prism_shape, clean_seed);
        return ResolvedFabushiAvatarStyle::Prism(prism_shape, color);
    }

    // Legacy Flat (`bloub:*`) upgrades seamlessly into Candy Vinyl 3D.
    if parsed.style_flat {
        let shape = parsed
            .shape
            .map(PrismShapeId::from_bloub_shape)
            .unwrap_or_else(|| PrismShapeId::from_seed(clean_seed));
        let color = CandyColorId::resolve(raw_col_opt, shape, clean_seed);
        return ResolvedFabushiAvatarStyle::Candy(shape, color);
    }

    // Explicit Candy colorway ID with an unprefixed or legacy shape renders as Candy Vinyl.
    if let Some(explicit_candy_color) = CandyColorId::parse(raw_col_trim) {
        let shape = parsed
            .shape
            .map(PrismShapeId::from_bloub_shape)
            .unwrap_or_else(|| PrismShapeId::from_seed(clean_seed));
        return ResolvedFabushiAvatarStyle::Candy(shape, explicit_candy_color);
    }

    // All other legacy specs (`sutra:*`, `headcase:*`, `core:*`, `plush:*`, `""`, `"blob"`)
    // upgrade seamlessly to deterministic Fabushi Prism 3D.
    let shape = parsed
        .shape
        .map(PrismShapeId::from_bloub_shape)
        .unwrap_or_else(|| PrismShapeId::from_seed(clean_seed));
    let color = PrismColorId::resolve(raw_col_opt, shape, clean_seed);
    ResolvedFabushiAvatarStyle::Prism(shape, color)
}

/// Renders a live interactive Fabushi Prism or Candy Vinyl avatar from any saved `(raw_shape, raw_color)`.
#[allow(clippy::too_many_arguments)]
pub fn render_resolved_fabushi_bot_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    seed: &str,
    raw_shape: &str,
    raw_color: &str,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
) -> Div {
    match resolve_live_fabushi_avatar_style(raw_shape, raw_color, seed) {
        ResolvedFabushiAvatarStyle::Prism(shape, color) => render_prism_bot_avatar_interactive(
            instance_key,
            hover_group_key,
            seed,
            shape,
            color,
            size_px,
            mood,
            activity,
            working_faces,
            motion,
            follow_pointer,
            cutout_ring,
            dark_scheme,
        ),
        ResolvedFabushiAvatarStyle::Candy(shape, color) => render_candy_bot_avatar_interactive(
            instance_key,
            hover_group_key,
            seed,
            shape,
            color,
            size_px,
            mood,
            activity,
            working_faces,
            motion,
            follow_pointer,
            cutout_ring,
            dark_scheme,
        ),
    }
}

/// Canonical renderer for a cloud-persisted Fabushi/OpenBot bot avatar given its
/// `(seed / agent_id, raw_shape, raw_color)` — guarantees identical silhouette and character
/// across Sidebar, Stage Header, Create Group Modal, Global Search, Mention Popup,
/// Group Cluster, Message Bubbles, and Inspector Member Roster.
pub fn render_canonical_bot_avatar(
    seed: &str,
    raw_shape: Option<&str>,
    raw_color: Option<&str>,
    size_px: f32,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    dark_scheme: bool,
) -> Div {
    use crate::components::bloub_avatar::AvatarMotionMode;

    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let trimmed_shape = raw_shape.unwrap_or("").trim();
    let lower_shape = trimmed_shape.to_ascii_lowercase();
    let raw_col = raw_color.unwrap_or("").trim();

    if lower_shape == "classic" {
        let bg_rgb = parse_fabushi_hex_color(raw_col).unwrap_or(0x8B5CF6);
        return render_fabushi_shape_avatar("classic", bg_rgb, clean_seed, size_px);
    }

    let instance_key = format!("canonical-bot|{clean_seed}|{lower_shape}|{raw_col}|{size_px:.1}");
    render_resolved_fabushi_bot_avatar_interactive(
        instance_key,
        None,
        clean_seed,
        trimmed_shape,
        raw_col,
        size_px,
        mood,
        activity,
        false,
        AvatarMotionMode::Hover,
        false,
        None,
        dark_scheme,
    )
}

/// Renders an OpenBot 3D `PlushBot` (or flat `:flat:\d+` / custom photo) avatar through a stateful
/// [`crate::components::bloub_avatar::AgentAvatarController`], enforcing `ACTIVITY_HOLD_MS = 1400ms`.
pub fn render_plush_bot_avatar_with_controller(
    props: &crate::components::bloub_avatar::AgentAvatarProps,
    controller: &mut crate::components::bloub_avatar::AgentAvatarController,
    now_ms: u64,
) -> Div {
    controller.sync_url(props.avatar_url.as_deref());
    controller.sync_activity(props.activity, now_ms);
    crate::components::bloub_avatar::render_agent_avatar(
        props,
        Some(controller),
        (now_ms as f64) / 1000.0,
    )
}

pub fn is_usable_custom_avatar_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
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

/// Rich per-member metadata attached to the group header avatar row so clicking an individual
/// member avatar (such as the group owner `群主` or a bot) opens their profile/info cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GroupHeaderMemberInfo {
    pub user_id: u64,
    pub display_name: String,
    pub username: Option<String>,
    pub role: String,
    pub is_bot: bool,
    pub is_owner: bool,
    pub is_self: bool,
    pub brief: ChannelAgentBrief,
}

/// Single-source-of-truth deterministic avatar seed for any human user across every Fabushi
/// surface (bottom-left account rail, group header, pinned cluster, group settings, member
/// roster, message bubbles, contact profile, settings profile, and Community Moments).
///
/// Always prefers the immutable `user:{user_id}` key whenever `user_id > 0` so a user's avatar
/// never drifts across surfaces due to display-name formatting, `@username` prefixes, or group
/// context.
pub fn canonical_user_avatar_seed(
    user_id: u64,
    display_name: &str,
    username: Option<&str>,
) -> String {
    if user_id > 0 {
        return format!("user:{user_id}");
    }
    let clean_name = display_name.trim();
    if !clean_name.is_empty() {
        return clean_name.to_string();
    }
    if let Some(uname) = username
        .map(|u| u.trim().trim_start_matches('@'))
        .filter(|u| !u.is_empty())
    {
        return uname.to_string();
    }
    "fabushi-workspace".to_string()
}

/// Resolves the canonical 3D Prism style for a human user when no custom profile photo is set.
pub fn canonical_user_avatar_style(
    user_id: u64,
    display_name: &str,
    username: Option<&str>,
) -> ResolvedFabushiAvatarStyle {
    let seed = canonical_user_avatar_seed(user_id, display_name, username);
    resolve_live_fabushi_avatar_style("", "", &seed)
}

/// Builds a canonical [`ChannelAgentBrief`] for a human user (self, group owner, or member),
/// guaranteeing 1:1 visual parity with the bottom-left account button, Settings profile,
/// message bubbles, and contact profile.
pub fn canonical_user_avatar_brief(
    user_id: u64,
    display_name: &str,
    username: Option<&str>,
    avatar_url: Option<String>,
) -> ChannelAgentBrief {
    let seed = canonical_user_avatar_seed(user_id, display_name, username);
    let clean_url = avatar_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty() && is_usable_custom_avatar_url(u));
    ChannelAgentBrief {
        id: seed.clone(),
        avatar_seed: Some(seed),
        avatar_hue: None,
        avatar_color: None,
        avatar_url: clean_url,
    }
}

/// Builds a canonical [`ChannelAgentBrief`] for an AI bot, preserving the full wire shape
/// (`prism:*`, `candy:*`, `plush:*`, `bloub:*`) and colorway (`PrismColorId`, `CandyColorId`,
/// `#rrggbb`) without lossy legacy normalization.
pub fn canonical_bot_avatar_brief(
    bot_user_id: u64,
    agent_id: &str,
    raw_shape: &str,
    raw_color: &str,
    avatar_url: Option<String>,
) -> ChannelAgentBrief {
    let clean_seed = if !agent_id.trim().is_empty() {
        agent_id.trim().to_string()
    } else if bot_user_id > 0 {
        format!("bot-{bot_user_id}")
    } else {
        "agent".to_string()
    };
    let clean_shape = raw_shape.trim();
    let clean_color = raw_color.trim();
    let encoded_seed = if !clean_shape.is_empty() {
        format!("{clean_shape}|{clean_seed}")
    } else {
        clean_seed.clone()
    };
    let clean_url = avatar_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty() && is_usable_custom_avatar_url(u));
    ChannelAgentBrief {
        id: clean_seed,
        avatar_seed: Some(encoded_seed),
        avatar_hue: None,
        avatar_color: (!clean_color.is_empty()).then(|| clean_color.to_string()),
        avatar_url: clean_url,
    }
}

/// Renders a human user's canonical avatar (uploaded custom photo if valid, otherwise their
/// deterministic frameless Prism 3D silhouette keyed by [`canonical_user_avatar_seed`]).
pub fn render_canonical_user_avatar_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    user_id: u64,
    display_name: &str,
    username: Option<&str>,
    custom_photo_url: Option<&str>,
    size_px: f32,
    follow_pointer: bool,
    dark_scheme: bool,
) -> Div {
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    if let Some(photo_src) = custom_photo_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None))
    {
        return div()
            .w(px(safe_size))
            .h(px(safe_size))
            .flex_shrink_0()
            .rounded_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(
                img(photo_src)
                    .w(px(safe_size))
                    .h(px(safe_size))
                    .object_fit(ObjectFit::Cover),
            );
    }
    let seed = canonical_user_avatar_seed(user_id, display_name, username);
    render_resolved_fabushi_bot_avatar_interactive(
        instance_key,
        hover_group_key,
        &seed,
        "",
        "",
        safe_size,
        fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
        None,
        false,
        crate::components::bloub_avatar::AvatarMotionMode::Hover,
        follow_pointer,
        None,
        dark_scheme,
    )
}

/// Non-pointer-tracking wrapper around [`render_canonical_user_avatar_interactive`].
pub fn render_canonical_user_avatar(
    user_id: u64,
    display_name: &str,
    username: Option<&str>,
    custom_photo_url: Option<&str>,
    size_px: f32,
    dark_scheme: bool,
) -> Div {
    let seed = canonical_user_avatar_seed(user_id, display_name, username);
    render_canonical_user_avatar_interactive(
        format!("canonical-user|{seed}|{size_px:.1}"),
        None,
        user_id,
        display_name,
        username,
        custom_photo_url,
        size_px,
        false,
        dark_scheme,
    )
}

/// 16 Original Fabushi Prism 3D-SDF Rainbow & Jewel Laser avatar presets (`prism:*` wire tokens).
pub const FABUSHI_PRISM_AVATAR_PRESETS: [(&str, &str); 16] = [
    ("prism:bell", "醒神小铃 · BELL"),
    ("prism:paperplane", "折纸飞翼 · PLANE"),
    ("prism:lantern", "浮光灯笼 · LANTERN"),
    ("prism:mushroom", "蘑菇小灯 · MUSHROOM"),
    ("prism:rocket", "口袋火箭 · ROCKET"),
    ("prism:teacup", "暖心茶杯 · TEACUP"),
    ("prism:teapot", "胖茶壶 · TEAPOT"),
    ("prism:boat", "折纸小船 · BOAT"),
    ("prism:crown", "小皇冠 · CROWN"),
    ("prism:balloon", "漂浮气球 · BALLOON"),
    ("prism:umbrella", "晴雨小伞 · UMBRELLA"),
    ("prism:prism", "棱镜晶石 · PRISM"),
    ("prism:earphone", "耳机团子 · EARPHONE"),
    ("prism:camera", "拍立得 · CAMERA"),
    ("prism:kite", "追风风筝 · KITE"),
    ("prism:key", "秘钥小偶 · KEY"),
];

/// Resolves the bilingual label (`"醒神小铃 · BELL"`, etc.) for a `prism:*` wire avatar spec.
pub fn prism_preset_label(raw_shape: &str) -> Option<&'static str> {
    let trimmed = raw_shape.trim().to_ascii_lowercase();
    if trimmed == "prism" {
        return Some(FABUSHI_PRISM_AVATAR_PRESETS[0].1);
    }
    if !trimmed.starts_with("prism:") {
        return None;
    }
    let shape = fabushi_ui_specs::avatar::PrismShapeId::parse(&trimmed)?;
    Some(FABUSHI_PRISM_AVATAR_PRESETS[shape.index()].1)
}

/// 16 Original Fabushi Candy Vinyl 3D-SDF glossy macaron balloon presets (`candy:*` wire tokens).
pub const FABUSHI_CANDY_AVATAR_PRESETS: [(&str, &str); 16] = [
    ("candy:bell", "醒神小铃 · BELL"),
    ("candy:paperplane", "折纸飞翼 · PLANE"),
    ("candy:lantern", "浮光灯笼 · LANTERN"),
    ("candy:mushroom", "蘑菇小灯 · MUSHROOM"),
    ("candy:rocket", "口袋火箭 · ROCKET"),
    ("candy:teacup", "暖心茶杯 · TEACUP"),
    ("candy:teapot", "胖茶壶 · TEAPOT"),
    ("candy:boat", "折纸小船 · BOAT"),
    ("candy:crown", "小皇冠 · CROWN"),
    ("candy:balloon", "漂浮气球 · BALLOON"),
    ("candy:umbrella", "晴雨小伞 · UMBRELLA"),
    ("candy:prism", "棱镜晶石 · PRISM"),
    ("candy:earphone", "耳机团子 · EARPHONE"),
    ("candy:camera", "拍立得 · CAMERA"),
    ("candy:kite", "追风风筝 · KITE"),
    ("candy:key", "秘钥小偶 · KEY"),
];

/// Resolves the bilingual label (`"醒神小铃 · BELL"`, etc.) for a `candy:*` wire avatar spec.
pub fn candy_preset_label(raw_shape: &str) -> Option<&'static str> {
    let trimmed = raw_shape.trim().to_ascii_lowercase();
    if trimmed == "candy" {
        return Some(FABUSHI_CANDY_AVATAR_PRESETS[0].1);
    }
    if !trimmed.starts_with("candy:") {
        return None;
    }
    let shape = fabushi_ui_specs::avatar::parse_candy_shape_wire(&trimmed)?;
    Some(FABUSHI_CANDY_AVATAR_PRESETS[shape.index()].1)
}

/// Curated Fabushi《山海经》2.5D Living Avatar presets (`plush:*` wire tokens preserved for
/// backward compatibility) shared by legacy callers and regression suites.
pub const OPENBOT_PLUSH_AVATAR_PRESETS: [(&str, &str); 10] = [
    ("plush:nexo", "青龙 · 应龙"),
    ("plush:vita", "瑞兽 · 麒麟"),
    ("plush:cloe", "盛世 · 凤凰"),
    ("plush:malu", "青丘 · 九尾狐"),
    ("plush:yoshi", "东望 · 白泽"),
    ("plush:fred", "北冥 · 鲲鹏"),
    ("plush:squircle", "西方 · 白虎"),
    ("plush:nuage", "北方 · 玄武"),
    ("plush:fantome", "瑶池 · 青鸾"),
    ("plush:poulpe", "白玉 · 夫诸"),
];

/// Resolves the canonical《山海经》display label for a `plush:*` wire avatar spec (or bare token).
pub fn shanhaijing_preset_label(raw_shape: &str) -> Option<&'static str> {
    let trimmed = raw_shape.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed
        .strip_prefix("plush:")
        .unwrap_or(trimmed.as_str())
        .split('.')
        .next()
        .unwrap_or("");
    OPENBOT_PLUSH_AVATAR_PRESETS
        .iter()
        .find(|(spec, _)| spec.strip_prefix("plush:").unwrap_or(spec) == normalized)
        .map(|(_, label)| *label)
}

/// 12 Buddhist Sutra 2.5D Head Cases avatar presets (`sutra:*` canonical wire tokens).
pub const FABUSHI_SUTRA_AVATAR_PRESETS: [(&str, &str); 12] = [
    ("sutra:shakya", "释迦世尊 · SHAKYA"),
    ("sutra:guanyin", "白衣观音 · GUANYIN"),
    ("sutra:manjushri", "五髻文殊 · MANJUSHRI"),
    ("sutra:vimalakirti", "维摩居士 · VIMALAKIRTI"),
    ("sutra:ksitigarbha", "地藏愿王 · KSITIGARBHA"),
    ("sutra:ananda", "多闻阿难 · ANANDA"),
    ("sutra:kasyapa", "头陀迦叶 · KASYAPA"),
    ("sutra:sudhana", "善财童子 · SUDHANA"),
    ("sutra:bodhidharma", "面壁达摩 · DHARMA"),
    ("sutra:budai", "布袋弥勒 · BUDAI"),
    ("sutra:weituo", "护法韦驮 · WEITUO"),
    ("sutra:longnv", "献珠龙女 · NAGA GIRL"),
];

/// 18 Fabushi Crew &《山海经》2.5D Head Cases avatar presets (`headcase:*` canonical wire tokens).
pub const FABUSHI_CREW_AVATAR_PRESETS: [(&str, &str); 18] = [
    ("headcase:astro", "远航宇航员 · ASTRO"),
    ("headcase:noir", "墨影侦探 · NOIR"),
    ("headcase:mecha", "铁芯机仆 · MECHA"),
    ("headcase:botanist", "苍木树灵 · SYLVAN"),
    ("headcase:kitsune", "青丘狐面 · KITSUNE"),
    ("headcase:ronin", "青龙剑客 · AZURE"),
    ("headcase:oracle", "白泽玄术 · ORACLE"),
    ("headcase:diver", "深潜鲲鹏 · NAUTILUS"),
    ("headcase:phantom", "夜枭暗影 · NOCTURNE"),
    ("headcase:aviator", "赤翼飞客 · PHOENIX"),
    ("headcase:alchemist", "炼金博士 · ALCHEMIST"),
    ("headcase:chef", "食神大厨 · MAESTRO"),
    ("headcase:tiger", "白虎拳手 · BAIHU"),
    ("headcase:catbot", "招财墨猫 · INKCAT"),
    ("headcase:turtle", "玄武隐士 · XUANWU"),
    ("headcase:shaman", "灵鹿夫诸 · FUZHU"),
    ("headcase:vinyl", "音浪骑师 · GROOVE"),
    ("headcase:glitch", "游灵墨客 · MOKE"),
];

/// Complete 30-character Fabushi Head Cases catalog (12 Buddhist Sutra + 18 Crew &《山海经》).
pub const FABUSHI_ALL_HEAD_CASE_PRESETS: [(&str, &str); 30] = [
    ("sutra:shakya", "释迦世尊 · SHAKYA"),
    ("sutra:guanyin", "白衣观音 · GUANYIN"),
    ("sutra:manjushri", "五髻文殊 · MANJUSHRI"),
    ("sutra:vimalakirti", "维摩居士 · VIMALAKIRTI"),
    ("sutra:ksitigarbha", "地藏愿王 · KSITIGARBHA"),
    ("sutra:ananda", "多闻阿难 · ANANDA"),
    ("sutra:kasyapa", "头陀迦叶 · KASYAPA"),
    ("sutra:sudhana", "善财童子 · SUDHANA"),
    ("sutra:bodhidharma", "面壁达摩 · DHARMA"),
    ("sutra:budai", "布袋弥勒 · BUDAI"),
    ("sutra:weituo", "护法韦驮 · WEITUO"),
    ("sutra:longnv", "献珠龙女 · NAGA GIRL"),
    ("headcase:astro", "远航宇航员 · ASTRO"),
    ("headcase:noir", "墨影侦探 · NOIR"),
    ("headcase:mecha", "铁芯机仆 · MECHA"),
    ("headcase:botanist", "苍木树灵 · SYLVAN"),
    ("headcase:kitsune", "青丘狐面 · KITSUNE"),
    ("headcase:ronin", "青龙剑客 · AZURE"),
    ("headcase:oracle", "白泽玄术 · ORACLE"),
    ("headcase:diver", "深潜鲲鹏 · NAUTILUS"),
    ("headcase:phantom", "夜枭暗影 · NOCTURNE"),
    ("headcase:aviator", "赤翼飞客 · PHOENIX"),
    ("headcase:alchemist", "炼金博士 · ALCHEMIST"),
    ("headcase:chef", "食神大厨 · MAESTRO"),
    ("headcase:tiger", "白虎拳手 · BAIHU"),
    ("headcase:catbot", "招财墨猫 · INKCAT"),
    ("headcase:turtle", "玄武隐士 · XUANWU"),
    ("headcase:shaman", "灵鹿夫诸 · FUZHU"),
    ("headcase:vinyl", "音浪骑师 · GROOVE"),
    ("headcase:glitch", "游灵墨客 · MOKE"),
];

/// Resolves the bilingual Chinese + English display label (`"释迦世尊 · SHAKYA"`, etc.) for any
/// `sutra:*`, `headcase:*`, `plush:*`, or bare Head Cases avatar token.
pub fn head_case_preset_label(raw_shape: &str) -> Option<&'static str> {
    let trimmed = raw_shape.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed == "classic"
        || trimmed == "prism"
        || trimmed.starts_with("prism:")
        || trimmed == "candy"
        || trimmed.starts_with("candy:")
        || trimmed == "bloub"
        || trimmed.starts_with("bloub:")
        || trimmed.starts_with("grok2d:")
    {
        return None;
    }
    let normalized = if let Some(rest) = trimmed.strip_prefix("plush:") {
        let base = rest.split('.').next().unwrap_or("");
        format!("plush:{base}")
    } else {
        trimmed
    };
    let hc = fabushi_ui_specs::avatar::head_cases::HeadCaseId::parse(&normalized)?;
    Some(FABUSHI_ALL_HEAD_CASE_PRESETS[hc.index()].1)
}

/// Curated Fabushi flat parametric avatar specs (`bloub:*`) preserved for backward compatibility.
pub const OPENBOT_BLOUB_AVATAR_PRESETS: [(&str, &str); 8] = [
    ("bloub:squircle", "Cherry Blossom"),
    ("bloub:cercle", "Sunny Daisy"),
    ("bloub:galet", "Sunny Lemon"),
    ("bloub:nuage", "Clover Bloom"),
    ("bloub:hexagone", "Crisp Apple"),
    ("bloub:fantome", "Cozy Pear"),
    ("bloub:meduse", "Bellflower"),
    ("bloub:poulpe", "Pomegranate"),
];

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_openbot_bot_plush_or_flat_interactive(
    instance_key: impl Into<String>,
    hover_group_key: Option<&str>,
    raw_shape: &str,
    color_hex: Option<String>,
    label: &str,
    mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    working_faces: bool,
    motion: crate::components::bloub_avatar::AvatarMotionMode,
    follow_pointer: bool,
    cutout_ring: Option<crate::components::bloub_avatar::SidebarPlushRingKind>,
    dark_scheme: bool,
    size_px: f32,
) -> Div {
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let base_seed = if label.trim().is_empty() {
        "agent"
    } else {
        label.trim()
    };
    render_resolved_fabushi_bot_avatar_interactive(
        instance_key,
        hover_group_key,
        base_seed,
        raw_shape,
        color_hex.as_deref().unwrap_or(""),
        safe_size,
        mood,
        activity,
        working_faces,
        motion,
        follow_pointer,
        cutout_ring,
        dark_scheme,
    )
}

pub(crate) fn render_openbot_bot_plush_or_flat(
    raw_shape: &str,
    color_hex: Option<String>,
    label: &str,
    persona_state: GrokPersonaState,
    size_px: f32,
    _paper_hex: &str,
) -> Div {
    use crate::components::bloub_avatar::AvatarMotionMode;
    let (mood, activity) = grok_persona_to_openbot_mood_and_activity(persona_state);
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let instance_key = format!(
        "openbot-bot|{}|{}|{:.1}",
        raw_shape.trim(),
        label.trim(),
        safe_size
    );
    render_openbot_bot_plush_or_flat_interactive(
        instance_key,
        None,
        raw_shape,
        color_hex,
        label,
        mood,
        activity,
        false,
        AvatarMotionMode::Hover,
        false,
        None,
        true,
        safe_size,
    )
}

pub struct Avatar {
    pub label: String,
    pub size: f32,
    pub color: u32,
    pub avatar_url: Option<String>,
    pub shape: Option<String>,
    pub color_spec: Option<String>,
    pub persona_state: GrokPersonaState,
    pub is_online: bool,
    pub palette: TdesktopThemePalette,
}

impl Avatar {
    pub fn new(label: impl Into<String>, size: f32) -> Self {
        Self {
            label: label.into(),
            size,
            color: 0x2AABEE,
            avatar_url: None,
            shape: None,
            color_spec: None,
            persona_state: GrokPersonaState::Idle,
            is_online: false,
            palette: TdesktopThemePalette::default(),
        }
    }

    pub fn with_color(mut self, color: u32) -> Self {
        self.color = color;
        self
    }

    pub fn with_image_url(mut self, url: Option<String>) -> Self {
        self.avatar_url = url.filter(|u| !u.trim().is_empty());
        self
    }

    pub fn with_shape(mut self, shape: impl Into<String>) -> Self {
        let s = shape.into();
        self.shape = if s.trim().is_empty() { None } else { Some(s) };
        self
    }

    pub fn with_color_spec(mut self, color_spec: impl Into<String>) -> Self {
        let s = color_spec.into();
        self.color_spec = if s.trim().is_empty() { None } else { Some(s) };
        self
    }

    pub fn with_persona_state(mut self, persona_state: GrokPersonaState) -> Self {
        self.persona_state = persona_state;
        self
    }

    pub fn with_online(mut self, is_online: bool) -> Self {
        self.is_online = is_online;
        self
    }

    pub fn with_palette(mut self, palette: TdesktopThemePalette) -> Self {
        self.palette = palette;
        self
    }

    fn initials(&self) -> String {
        avatar_initials(&self.label)
    }
}

impl Render for Avatar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let initials = self.initials();
        let dot_size = (self.size * 0.26).clamp(8.0, 14.0);
        let resolved_color = self
            .color_spec
            .as_deref()
            .and_then(parse_fabushi_hex_color)
            .unwrap_or(self.color);

        let usable_url = self
            .avatar_url
            .as_deref()
            .filter(|u| is_usable_custom_avatar_url(u));

        if let Some(shape) = &self.shape {
            if usable_url.is_none() && !shape.trim().eq_ignore_ascii_case("classic") {
                let rendered = if shape.trim().to_ascii_lowercase().starts_with("grok2d:") {
                    let color_arg = self
                        .color_spec
                        .clone()
                        .unwrap_or_else(|| format!("#{:06X}", resolved_color & 0xFF_FFFF));
                    render_grok_bot_avatar(
                        GrokBotAvatarProps::new(&self.label, shape, color_arg, self.size)
                            .with_state(self.persona_state)
                            .with_surface_bg(pal.dialogs_bg),
                    )
                } else {
                    let color_arg = self
                        .color_spec
                        .as_deref()
                        .filter(|c| {
                            fabushi_ui_specs::avatar::PrismColorId::parse(c).is_some()
                                || fabushi_ui_specs::avatar::CandyColorId::parse(c).is_some()
                        })
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("#{:06x}", resolved_color & 0xFF_FFFF));
                    let paper_hex = format!("#{:06x}", pal.dialogs_bg & 0xFF_FFFF);
                    render_openbot_bot_plush_or_flat(
                        shape,
                        Some(color_arg),
                        &self.label,
                        self.persona_state,
                        self.size,
                        &paper_hex,
                    )
                };
                return rendered.when(self.is_online, |el| {
                    el.child(
                        div()
                            .absolute()
                            .right(px(0.0))
                            .bottom(px(0.0))
                            .w(px(dot_size))
                            .h(px(dot_size))
                            .rounded_full()
                            .bg(rgb(pal.online_dot_fg))
                            .border_2()
                            .border_color(rgb(pal.dialogs_bg)),
                    )
                });
            }
        }

        div()
            .relative()
            .w(px(self.size))
            .h(px(self.size))
            .rounded_full()
            .bg(rgb(resolved_color))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(pal.active_button_fg))
            .text_size(px((self.size * 0.36).clamp(11.0, 26.0)))
            .font_weight(FontWeight::BOLD)
            .map(|el| {
                if let Some(url) = usable_url {
                    el.overflow_hidden().child(
                        img(url.to_string())
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Cover),
                    )
                } else {
                    el.child(initials)
                }
            })
            .when(self.is_online, |el| {
                el.child(
                    div()
                        .absolute()
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .w(px(dot_size))
                        .h(px(dot_size))
                        .rounded_full()
                        .bg(rgb(pal.online_dot_fg))
                        .border_2()
                        .border_color(rgb(pal.dialogs_bg)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn parse_fabushi_hex_color_supports_hex6_hex3_and_grok_palette_ids() {
        assert_eq!(parse_fabushi_hex_color("#10B981"), Some(0x10B981));
        assert_eq!(parse_fabushi_hex_color("4f46e5"), Some(0x4F46E5));
        assert_eq!(parse_fabushi_hex_color("#f60"), Some(0xFF6600));
        assert_eq!(parse_fabushi_hex_color("#0ab"), Some(0x00AABB));
        assert_eq!(parse_fabushi_hex_color(""), None);
        assert_eq!(parse_fabushi_hex_color("#12345"), None);
        assert_eq!(parse_fabushi_hex_color("unknown"), None);

        for spec in GROK_COLOR_PALETTE {
            assert_eq!(parse_fabushi_hex_color(spec.id), Some(spec.swatch_rgb));
            assert_eq!(
                parse_fabushi_hex_color(&spec.id.to_ascii_uppercase()),
                Some(spec.swatch_rgb)
            );
        }
    }

    #[std::prelude::v1::test]
    fn shanhaijing_avatar_presets_preserve_wire_tokens_and_labels() {
        let expected: [(&str, &str); 10] = [
            ("plush:nexo", "青龙 · 应龙"),
            ("plush:vita", "瑞兽 · 麒麟"),
            ("plush:cloe", "盛世 · 凤凰"),
            ("plush:malu", "青丘 · 九尾狐"),
            ("plush:yoshi", "东望 · 白泽"),
            ("plush:fred", "北冥 · 鲲鹏"),
            ("plush:squircle", "西方 · 白虎"),
            ("plush:nuage", "北方 · 玄武"),
            ("plush:fantome", "瑶池 · 青鸾"),
            ("plush:poulpe", "白玉 · 夫诸"),
        ];
        assert_eq!(OPENBOT_PLUSH_AVATAR_PRESETS, expected);
        for (spec, label) in expected {
            assert_eq!(shanhaijing_preset_label(spec), Some(label));
            let bare = spec.strip_prefix("plush:").expect("plush prefix");
            assert_eq!(shanhaijing_preset_label(bare), Some(label));
        }
        assert_eq!(shanhaijing_preset_label(""), None);
    }

    #[std::prelude::v1::test]
    fn head_cases_avatar_presets_and_spec_parser_cover_all_30_characters() {
        use fabushi_ui_specs::avatar::head_cases::{
            HEAD_CASE_COUNT, HEAD_CASE_CREW_COUNT, HEAD_CASE_SUTRA_COUNT, HeadCaseId,
        };
        assert_eq!(FABUSHI_SUTRA_AVATAR_PRESETS.len(), HEAD_CASE_SUTRA_COUNT);
        assert_eq!(FABUSHI_CREW_AVATAR_PRESETS.len(), HEAD_CASE_CREW_COUNT);
        assert_eq!(FABUSHI_ALL_HEAD_CASE_PRESETS.len(), HEAD_CASE_COUNT);

        for (idx, &(spec, label)) in FABUSHI_ALL_HEAD_CASE_PRESETS.iter().enumerate() {
            let expected_id = HeadCaseId::ALL[idx];
            assert_eq!(spec, expected_id.wire_id());
            assert_eq!(head_case_preset_label(spec), Some(label));
            let parsed = parse_fabushi_avatar_spec(spec, "");
            assert!(!parsed.style_flat);
            assert_eq!(parsed.head_case, Some(expected_id));
        }

        let flat = parse_fabushi_avatar_spec("bloub:fantome", "#3b93f0");
        assert!(flat.style_flat);
        assert_eq!(flat.head_case, None);
        assert_eq!(head_case_preset_label("bloub:fantome"), None);
        assert_eq!(head_case_preset_label("classic"), None);
        assert_eq!(head_case_preset_label(""), None);

        // Legacy plush:* maps cleanly to canonical HeadCase labels too
        assert_eq!(
            head_case_preset_label("plush:nexo"),
            Some("青龙剑客 · AZURE")
        );
        assert_eq!(
            parse_fabushi_avatar_spec("plush:nexo", "").head_case,
            Some(HeadCaseId::Ronin)
        );
    }

    #[std::prelude::v1::test]
    fn prism_avatar_presets_and_spec_parser_cover_all_16_shapes_and_16_colors() {
        use fabushi_ui_specs::avatar::{
            PRISM_COLOR_COUNT, PRISM_SHAPE_COUNT, PrismColorId, PrismShapeId,
        };
        assert_eq!(FABUSHI_PRISM_AVATAR_PRESETS.len(), PRISM_SHAPE_COUNT);
        assert_eq!(PrismShapeId::ALL.len(), PRISM_SHAPE_COUNT);
        assert_eq!(PrismColorId::ALL.len(), PRISM_COLOR_COUNT);

        for (idx, &(spec, label)) in FABUSHI_PRISM_AVATAR_PRESETS.iter().enumerate() {
            let expected = PrismShapeId::ALL[idx];
            assert_eq!(spec, expected.wire_id());
            assert_eq!(prism_preset_label(spec), Some(label));
            let parsed = parse_fabushi_avatar_spec(spec, "prism_rainbow");
            assert!(!parsed.style_flat);
            assert_eq!(parsed.prism_shape, Some(expected));
            assert_eq!(parsed.prism_color, Some(PrismColorId::PrismRainbow));
            assert_eq!(parsed.head_case, None);
        }

        for &col in &PrismColorId::ALL {
            let parsed = parse_fabushi_avatar_spec("prism:bell", col.as_str());
            assert_eq!(parsed.prism_shape, Some(PrismShapeId::Bell));
            assert_eq!(parsed.prism_color, Some(col));
            assert_eq!(parse_fabushi_hex_color(col.as_str()), Some(col.swatch_rgb()));
        }

        assert_eq!(prism_preset_label("bloub:fantome"), None);
        assert_eq!(prism_preset_label("sutra:shakya"), None);
        assert_eq!(prism_preset_label(""), None);
    }

    #[std::prelude::v1::test]
    fn candy_avatar_presets_spec_parser_and_legacy_auto_upgrade_rules() {
        use fabushi_ui_specs::avatar::{
            CANDY_COLOR_COUNT, CandyColorId, PRISM_SHAPE_COUNT, PrismColorId, PrismShapeId,
        };
        assert_eq!(FABUSHI_CANDY_AVATAR_PRESETS.len(), PRISM_SHAPE_COUNT);
        assert_eq!(CandyColorId::ALL.len(), CANDY_COLOR_COUNT);

        for (idx, &(spec, label)) in FABUSHI_CANDY_AVATAR_PRESETS.iter().enumerate() {
            let expected = PrismShapeId::ALL[idx];
            assert_eq!(spec, expected.candy_wire_id());
            assert_eq!(candy_preset_label(spec), Some(label));
            let parsed = parse_fabushi_avatar_spec(spec, "butter_lemon");
            assert!(!parsed.style_flat);
            assert_eq!(parsed.candy_shape, Some(expected));
            assert_eq!(parsed.candy_color, Some(CandyColorId::ButterLemon));
            assert_eq!(parsed.prism_shape, None);
            assert_eq!(parsed.head_case, None);
            assert_eq!(head_case_preset_label(spec), None);
        }

        for &col in &CandyColorId::ALL {
            let parsed = parse_fabushi_avatar_spec("candy:bell", col.as_str());
            assert_eq!(parsed.candy_shape, Some(PrismShapeId::Bell));
            assert_eq!(parsed.candy_color, Some(col));
            assert_eq!(parse_fabushi_hex_color(col.as_str()), Some(col.swatch_rgb()));
        }

        // Seamless live auto-upgrade rules:
        // 1. candy:* -> Candy Vinyl
        assert_eq!(
            resolve_live_fabushi_avatar_style("candy:lantern", "wisteria_lavender", "bot-a"),
            ResolvedFabushiAvatarStyle::Candy(
                PrismShapeId::Lantern,
                CandyColorId::WisteriaLavender
            )
        );
        // 2. prism:* -> Prism 3D
        assert_eq!(
            resolve_live_fabushi_avatar_style("prism:crown", "prism_rainbow", "bot-b"),
            ResolvedFabushiAvatarStyle::Prism(PrismShapeId::Crown, PrismColorId::PrismRainbow)
        );
        // 3. Legacy flat bloub:* -> upgrades seamlessly into Candy Vinyl 3D!
        assert!(matches!(
            resolve_live_fabushi_avatar_style("bloub:fantome", "#3b93f0", "bot-c"),
            ResolvedFabushiAvatarStyle::Candy(_, _)
        ));
        // 4. Legacy sutra:* / headcase:* / plush:* / "" -> upgrades seamlessly into Prism 3D!
        for legacy in ["sutra:shakya", "headcase:astro", "plush:nexo", "", "blob"] {
            assert!(
                matches!(
                    resolve_live_fabushi_avatar_style(legacy, "", "bot-legacy"),
                    ResolvedFabushiAvatarStyle::Prism(_, _)
                ),
                "legacy spec {legacy:?} must auto-upgrade to Prism 3D"
            );
        }
        // 5. Explicit Candy colorway with legacy shape -> Candy Vinyl 3D
        assert!(matches!(
            resolve_live_fabushi_avatar_style("blob", "mint_seafoam", "bot-d"),
            ResolvedFabushiAvatarStyle::Candy(_, CandyColorId::MintSeafoam)
        ));
    }
}

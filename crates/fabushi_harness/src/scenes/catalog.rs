//! Authoritative catalog of curated built-in interactive code scenes bundled with Fabushi.
//!
//! Headlined by *The Pilot* (`RezAIT00/agent-demos/prompts/the-pilot`), a 40-second looping
//! Three.js WebGL2 + WebAudio 5-tier nested mech scale ladder (`10 m -> 200 m -> 4 km ->
//! 80 km -> 1,600 km` standing on a procedural planet), accompanied by three original
//! interactive WebGL2/Three.js code scenes so vertical Douyin-style switching works
//! immediately on first launch — even offline.

use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

use super::builtin_html::{
    CYBER_INK_FLUID_HTML, ORBITAL_PENDULUM_SYMPHONY_HTML, TORUS_CATHEDRAL_HTML,
};

pub const SCENE_SLUG_THE_PILOT: &str = "the-pilot";
pub const SCENE_SLUG_ORBITAL_PENDULUM: &str = "orbital-pendulum-symphony";
pub const SCENE_SLUG_CYBER_INK: &str = "cyber-ink-fluid";
pub const SCENE_SLUG_TORUS_CATHEDRAL: &str = "torus-cathedral";

const THE_PILOT_HTML_GZ: &[u8] = include_bytes!("../../assets/scenes/the_pilot.html.gz");
const THREE_R180_MODULE_GZ: &[u8] =
    include_bytes!("../../assets/scenes/three_0_180_0.module.min.js.gz");
const THE_PILOT_POSTER_JPG: &[u8] = include_bytes!("../../assets/scenes/the_pilot_poster.jpg");

static THE_PILOT_HTML_CACHE: OnceLock<String> = OnceLock::new();
static THREE_R180_MODULE_CACHE: OnceLock<String> = OnceLock::new();

fn gunzip_utf8(gz: &[u8]) -> String {
    let mut decoder = GzDecoder::new(gz);
    let mut out = String::new();
    decoder
        .read_to_string(&mut out)
        .expect("embedded gzipped scene asset must decode to UTF-8");
    out
}

/// Returns the decompressed bundled Three.js r180 ES module (`three.module.min.js`).
pub fn bundled_three_r180_module_js() -> &'static str {
    THREE_R180_MODULE_CACHE.get_or_init(|| gunzip_utf8(THREE_R180_MODULE_GZ))
}

/// Returns the decompressed full *The Pilot* single-file Three.js WebGL2 + WebAudio HTML scene.
pub fn the_pilot_html() -> &'static str {
    THE_PILOT_HTML_CACHE.get_or_init(|| gunzip_utf8(THE_PILOT_HTML_GZ))
}

/// Static seed descriptor for a built-in curated code scene.
#[derive(Debug, Clone)]
pub struct BuiltinCodeSceneSeed {
    pub id: &'static str,
    pub slug: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub description: &'static str,
    pub author_name: &'static str,
    pub author_handle: &'static str,
    pub author_actor_id: &'static str,
    pub author_avatar_color: &'static str,
    pub runtime_kind: &'static str,
    pub aspect_ratio: &'static str,
    pub duration_secs: u32,
    pub tags: &'static [&'static str],
    pub controls_hint: &'static str,
    pub tech_stack: &'static [&'static str],
    pub source_repo_url: Option<&'static str>,
    pub video_url: Option<&'static str>,
    pub cover_image_url: Option<&'static str>,
    pub featured: bool,
    pub pinned_order: i64,
    pub initial_likes: i64,
    pub initial_bookmarks: i64,
    pub initial_views: i64,
}

/// Returns the ordered list of curated built-in interactive code scenes (highest `pinned_order` first).
pub fn builtin_code_scenes() -> &'static [BuiltinCodeSceneSeed] {
    static CATALOG: &[BuiltinCodeSceneSeed] = &[
        BuiltinCodeSceneSeed {
            id: "scene_builtin_the_pilot",
            slug: SCENE_SLUG_THE_PILOT,
            title: "The Pilot · 机甲驾驶员",
            subtitle: "五级嵌套机甲尺度阶梯 · 10 m → 200 m → 4 km → 80 km → 1,600 km 无缝循环代码电影",
            description: "纯代码构建的 40 秒一镜到底 3D 互动短片：镜头从 10 米机甲的火花驾驶舱缓缓拉远，揭示它正驾驶着 200 米机甲、4 公里机甲、80 公里机甲，直至矗立在星球大气层之上、脚踝没入云海的 1,600 公里巨神机甲，最终俯冲回巨神头部找到最初的 10 米驾驶员实现无限循环。遵循弗劳德 √20 物理运动律、瑞利/米氏真实大气散射与代码合成 E 小调管弦配乐；播放后或按 E 键即可 360° 拖拽、滚轮穿越五级尺度、点击机甲坐进驾驶舱、按 G 键挥手观看动作沿五级尺度逐层延迟传递。",
            author_name: "RezAIT00 · Agent Demos",
            author_handle: "@RezAIT00",
            author_actor_id: "builtin:rezait00",
            author_avatar_color: "#FF6B35",
            runtime_kind: "three_js_webgl2",
            aspect_ratio: "4:5",
            duration_secs: 40,
            tags: &[
                "ThePilot",
                "ThreeJS",
                "WebGL2",
                "WebAudio",
                "代码电影",
                "机甲尺度",
            ],
            controls_hint: "拖拽旋转 · 滚轮穿越五级尺度 · 点击机甲坐进驾驶舱 · G 挥手传递 · E 自由探索 · T 重播 · Space 暂停",
            tech_stack: &[
                "Three.js r180",
                "WebGL2 PBR + Volumetric",
                "WebAudio Orchestra",
                "15,000+ Procedural Parts",
            ],
            source_repo_url: Some(
                "https://github.com/RezAIT00/agent-demos/tree/main/prompts/the-pilot",
            ),
            video_url: Some(
                "https://raw.githubusercontent.com/RezAIT00/agent-demos/main/prompts/the-pilot/generations/sonnet-5.6-next-new-checkpoint/the-pilot_share.mp4",
            ),
            cover_image_url: Some("/api/v1/fabushi/scenes/assets/the-pilot/poster.jpg"),
            featured: true,
            pinned_order: 1000,
            initial_likes: 2048,
            initial_bookmarks: 640,
            initial_views: 12800,
        },
        BuiltinCodeSceneSeed {
            id: "scene_builtin_orbital_pendulum",
            slug: SCENE_SLUG_ORBITAL_PENDULUM,
            title: "星轨共振 · Orbital Pendulum Symphony",
            subtitle: "36 枚黄金比例星轨钟摆 · 实时 WebGL2 物理相位波与五声音阶代码交响",
            description: "由纯 Three.js WebGL2 与 WebAudio 合成器构建的宇宙动力学雕塑：36 枚鎏金与星蓝钟摆按精确谐波周期摆动，在行波、驻波、双螺旋与混沌共振之间平滑演化；每次钟摆掠过最低点都会实时激发柔和的五声音阶晶体泛音。可随时拖拽轨道视角、滚轮缩放，或按 G 键注入能量脉冲。",
            author_name: "Fabushi Atelier",
            author_handle: "@fabushi_atelier",
            author_actor_id: "builtin:fabushi_atelier",
            author_avatar_color: "#38BDF8",
            runtime_kind: "three_js_webgl2",
            aspect_ratio: "4:5",
            duration_secs: 60,
            tags: &["Orbital", "ThreeJS", "WebAudio", "物理相位波", "互动雕塑"],
            controls_hint: "拖拽旋转视角 · 滚轮缩放 · 点击或按 G 激发共振脉冲 · Space 暂停",
            tech_stack: &["Three.js r180", "WebGL2", "WebAudio Pentatonic Synth"],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            featured: true,
            pinned_order: 900,
            initial_likes: 864,
            initial_bookmarks: 295,
            initial_views: 5420,
        },
        BuiltinCodeSceneSeed {
            id: "scene_builtin_cyber_ink",
            slug: SCENE_SLUG_CYBER_INK,
            title: "赛博水墨 · Cyber Ink Fluid",
            subtitle: "28,000 实时旋度噪声粒子 · GPU 流体书法星云与交互引力场",
            description: "纯 WebGL2 GLSL 旋度噪声流体粒子场：28,000 颗带色散拖尾的光墨粒子在暗夜画布中如东方水墨与极光交融般流淌。移动指针即可掀起引力漩涡，点击或按 G 键在「青绿山水」「赤金星焰」「霓虹紫雾」三套色域之间无极切换。",
            author_name: "Fabushi Shader Lab",
            author_handle: "@fabushi_shaders",
            author_actor_id: "builtin:fabushi_shaders",
            author_avatar_color: "#A855F7",
            runtime_kind: "raw_webgl2",
            aspect_ratio: "4:5",
            duration_secs: 45,
            tags: &["GLSL", "WebGL2", "流体粒子", "赛博水墨", "Shader"],
            controls_hint: "移动指针搅动流体 · 点击或按 G 切换色域并激发墨浪 · Space 暂停",
            tech_stack: &["Raw WebGL2", "GLSL Curl Noise", "28K Additive Particles"],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            featured: true,
            pinned_order: 850,
            initial_likes: 692,
            initial_bookmarks: 218,
            initial_views: 4180,
        },
        BuiltinCodeSceneSeed {
            id: "scene_builtin_torus_cathedral",
            slug: SCENE_SLUG_TORUS_CATHEDRAL,
            title: "无尽环面 · Infinite Torus Cathedral",
            subtitle: "程序化琉璃环面穹顶隧道 · 实时色散折射与脉冲光环巡航",
            description: "Three.js WebGL2 构建的无尽琉璃光影圣殿：数百道程序化几何拱环与悬浮棱镜沿参数化环面曲线无限延展，镜头伴随呼吸节奏平稳穿梭其中。按 G 键可启动超光速跃迁脉冲，拖拽可自由观察穹顶结构。",
            author_name: "Fabushi Geometry",
            author_handle: "@fabushi_geo",
            author_actor_id: "builtin:fabushi_geo",
            author_avatar_color: "#10B981",
            runtime_kind: "three_js_webgl2",
            aspect_ratio: "4:5",
            duration_secs: 50,
            tags: &["ThreeJS", "光影圣殿", "程序化建筑", "无限循环"],
            controls_hint: "拖拽环视穹顶 · 滚轮调节视场 · 按 G 触发跃迁脉冲 · Space 暂停",
            tech_stack: &["Three.js r180", "Instanced Geometry", "Procedural Lighting"],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            featured: true,
            pinned_order: 800,
            initial_likes: 531,
            initial_bookmarks: 174,
            initial_views: 3290,
        },
    ];
    CATALOG
}

/// Looks up a curated built-in scene metadata entry by slug or ID.
pub fn builtin_scene_by_slug(slug_or_id: &str) -> Option<&'static BuiltinCodeSceneSeed> {
    let key = slug_or_id.trim();
    builtin_code_scenes()
        .iter()
        .find(|s| s.slug.eq_ignore_ascii_case(key) || s.id.eq_ignore_ascii_case(key))
}

/// Returns the raw HTML bundle for a built-in curated scene by slug or ID.
pub fn builtin_scene_html_by_slug(slug_or_id: &str) -> Option<&'static str> {
    let seed = builtin_scene_by_slug(slug_or_id)?;
    match seed.slug {
        SCENE_SLUG_THE_PILOT => Some(the_pilot_html()),
        SCENE_SLUG_ORBITAL_PENDULUM => Some(ORBITAL_PENDULUM_SYMPHONY_HTML),
        SCENE_SLUG_CYBER_INK => Some(CYBER_INK_FLUID_HTML),
        SCENE_SLUG_TORUS_CATHEDRAL => Some(TORUS_CATHEDRAL_HTML),
        _ => None,
    }
}

/// Returns embedded poster JPEG bytes and MIME type for a built-in scene, when bundled.
pub fn builtin_scene_poster_by_slug(slug_or_id: &str) -> Option<(&'static [u8], &'static str)> {
    let seed = builtin_scene_by_slug(slug_or_id)?;
    match seed.slug {
        SCENE_SLUG_THE_PILOT => Some((THE_PILOT_POSTER_JPG, "image/jpeg")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pilot_is_pinned_first_and_decodes_cleanly() {
        let catalog = builtin_code_scenes();
        assert!(catalog.len() >= 4);
        assert_eq!(catalog[0].slug, SCENE_SLUG_THE_PILOT);
        assert!(catalog[0].video_url.is_some());
        assert!(catalog[0].source_repo_url.is_some());

        let pilot_html = builtin_scene_html_by_slug(SCENE_SLUG_THE_PILOT).expect("pilot html");
        assert!(pilot_html.len() > 300_000);
        assert!(pilot_html.contains("import * as THREE from 'three'"));
        assert!(pilot_html.contains("startLive"));

        let three_js = bundled_three_r180_module_js();
        assert!(three_js.len() > 250_000);
        assert!(three_js.contains("WebGLRenderer"));

        let (poster, mime) =
            builtin_scene_poster_by_slug(SCENE_SLUG_THE_PILOT).expect("pilot poster");
        assert_eq!(mime, "image/jpeg");
        assert!(poster.len() > 20_000);
        assert_eq!(&poster[..2], &[0xFF, 0xD8]);
    }
}

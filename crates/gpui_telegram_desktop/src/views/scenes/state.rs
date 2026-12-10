//! State machine, Douyin swipe controller, and publish/comment drafts for `ScenesWorkspace`.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use fabushi_harness::scenes::{
    BuiltinCodeSceneSeed, SCENE_SLUG_THE_PILOT, SceneInteractionMode, builtin_code_scenes,
};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeScenePlaybackMode,
    CodeSceneRuntimeKind, CreateCodeSceneRequest, DEFAULT_SCENE_ASPECT_RATIO,
    SceneEngagementResponse,
};

/// Minimum interval between consecutive wheel-driven Douyin vertical scene switches so
/// high-precision trackpad inertia switches cleanly by 1 scene per swipe.
pub const DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS: u64 = 320;

/// Active text input inside `ScenesWorkspace` (for IME / keyboard capture).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SceneInputField {
    #[default]
    None,
    CommentDraft,
    PublishTitle,
    PublishSubtitle,
    PublishDescription,
    PublishTags,
    PublishHtml,
    PublishVideoUrl,
    PublishRepoUrl,
}

/// Interactive draft for the in-app `+ 上架场景` (Publish Code Scene) modal.
#[derive(Debug, Clone, Default)]
pub struct PublishSceneDraft {
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub tags_csv: String,
    pub controls_hint: String,
    pub html_bundle: String,
    pub video_url: String,
    pub source_repo_url: String,
    pub runtime_kind: CodeSceneRuntimeKind,
    pub visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    pub submitting: bool,
    pub error_message: Option<String>,
}

impl PublishSceneDraft {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Populates a working Three.js WebGL2 starter scene template so creators can test-publish
    /// or customize a live 3D code scene in one click.
    pub fn load_starter_template(&mut self) {
        if self.title.trim().is_empty() {
            self.title = "Luminous Crystal Orbit".to_string();
        }
        if self.subtitle.trim().is_empty() {
            self.subtitle = "Interactive Three.js WebGL2 crystal polyhedron".to_string();
        }
        if self.description.trim().is_empty() {
            self.description =
                "A self-contained interactive Three.js WebGL2 code scene published directly from Fabushi.".to_string();
        }
        if self.tags_csv.trim().is_empty() {
            self.tags_csv = "ThreeJS, WebGL2, CodeScene, Interactive".to_string();
        }
        if self.controls_hint.trim().is_empty() {
            self.controls_hint = "拖拽旋转 · 点击脉冲 · Space 暂停".to_string();
        }
        self.runtime_kind = CodeSceneRuntimeKind::ThreeJsWebgl2;
        self.html_bundle = STARTER_THREE_SCENE_TEMPLATE.to_string();
        self.error_message = None;
    }

    /// Validates draft fields and constructs a [`CreateCodeSceneRequest`].
    pub fn build_request(&self) -> Result<CreateCodeSceneRequest, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("请输入场景标题 / Please enter a scene title".to_string());
        }
        let html_bundle = self.html_bundle.trim();
        if html_bundle.is_empty() {
            return Err(
                "请粘贴 HTML/JS 代码场景源码（或点击「填入模板」） / Please provide HTML scene code"
                    .to_string(),
            );
        }
        let tags: Vec<String> = self
            .tags_csv
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('#').to_string())
            .filter(|s| !s.is_empty())
            .take(8)
            .collect();
        let video_url = {
            let v = self.video_url.trim();
            (!v.is_empty()).then(|| v.to_string())
        };
        let source_repo_url = {
            let r = self.source_repo_url.trim();
            (!r.is_empty()).then(|| r.to_string())
        };
        let tech_stack = vec![self.runtime_kind.badge_label().to_string()];

        Ok(CreateCodeSceneRequest {
            title: title.to_string(),
            subtitle: self.subtitle.trim().to_string(),
            description: self.description.trim().to_string(),
            slug: None,
            runtime_kind: self.runtime_kind,
            aspect_ratio: DEFAULT_SCENE_ASPECT_RATIO.to_string(),
            duration_secs: 45,
            tags,
            controls_hint: self.controls_hint.trim().to_string(),
            tech_stack,
            html_bundle: html_bundle.to_string(),
            video_url,
            cover_image_url: None,
            source_repo_url,
            visibility: self.visibility,
        })
    }
}

/// Starter Three.js interactive scene template offered in the Publish modal.
pub const STARTER_THREE_SCENE_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Luminous Crystal Orbit</title>
<style>html,body{margin:0;padding:0;width:100%;height:100%;background:#050712;overflow:hidden}canvas{width:100%;height:100%;display:block}</style>
<script type="importmap">{"imports":{"three":"/vendor/three@0.180.0/three.module.js"}}</script>
</head>
<body>
<canvas id="c"></canvas>
<script type="module">
import * as THREE from 'three';
const c=document.getElementById('c'),r=new THREE.WebGLRenderer({canvas:c,antialias:true});
r.setPixelRatio(Math.min(devicePixelRatio||1,2));
const s=new THREE.Scene(),cam=new THREE.PerspectiveCamera(45,4/5,0.1,100);
cam.position.z=6;
const fit=()=>{r.setSize(innerWidth,innerHeight,false);cam.aspect=innerWidth/Math.max(1,innerHeight);cam.updateProjectionMatrix();};
fit();addEventListener('resize',fit);
s.add(new THREE.AmbientLight(0x4b5e99,1.2));
const l1=new THREE.PointLight(0x38bdf8,60,30);l1.position.set(4,4,4);s.add(l1);
const l2=new THREE.PointLight(0xf97316,50,30);l2.position.set(-4,-3,3);s.add(l2);
const mesh=new THREE.Mesh(new THREE.IcosahedronGeometry(1.5,1),new THREE.MeshStandardMaterial({color:0x60a5fa,emissive:0x1d4ed8,emissiveIntensity:0.35,metalness:0.85,roughness:0.15,flatShading:true}));
const ring=new THREE.Mesh(new THREE.TorusGeometry(2.35,0.06,16,72),new THREE.MeshStandardMaterial({color:0xfbbf24,emissive:0xd97706,emissiveIntensity:0.5,metalness:0.9,roughness:0.2}));
s.add(mesh,ring);
let paused=false,pulse=0,t=0;
addEventListener('keydown',e=>{if(e.code==='Space'){e.preventDefault();paused=!paused;}else if(e.key.toLowerCase()==='g')pulse=1;});
c.addEventListener('pointerdown',()=>{pulse=1;});
function loop(){requestAnimationFrame(loop);if(!paused)t+=0.014;pulse=Math.max(0,pulse-0.02);mesh.rotation.set(t*0.7,t*1.1,0);ring.rotation.set(t*0.5,t*0.3,t*0.8);mesh.scale.setScalar(1+pulse*0.28);r.render(s,cam);}
document.body.classList.add('ready');loop();
</script>
</body>
</html>"#;

/// Converts a Layer-1 built-in seed into a live [`CodeSceneDto`] so the Douyin feed is
/// populated instantly offline and in Guest mode.
pub fn seed_to_code_scene_dto(seed: &BuiltinCodeSceneSeed, idx: usize) -> CodeSceneDto {
    let base_ts: i64 = 1_765_000_000_000 - (idx as i64) * 60_000;
    CodeSceneDto {
        id: seed.id.to_string(),
        slug: seed.slug.to_string(),
        title: seed.title.to_string(),
        subtitle: seed.subtitle.to_string(),
        description: seed.description.to_string(),
        author_name: seed.author_name.to_string(),
        author_handle: seed.author_handle.to_string(),
        author_actor_id: seed.author_actor_id.to_string(),
        author_avatar_color: Some(seed.author_avatar_color.to_string()),
        runtime_kind: CodeSceneRuntimeKind::parse_str(seed.runtime_kind).unwrap_or_default(),
        aspect_ratio: seed.aspect_ratio.to_string(),
        duration_secs: seed.duration_secs,
        tags: seed.tags.iter().map(|s| (*s).to_string()).collect(),
        controls_hint: seed.controls_hint.to_string(),
        tech_stack: seed.tech_stack.iter().map(|s| (*s).to_string()).collect(),
        source_repo_url: seed.source_repo_url.map(str::to_string),
        video_url: seed.video_url.map(str::to_string),
        cover_image_url: seed.cover_image_url.map(str::to_string),
        bundle_url: Some(format!("/api/v1/fabushi/scenes/{}/bundle", seed.id)),
        is_builtin: true,
        featured: seed.featured,
        pinned_order: seed.pinned_order,
        likes_count: seed.initial_likes,
        bookmarks_count: seed.initial_bookmarks,
        views_count: seed.initial_views,
        comments_count: 0,
        liked_by_me: false,
        bookmarked_by_me: false,
        created_at_ms: base_ts,
        updated_at_ms: base_ts,
        visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility::Public,
        moderation_status: None,
        moderation_summary: None,
    }
}

/// Returns the initial built-in scene feed with *The Pilot* at index 0.
pub fn builtin_seed_dtos() -> Vec<CodeSceneDto> {
    builtin_code_scenes()
        .iter()
        .enumerate()
        .map(|(i, s)| seed_to_code_scene_dto(s, i))
        .collect()
}

/// Full reactive state for the Douyin-style Code Scenes workspace.
#[derive(Debug, Clone)]
pub struct ScenesWorkspaceState {
    pub active_tab: CodeSceneFeedTab,
    pub all_scenes: Vec<CodeSceneDto>,
    pub active_index: usize,
    pub playback_mode: CodeScenePlaybackMode,
    pub interaction_mode: SceneInteractionMode,
    pub is_paused: bool,
    pub scene_ready: bool,
    pub feed_loading: bool,
    pub info_panel_visible: bool,
    pub comments_drawer_open: bool,
    pub comments: Vec<CodeSceneCommentDto>,
    pub comments_loading: bool,
    pub comment_draft: String,
    pub publish_modal_open: bool,
    pub publish_draft: PublishSceneDraft,
    pub active_input: SceneInputField,
    pub status_toast: Option<String>,
    pub last_swipe_dir: i8,
    pub transition_nonce: u64,
    pub last_wheel_switch_at: Option<Instant>,
    /// Tracks scene IDs whose dynamic HTML bundles have already been registered into the loopback server.
    pub hydrated_bundle_ids: HashSet<String>,
    /// Tracks scene IDs for which a view has already been recorded this session.
    pub recorded_view_ids: HashSet<String>,
}

impl Default for ScenesWorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScenesWorkspaceState {
    pub fn new() -> Self {
        Self {
            active_tab: CodeSceneFeedTab::ForYou,
            all_scenes: builtin_seed_dtos(),
            active_index: 0,
            playback_mode: CodeScenePlaybackMode::CodeScene,
            interaction_mode: SceneInteractionMode::Browse,
            is_paused: false,
            scene_ready: false,
            feed_loading: false,
            info_panel_visible: true,
            comments_drawer_open: false,
            comments: Vec::new(),
            comments_loading: false,
            comment_draft: String::new(),
            publish_modal_open: false,
            publish_draft: PublishSceneDraft::default(),
            active_input: SceneInputField::None,
            status_toast: None,
            last_swipe_dir: 0,
            transition_nonce: 0,
            last_wheel_switch_at: None,
            hydrated_bundle_ids: HashSet::new(),
            recorded_view_ids: HashSet::new(),
        }
    }

    /// Returns the filtered scenes list for the currently active feed tab.
    pub fn visible_scenes(&self) -> Vec<&CodeSceneDto> {
        let mut items: Vec<&CodeSceneDto> = match self.active_tab {
            CodeSceneFeedTab::ForYou => self.all_scenes.iter().collect(),
            CodeSceneFeedTab::Featured => self.all_scenes.iter().filter(|s| s.featured).collect(),
            CodeSceneFeedTab::Latest => {
                let mut v: Vec<&CodeSceneDto> = self.all_scenes.iter().collect();
                v.sort_by(|a, b| {
                    b.created_at_ms
                        .cmp(&a.created_at_ms)
                        .then_with(|| b.pinned_order.cmp(&a.pinned_order))
                });
                return v;
            }
            CodeSceneFeedTab::Saved => self
                .all_scenes
                .iter()
                .filter(|s| s.bookmarked_by_me)
                .collect(),
        };
        items.sort_by(|a, b| {
            b.pinned_order
                .cmp(&a.pinned_order)
                .then_with(|| b.featured.cmp(&a.featured))
                .then_with(|| b.likes_count.cmp(&a.likes_count))
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        });
        items
    }

    /// Returns the currently active scene in the filtered feed.
    pub fn active_scene(&self) -> Option<&CodeSceneDto> {
        let vis = self.visible_scenes();
        if vis.is_empty() {
            return None;
        }
        let idx = self.active_index.min(vis.len() - 1);
        vis.get(idx).copied()
    }

    pub fn visible_count(&self) -> usize {
        self.visible_scenes().len()
    }

    pub fn clamp_active_index(&mut self) {
        let count = self.visible_count();
        if count == 0 {
            self.active_index = 0;
        } else if self.active_index >= count {
            self.active_index = count - 1;
        }
    }

    /// Switches to the next scene down in the Douyin vertical stack (wraps smoothly at bottom).
    pub fn step_next(&mut self) -> bool {
        let count = self.visible_count();
        if count <= 1 {
            return false;
        }
        let next = (self.active_index + 1) % count;
        self.select_index_with_dir(next, 1)
    }

    /// Switches to the previous scene up in the Douyin vertical stack (wraps smoothly at top).
    pub fn step_prev(&mut self) -> bool {
        let count = self.visible_count();
        if count <= 1 {
            return false;
        }
        let prev = if self.active_index == 0 {
            count - 1
        } else {
            self.active_index - 1
        };
        self.select_index_with_dir(prev, -1)
    }

    /// Debounced vertical wheel gesture handler (`delta_y > 0` => next scene down).
    pub fn handle_wheel_step(&mut self, delta_y: f32) -> bool {
        if delta_y.abs() < 12.0 {
            return false;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_wheel_switch_at {
            if now.duration_since(prev) < Duration::from_millis(DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS) {
                return false;
            }
        }
        let switched = if delta_y > 0.0 {
            self.step_next()
        } else {
            self.step_prev()
        };
        if switched {
            self.last_wheel_switch_at = Some(now);
        }
        switched
    }

    pub fn select_index_with_dir(&mut self, index: usize, dir: i8) -> bool {
        let count = self.visible_count();
        if count == 0 {
            return false;
        }
        let clamped = index.min(count - 1);
        if clamped == self.active_index && self.transition_nonce > 0 {
            return false;
        }
        self.active_index = clamped;
        self.last_swipe_dir = dir;
        self.transition_nonce = self.transition_nonce.wrapping_add(1);
        self.playback_mode = CodeScenePlaybackMode::CodeScene;
        self.interaction_mode = SceneInteractionMode::Browse;
        self.is_paused = false;
        self.scene_ready = false;
        self.comments.clear();
        true
    }

    pub fn set_tab(&mut self, tab: CodeSceneFeedTab) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.active_index = 0;
        self.playback_mode = CodeScenePlaybackMode::CodeScene;
        self.interaction_mode = SceneInteractionMode::Browse;
        self.is_paused = false;
        self.scene_ready = false;
        self.transition_nonce = self.transition_nonce.wrapping_add(1);
        self.clamp_active_index();
    }

    /// Merges server-provided scenes into local state via upsert while preserving the active
    /// scene slug, previously fetched scenes from other tabs, and built-in fallbacks.
    pub fn merge_server_scenes(&mut self, server_scenes: Vec<CodeSceneDto>) {
        let prev_slug = self.active_scene().map(|s| s.slug.clone());
        for incoming in server_scenes {
            if let Some(existing) = self
                .all_scenes
                .iter_mut()
                .find(|s| s.id == incoming.id || s.slug.eq_ignore_ascii_case(&incoming.slug))
            {
                *existing = incoming;
            } else {
                self.all_scenes.push(incoming);
            }
        }
        // Guarantee built-in scenes (starting with The Pilot) are always present.
        for seed_dto in builtin_seed_dtos() {
            if !self
                .all_scenes
                .iter()
                .any(|s| s.slug.eq_ignore_ascii_case(&seed_dto.slug) || s.id == seed_dto.id)
            {
                self.all_scenes.push(seed_dto);
            }
        }
        self.feed_loading = false;
        if let Some(slug) = prev_slug {
            let vis = self.visible_scenes();
            if let Some(pos) = vis.iter().position(|s| s.slug == slug) {
                self.active_index = pos;
                return;
            }
        }
        self.clamp_active_index();
    }

    /// Inserts or updates a freshly published scene and selects it immediately in the feed.
    pub fn upsert_and_focus_scene(&mut self, scene: CodeSceneDto) {
        let target_slug = scene.slug.clone();
        if let Some(existing) = self
            .all_scenes
            .iter_mut()
            .find(|s| s.id == scene.id || s.slug == scene.slug)
        {
            *existing = scene;
        } else {
            self.all_scenes.insert(0, scene);
        }
        self.active_tab = CodeSceneFeedTab::Latest;
        let vis = self.visible_scenes();
        if let Some(pos) = vis.iter().position(|s| s.slug == target_slug) {
            self.select_index_with_dir(pos, 1);
        } else {
            self.select_index_with_dir(0, 1);
        }
    }

    /// Applies authoritative engagement counters from server.
    pub fn apply_engagement(&mut self, eng: &SceneEngagementResponse) {
        if let Some(scene) = self.all_scenes.iter_mut().find(|s| s.id == eng.scene_id) {
            scene.liked_by_me = eng.liked_by_me;
            scene.bookmarked_by_me = eng.bookmarked_by_me;
            scene.likes_count = eng.likes_count;
            scene.bookmarks_count = eng.bookmarks_count;
            scene.views_count = eng.views_count;
        }
    }

    /// Optimistic / Guest-mode local toggle for like on the active scene.
    pub fn toggle_active_like_local(&mut self) -> Option<String> {
        let scene_id = self.active_scene()?.id.clone();
        if let Some(scene) = self.all_scenes.iter_mut().find(|s| s.id == scene_id) {
            if scene.liked_by_me {
                scene.liked_by_me = false;
                scene.likes_count = (scene.likes_count - 1).max(0);
            } else {
                scene.liked_by_me = true;
                scene.likes_count += 1;
            }
        }
        Some(scene_id)
    }

    /// Optimistic / Guest-mode local toggle for bookmark on the active scene.
    pub fn toggle_active_bookmark_local(&mut self) -> Option<String> {
        let scene_id = self.active_scene()?.id.clone();
        if let Some(scene) = self.all_scenes.iter_mut().find(|s| s.id == scene_id) {
            if scene.bookmarked_by_me {
                scene.bookmarked_by_me = false;
                scene.bookmarks_count = (scene.bookmarks_count - 1).max(0);
            } else {
                scene.bookmarked_by_me = true;
                scene.bookmarks_count += 1;
            }
        }
        Some(scene_id)
    }

    /// Returns `true` when the active scene is the featured *The Pilot* showcase.
    pub fn is_active_the_pilot(&self) -> bool {
        self.active_scene()
            .is_some_and(|s| s.slug == SCENE_SLUG_THE_PILOT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_lands_on_the_pilot_and_swipes_vertically() {
        let mut st = ScenesWorkspaceState::new();
        assert!(st.visible_count() >= 4);
        assert!(st.is_active_the_pilot());
        assert_eq!(st.active_scene().unwrap().slug, SCENE_SLUG_THE_PILOT);

        assert!(st.step_next());
        assert_eq!(st.active_index, 1);
        assert_eq!(st.last_swipe_dir, 1);
        assert!(!st.is_active_the_pilot());

        assert!(st.step_prev());
        assert_eq!(st.active_index, 0);
        assert_eq!(st.last_swipe_dir, -1);
        assert!(st.is_active_the_pilot());

        // Wrapping up from index 0 lands on last scene
        assert!(st.step_prev());
        assert_eq!(st.active_index, st.visible_count() - 1);
    }

    #[test]
    fn local_like_bookmark_and_saved_tab_work_in_guest_mode() {
        let mut st = ScenesWorkspaceState::new();
        let before_likes = st.active_scene().unwrap().likes_count;
        st.toggle_active_like_local();
        assert_eq!(st.active_scene().unwrap().likes_count, before_likes + 1);
        assert!(st.active_scene().unwrap().liked_by_me);

        st.toggle_active_bookmark_local();
        st.set_tab(CodeSceneFeedTab::Saved);
        assert_eq!(st.visible_count(), 1);
        assert_eq!(st.active_scene().unwrap().slug, SCENE_SLUG_THE_PILOT);
    }

    #[test]
    fn publish_draft_starter_template_builds_valid_request() {
        let mut draft = PublishSceneDraft::default();
        assert!(draft.build_request().is_err());
        draft.load_starter_template();
        let req = draft.build_request().expect("valid request");
        assert_eq!(req.title, "Luminous Crystal Orbit");
        assert!(req.html_bundle.contains("THREE.WebGLRenderer"));
    }
}

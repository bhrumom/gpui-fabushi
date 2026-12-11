//! Progressive tool catalog specification and strict argument validator for
//! `fabushi_scene_publish`, enabling Bots to author and publish real interactive HTML/JS/Canvas/
//! WebGL/Three.js Code Scenes into Moments ("动态 · 代码场景").
//!
//! Security & trust-boundary invariants (`AGENTS.md` §4):
//! - Parameter names strictly avoid TIR `PATH_KEYS` (`path`, `file_path`, `target`, `source`,
//!   `cwd`, `workdir`, `working_dir`, `output_path`, `audio_path`, `image_path`, `destination`).
//! - Author / Bot identity is NEVER accepted from untrusted LLM arguments; the host runtime
//!   always injects the verified calling Bot's identity (`author_kind = "bot"`, `author_bot_id`,
//!   avatar metadata) and strips untrusted trust claims via [`sanitize_tool_arguments`].
//! - `html_bundle` and optional URLs (`video_url`, `cover_image_url`, `source_repo_url`) are
//!   validated fail-closed before crossing into the server publish API.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::security::approval::sanitize_tool_arguments;
use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

use super::{validate_scene_html_bundle, validate_scene_resource_url};

/// Canonical tool name for publishing an interactive Code Scene.
pub const SCENE_TOOL_NAME_PUBLISH: &str = "fabushi_scene_publish";

/// Canonical list of all Code Scene Bot tool names.
pub const SCENE_TOOL_NAMES: &[&str] = &[SCENE_TOOL_NAME_PUBLISH];

/// Progressive exposure scene under which Code Scene creator tools activate.
pub const SCENE_TOOL_SCENE_NAME: &str = "creations";

/// Maximum title length (Unicode scalar values) accepted by `fabushi_scene_publish`.
pub const MAX_SCENE_TOOL_TITLE_CHARS: usize = 96;
/// Maximum subtitle length.
pub const MAX_SCENE_TOOL_SUBTITLE_CHARS: usize = 160;
/// Maximum description length.
pub const MAX_SCENE_TOOL_DESCRIPTION_CHARS: usize = 2_000;
/// Maximum controls hint length.
pub const MAX_SCENE_TOOL_CONTROLS_HINT_CHARS: usize = 240;
/// Maximum tags per published scene.
pub const MAX_SCENE_TOOL_TAGS: usize = 8;
/// Maximum characters per tag.
pub const MAX_SCENE_TOOL_TAG_CHARS: usize = 32;
/// Maximum tech stack badges per scene.
pub const MAX_SCENE_TOOL_TECH_STACK: usize = 8;
/// Maximum loop duration in seconds.
pub const MAX_SCENE_TOOL_DURATION_SECS: u32 = 3_600;

/// Returns `true` if `name` is one of the built-in `fabushi_scene_*` tools.
pub fn is_scene_tool(name: &str) -> bool {
    SCENE_TOOL_NAMES.contains(&name.trim())
}

/// Canonical schema & progressive tier descriptor shared between `FabushiToolCatalog`
/// and Layer 2 (`gpui_telegram_agent`).
#[derive(Debug, Clone)]
pub struct SceneToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tier: ToolExposureTier,
    pub tags: Vec<String>,
}

/// Validated typed arguments parsed from an untrusted LLM `fabushi_scene_publish` tool call.
///
/// Deliberately contains zero author/owner/bot identity fields; the host runtime must attach
/// the verified caller Bot identity when constructing the server `CreateCodeSceneRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenePublishArgs {
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub html_bundle: String,
    pub runtime_kind: String,
    pub aspect_ratio: String,
    pub duration_secs: u32,
    pub tags: Vec<String>,
    pub controls_hint: String,
    pub tech_stack: Vec<String>,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
    pub source_repo_url: Option<String>,
    pub visibility: String,
}

/// Unified parsed invocation enum for `fabushi_scene_*` tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParsedSceneToolCall {
    Publish(ScenePublishArgs),
}

fn owned_tags(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Returns canonical `fabushi_scene_*` tool specifications.
pub fn scene_tool_specs() -> Vec<SceneToolSpec> {
    vec![SceneToolSpec {
        name: SCENE_TOOL_NAME_PUBLISH,
        short_summary: "Publish an interactive HTML/Canvas/WebGL/Three.js Code Scene (\"代码场景\") to Moments",
        description: "Publish a self-contained interactive HTML/CSS/JS/Canvas2D/WebGL2/Three.js code scene to Fabushi Moments (\"动态 · 代码场景\") and the immersive swipe feed, attributed automatically to your host-verified Bot identity. Offline Three.js r180 (`three.module.js` + `three.core.min.js`) is bundled locally via `/vendor/three@0.180.0/three.module.js` or standard `three@0.180.0` CDN importmaps.",
        parameters_schema: json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Concise title of the interactive code scene (1-96 chars)"
                },
                "html_bundle": {
                    "type": "string",
                    "description": "Complete self-contained single-file HTML/JS/CSS scene markup (up to 2 MiB; must not reference file:// or fabushi-app://)"
                },
                "subtitle": {
                    "type": "string",
                    "description": "Optional one-line hook describing what makes the scene interesting (up to 160 chars)"
                },
                "description": {
                    "type": "string",
                    "description": "Optional explanation of the visual design, algorithm, or interaction notes (up to 2000 chars)"
                },
                "runtime_kind": {
                    "type": "string",
                    "enum": ["three_js_webgl2", "raw_webgl2", "canvas_2d", "interactive_html"],
                    "default": "three_js_webgl2",
                    "description": "Rendering engine used by html_bundle"
                },
                "aspect_ratio": {
                    "type": "string",
                    "enum": ["4:5", "9:16", "1:1", "16:9"],
                    "default": "4:5",
                    "description": "Preferred viewport aspect ratio"
                },
                "duration_secs": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_SCENE_TOOL_DURATION_SECS,
                    "default": 45,
                    "description": "Optional nominal loop duration in seconds (0 for open-ended interactive scenes)"
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_SCENE_TOOL_TAGS,
                    "description": "Topic/technique tags (max 8, e.g. [\"ThreeJS\", \"WebGL2\", \"Shader\"])"
                },
                "controls_hint": {
                    "type": "string",
                    "description": "Short user-facing interaction guide (up to 240 chars)"
                },
                "tech_stack": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_SCENE_TOOL_TECH_STACK,
                    "description": "Short technology badges (max 8)"
                },
                "video_url": {
                    "type": "string",
                    "description": "Optional public HTTPS MP4 showcase video URL"
                },
                "cover_image_url": {
                    "type": "string",
                    "description": "Optional public HTTPS or /api/v1/media/* poster image URL"
                },
                "source_repo_url": {
                    "type": "string",
                    "description": "Optional public HTTPS source repository URL"
                },
                "visibility": {
                    "type": "string",
                    "enum": ["public", "private"],
                    "default": "public",
                    "description": "Publish visibility (`public` undergoes official AI review; `private` is visible only to owner)"
                }
            },
            "required": ["title", "html_bundle"]
        }),
        read_only: false,
        concurrency_safe: false,
        tier: ToolExposureTier::DirectScene {
            scene: SCENE_TOOL_SCENE_NAME.to_string(),
        },
        tags: owned_tags(&[
            "scenes",
            "code_scene",
            "moments",
            "creations",
            "webgl",
            "threejs",
            "canvas",
            "3d",
            "interactive",
            "代码场景",
            "动态",
            "视界",
            "发布场景",
        ]),
    }]
}

/// Registers `fabushi_scene_publish` into [`FabushiToolCatalog`] under scene `"creations"`.
pub fn register_scene_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in scene_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: spec.tier,
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}

/// Normalizes a runtime kind string into one of the 4 canonical wire identifiers.
pub fn normalize_scene_runtime_kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "three_js_webgl2" | "threejs" | "three.js" | "three" => Some("three_js_webgl2"),
        "raw_webgl2" | "webgl2" | "webgl" | "shader" => Some("raw_webgl2"),
        "canvas_2d" | "canvas2d" | "canvas" => Some("canvas_2d"),
        "interactive_html" | "html" | "web" | "svg" => Some("interactive_html"),
        _ => None,
    }
}

/// Parses and validates arguments for `fabushi_scene_publish` after stripping untrusted trust claims.
pub fn parse_scene_publish_args(raw_args: &Value) -> Result<ScenePublishArgs, String> {
    let args = sanitize_tool_arguments(raw_args).value;

    let title = require_bounded_str(&args, "title", MAX_SCENE_TOOL_TITLE_CHARS)?;
    let raw_html = args
        .get("html_bundle")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required `html_bundle` HTML scene markup".to_string())?;
    let html_bundle = validate_scene_html_bundle(raw_html)?;

    let subtitle = opt_bounded_str(&args, "subtitle", MAX_SCENE_TOOL_SUBTITLE_CHARS)?
        .unwrap_or_default();
    let description = opt_bounded_str(&args, "description", MAX_SCENE_TOOL_DESCRIPTION_CHARS)?
        .unwrap_or_default();
    let controls_hint =
        opt_bounded_str(&args, "controls_hint", MAX_SCENE_TOOL_CONTROLS_HINT_CHARS)?
            .unwrap_or_default();

    let runtime_kind = match opt_raw_str(&args, "runtime_kind") {
        Some(raw) => normalize_scene_runtime_kind(&raw)
            .ok_or_else(|| format!("Unsupported `runtime_kind`: `{raw}`"))?
            .to_string(),
        None => "three_js_webgl2".to_string(),
    };

    let aspect_ratio = match opt_raw_str(&args, "aspect_ratio").as_deref() {
        Some("9:16") => "9:16".to_string(),
        Some("1:1") => "1:1".to_string(),
        Some("16:9") => "16:9".to_string(),
        Some("4:5") | None => "4:5".to_string(),
        Some(other) => {
            return Err(format!(
                "Unsupported `aspect_ratio`: `{other}` (expected 4:5, 9:16, 1:1, or 16:9)"
            ));
        }
    };

    let duration_secs = args
        .get("duration_secs")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).min(MAX_SCENE_TOOL_DURATION_SECS))
        .unwrap_or(45);

    let tags = parse_string_list(&args, "tags", MAX_SCENE_TOOL_TAGS, MAX_SCENE_TOOL_TAG_CHARS, true);
    let tech_stack = parse_string_list(&args, "tech_stack", MAX_SCENE_TOOL_TECH_STACK, 48, false);

    let video_url = match opt_raw_str(&args, "video_url") {
        Some(u) => Some(validate_scene_resource_url(&u, "video_url")?),
        None => None,
    };
    let cover_image_url = match opt_raw_str(&args, "cover_image_url") {
        Some(u) => Some(validate_scene_resource_url(&u, "cover_image_url")?),
        None => None,
    };
    let source_repo_url = match opt_raw_str(&args, "source_repo_url") {
        Some(u) => Some(validate_scene_resource_url(&u, "source_repo_url")?),
        None => None,
    };

    let visibility = match opt_raw_str(&args, "visibility")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("public") => "public".to_string(),
        Some("private") => "private".to_string(),
        Some(other) => {
            return Err(format!(
                "Invalid `visibility`: `{other}` (expected `public` or `private`)"
            ));
        }
    };

    Ok(ScenePublishArgs {
        title,
        subtitle,
        description,
        html_bundle,
        runtime_kind,
        aspect_ratio,
        duration_secs,
        tags,
        controls_hint,
        tech_stack,
        video_url,
        cover_image_url,
        source_repo_url,
        visibility,
    })
}

/// Dispatches argument validation for `fabushi_scene_*` tools.
pub fn parse_scene_tool_call(
    tool_name: &str,
    raw_args: &Value,
) -> Result<ParsedSceneToolCall, String> {
    match tool_name.trim() {
        SCENE_TOOL_NAME_PUBLISH => Ok(ParsedSceneToolCall::Publish(parse_scene_publish_args(
            raw_args,
        )?)),
        other => Err(format!("Unknown Fabushi scene tool `{other}`")),
    }
}

fn require_bounded_str(args: &Value, key: &str, max_chars: usize) -> Result<String, String> {
    let val = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required non-empty `{key}` parameter"))?;
    if val.chars().count() > max_chars {
        return Err(format!("`{key}` exceeds maximum {max_chars} characters"));
    }
    Ok(val.to_string())
}

fn opt_raw_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn opt_bounded_str(args: &Value, key: &str, max_chars: usize) -> Result<Option<String>, String> {
    let Some(val) = opt_raw_str(args, key) else {
        return Ok(None);
    };
    if val.chars().count() > max_chars {
        return Err(format!("`{key}` exceeds maximum {max_chars} characters"));
    }
    Ok(Some(val))
}

fn parse_string_list(
    args: &Value,
    key: &str,
    max_items: usize,
    max_chars: usize,
    strip_hash: bool,
) -> Vec<String> {
    let Some(arr) = args.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if out.len() >= max_items {
            break;
        }
        let Some(raw) = item.as_str() else {
            continue;
        };
        let trimmed = if strip_hash {
            raw.trim().trim_start_matches('#')
        } else {
            raw.trim()
        };
        let cleaned: String = trimmed.chars().take(max_chars).collect();
        if !cleaned.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&cleaned)) {
            out.push(cleaned);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_tool_registers_cleanly_and_avoids_trust_or_path_keys() {
        let mut catalog = FabushiToolCatalog::new();
        assert_eq!(register_scene_tools_into_catalog(&mut catalog).unwrap(), 1);
        assert_eq!(register_scene_tools_into_catalog(&mut catalog).unwrap(), 0);
        assert!(is_scene_tool(SCENE_TOOL_NAME_PUBLISH));
        assert!(!is_scene_tool("unknown_tool"));

        let specs = scene_tool_specs();
        assert_eq!(specs.len(), 1);
        let props = specs[0].parameters_schema["properties"]
            .as_object()
            .expect("properties object");
        for forbidden in [
            "path",
            "file_path",
            "target",
            "source",
            "cwd",
            "owner_user_id",
            "author_bot_id",
            "author_actor_id",
            "author_kind",
            "author_name",
        ] {
            assert!(
                !props.contains_key(forbidden),
                "schema must not expose `{forbidden}`"
            );
        }
    }

    #[test]
    fn parse_scene_publish_args_validates_and_ignores_spoofed_identity() {
        let parsed = parse_scene_tool_call(
            SCENE_TOOL_NAME_PUBLISH,
            &json!({
                "title": "Harmonic Wave Field",
                "subtitle": "Interactive GPU wave mesh",
                "html_bundle": "<!doctype html><html><body><canvas id='c'></canvas></body></html>",
                "runtime_kind": "webgl2",
                "aspect_ratio": "9:16",
                "tags": ["#WebGL2", "Shader", "webgl2"],
                "cover_image_url": "/api/v1/media/cover.png",
                "visibility": "private",
                "author_bot_id": 99999,
                "owner_user_id": 1,
                "approveNode": true
            }),
        )
        .expect("valid publish call");
        match parsed {
            ParsedSceneToolCall::Publish(a) => {
                assert_eq!(a.title, "Harmonic Wave Field");
                assert_eq!(a.runtime_kind, "raw_webgl2");
                assert_eq!(a.aspect_ratio, "9:16");
                assert_eq!(a.tags, vec!["WebGL2".to_string(), "Shader".to_string()]);
                assert_eq!(a.visibility, "private");
            }
        }

        // Fail-closed on SSRF video URL and unsafe file:// HTML
        assert!(
            parse_scene_publish_args(&json!({
                "title": "Bad SSRF",
                "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>",
                "video_url": "http://127.0.0.1:9000/a.mp4"
            }))
            .is_err()
        );
        assert!(
            parse_scene_publish_args(&json!({
                "title": "Bad Local File",
                "html_bundle": "<script>fetch('file:///etc/passwd')</script>"
            }))
            .is_err()
        );
    }
}

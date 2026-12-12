//! Track B Bot Co-Created MiniApp project scaffolding and deterministic `.fapp` packing
//! (`fabushi_harness::apps::submission`).
//!
//! Confines all project writes inside `workspace_root` (default `~/.fabushi/miniapp-studio/`)
//! via `browser_policy::verify_within_root`, and generates ready-to-preview `.fapp` bundles
//! wired to `fabushi.host.v1` that pass Stage-1 preflight with zero blockers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

use super::category::{is_game_miniapp_category, normalize_miniapp_category};
use super::game_template::{render_game_starter_html, render_game_starter_ui_schema};
use super::manifest::{
    AppAuthorSpec, AppCapabilitiesSpec, AppContributions, AppDistributionKind, AppEntrypointsSpec,
    AppNetworkPolicy, AppPlatform, AppSourceTrack, AppStoreListingSpec, AppTrustTier,
    FABUSHI_APP_SCHEMA_V1, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, NavRailContribution,
    is_valid_app_id, is_valid_app_slug, validate_manifest,
};
use super::package::{FappPackageBuilder, MANIFEST_PATH};
use super::reviewer::key_id_for_verifying_key;
use super::submission::SubmissionError;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

/// Starter template kind for a Bot co-created MiniApp project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum MiniAppTemplateKind {
    #[default]
    WebCanvas,
    DeclarativeL1,
    HybridWasm,
}

/// Request parameters for scaffolding a new Bot co-created MiniApp project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppScaffoldRequest {
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_author_name")]
    pub author_name: String,
    #[serde(default)]
    pub template: MiniAppTemplateKind,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_bot_user_id: Option<i64>,
}

fn default_category() -> String {
    "productivity".to_string()
}

fn default_author_name() -> String {
    "Fabushi Developer".to_string()
}

/// Result of scaffolding a new MiniApp project on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaffoldedMiniAppProject {
    pub project_dir: PathBuf,
    pub manifest: FabushiAppManifestV1,
    pub created_files: Vec<String>,
}

/// Resolves the canonical `~/.fabushi/miniapp-studio` workspace root.
pub fn default_miniapp_studio_root() -> Result<PathBuf, SubmissionError> {
    let paths = BrandConfigPaths::detect().ok_or_else(|| {
        SubmissionError::WorkspaceConfinement(
            "could not resolve user home directory for ~/.fabushi/miniapp-studio".to_string(),
        )
    })?;
    Ok(paths.primary_file_for_write("miniapp-studio"))
}

/// Scaffolds a clean, responsive, ready-to-preview `.fapp` MiniApp project strictly confined inside `workspace_root`.
pub fn scaffold_miniapp_project(
    workspace_root: &Path,
    req: &MiniAppScaffoldRequest,
) -> Result<ScaffoldedMiniAppProject, SubmissionError> {
    let slug = req.slug.trim().to_ascii_lowercase();
    if !is_valid_app_slug(&slug) {
        return Err(SubmissionError::InvalidInput(format!(
            "invalid MiniApp slug `{}` (must match ^[a-z0-9][a-z0-9-]{{0,63}}$)",
            req.slug
        )));
    }
    let name = req.name.trim();
    if name.chars().filter(|c| !c.is_whitespace()).count() < 2 {
        return Err(SubmissionError::InvalidInput(
            "MiniApp name must contain at least 2 visible characters".to_string(),
        ));
    }
    let description = req.description.trim();
    if description.is_empty() {
        return Err(SubmissionError::InvalidInput(
            "MiniApp description cannot be empty".to_string(),
        ));
    }

    let app_id = req
        .app_id
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("community.fabushi-studio.{slug}"));
    if !is_valid_app_id(&app_id) {
        return Err(SubmissionError::InvalidInput(format!(
            "invalid reverse-DNS app id `{app_id}`"
        )));
    }
    if app_id.starts_with("com.fabushi.") {
        return Err(SubmissionError::InvalidInput(
            "reserved `com.fabushi.*` app id namespace cannot be scaffolded for community apps"
                .to_string(),
        ));
    }

    fs::create_dir_all(workspace_root)?;
    let canonical_root = crate::workspace::normalize_git_path(fs::canonicalize(workspace_root)?);
    let root_str = canonical_root.to_str().ok_or_else(|| {
        SubmissionError::WorkspaceConfinement("workspace_root is not valid UTF-8".to_string())
    })?;
    let candidate_dir = canonical_root.join(&slug);
    let candidate_str = candidate_dir.to_str().ok_or_else(|| {
        SubmissionError::WorkspaceConfinement("project path is not valid UTF-8".to_string())
    })?;
    let verified_str =
        browser_policy::verify_within_root(candidate_str, root_str, false).ok_or_else(|| {
            SubmissionError::WorkspaceConfinement(format!(
                "refusing to scaffold outside allowed root `{root_str}`"
            ))
        })?;
    let project_dir = PathBuf::from(verified_str);

    let mut required_caps = req.capabilities.clone();
    if required_caps.is_empty() {
        required_caps = vec!["storage.local".to_string(), "ui.toast".to_string()];
    }
    required_caps.sort();
    required_caps.dedup();

    let optional_caps = if required_caps.iter().any(|c| c == "theme.read") {
        Vec::new()
    } else {
        vec!["theme.read".to_string()]
    };

    let category = normalize_miniapp_category(&req.category);
    let is_game = is_game_miniapp_category(&category);
    let author_name = if req.author_name.trim().is_empty() {
        "Fabushi Developer".to_string()
    } else {
        req.author_name.trim().to_string()
    };
    let icon_emoji = req
        .icon_emoji
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if is_game { "🎮" } else { "✨" })
        .to_string();

    let manifest = FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: app_id,
        slug: slug.clone(),
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: description.to_string(),
        author: AppAuthorSpec {
            name: author_name,
            url: None,
            public_key_id: None,
            creator_bot_user_id: req.creator_bot_user_id.filter(|&id| id > 0),
        },
        license: Some("MIT".to_string()),
        icon: Some("assets/icon.svg".to_string()),
        icon_emoji: Some(icon_emoji),
        category: category.clone(),
        trust_tier: AppTrustTier::LocalDev,
        min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        platforms: vec![
            AppPlatform::Desktop,
            AppPlatform::Ios,
            AppPlatform::Android,
            AppPlatform::Web,
            AppPlatform::Extension,
        ],
        i18n: BTreeMap::new(),
        entry: AppEntrypointsSpec {
            logic_wasm: None,
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: required_caps,
            optional: optional_caps,
        },
        network: AppNetworkPolicy {
            allow_hosts: req.allow_hosts.clone(),
            allow_subdomains: false,
            allow_localhost: false,
        },
        contributions: AppContributions {
            nav_rail: vec![NavRailContribution {
                id: "main".to_string(),
                title: name.to_string(),
                icon: "sparkles".to_string(),
                order: None,
            }],
            ..AppContributions::default()
        },
        compat: None,
        distribution_kind: AppDistributionKind::FappBundle,
        hosted_web: None,
        listing: Some(AppStoreListingSpec {
            tagline: Some(description.chars().take(80).collect()),
            tags: vec![category],
            screenshots: Vec::new(),
            release_notes: Some("Initial release co-created in Fabushi MiniApp Studio.".to_string()),
            privacy_disclosure: Some(
                "Stores local app preferences on-device via Fabushi storage.local.".to_string(),
            ),
            source_track: AppSourceTrack::BotCoCreated,
            review_badge: None,
            repository_url: None,
            allow_remix: false,
            forked_from: None,
        }),
        source_policy: None,
        monetization: None,
        interactive: None,
    };
    validate_manifest(&manifest)?;

    fs::create_dir_all(project_dir.join("ui/web"))?;
    fs::create_dir_all(project_dir.join("assets"))?;

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    let html_content = if is_game {
        render_game_starter_html(&manifest, req.template)
    } else {
        render_starter_html(&manifest, req.template)
    };
    let ui_schema_content = if is_game {
        render_game_starter_ui_schema(&manifest)
    } else {
        render_starter_ui_schema(&manifest)
    };
    let svg_icon = render_starter_svg_icon(&manifest);
    let readme_content = render_starter_readme(&manifest);

    let files_to_write: [(&str, Vec<u8>); 6] = [
        (MANIFEST_PATH, manifest_bytes),
        ("ui/web/index.html", html_content.into_bytes()),
        ("ui/schema.json", ui_schema_content.into_bytes()),
        ("assets/icon.svg", svg_icon.into_bytes()),
        ("README.md", readme_content.into_bytes()),
        (
            ".gitignore",
            super::repo_git::MINIAPP_DEFAULT_GITIGNORE.as_bytes().to_vec(),
        ),
    ];

    let mut created_files = Vec::with_capacity(files_to_write.len());
    for (rel, bytes) in files_to_write {
        let dest = project_dir.join(rel);
        write_file_atomic(&dest, &bytes, false)?;
        created_files.push(rel.to_string());
    }

    if let Err(err) = super::repo_git::init_miniapp_git_repo(&project_dir, &manifest.version) {
        tracing::debug!(
            project_dir = %project_dir.display(),
            error = %err,
            "best-effort MiniApp local git checkpoint init skipped"
        );
    }

    Ok(ScaffoldedMiniAppProject {
        project_dir,
        manifest,
        created_files,
    })
}

/// Packs a local MiniApp project directory into an unsigned `LocalDev` `.fapp` archive for live preview.
pub fn pack_miniapp_project_for_preview(
    project_dir: &Path,
) -> Result<(Vec<u8>, FabushiAppManifestV1), SubmissionError> {
    let mut manifest = load_project_manifest(project_dir)?;
    manifest.trust_tier = AppTrustTier::LocalDev;
    manifest.distribution_kind = AppDistributionKind::FappBundle;
    validate_manifest(&manifest)?;

    let mut builder = FappPackageBuilder::new(manifest.clone())?;
    builder.add_directory(project_dir)?;
    let bytes = builder.build_unsigned()?;
    Ok((bytes, manifest))
}

/// Promotes a local MiniApp project to `Community` trust tier and packs an Ed25519-signed `.fapp` for Store submission.
pub fn pack_miniapp_project_for_store(
    project_dir: &Path,
    signing_key: &SigningKey,
    key_id: Option<&str>,
) -> Result<(Vec<u8>, FabushiAppManifestV1), SubmissionError> {
    let mut manifest = load_project_manifest(project_dir)?;
    manifest.trust_tier = AppTrustTier::Community;
    manifest.distribution_kind = AppDistributionKind::FappBundle;
    manifest.network.allow_localhost = false;

    let resolved_key_id = key_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| key_id_for_verifying_key(&signing_key.verifying_key()));
    manifest.author.public_key_id = Some(resolved_key_id.clone());
    validate_manifest(&manifest)?;

    let mut builder = FappPackageBuilder::new(manifest.clone())?;
    builder.add_directory(project_dir)?;
    let bytes = builder.build_signed(signing_key, resolved_key_id)?;
    Ok((bytes, manifest))
}

fn load_project_manifest(project_dir: &Path) -> Result<FabushiAppManifestV1, SubmissionError> {
    let manifest_path = project_dir.join(MANIFEST_PATH);
    let raw = fs::read(&manifest_path)?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_slice(&raw)?;
    manifest.category = normalize_miniapp_category(&manifest.category);
    Ok(manifest)
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_starter_html(manifest: &FabushiAppManifestV1, template: MiniAppTemplateKind) -> String {
    let title = escape_html(&manifest.name);
    let desc = escape_html(&manifest.description);
    let app_id = escape_html(&manifest.id);
    let mode_label = match template {
        MiniAppTemplateKind::WebCanvas => "Web Canvas",
        MiniAppTemplateKind::DeclarativeL1 => "Declarative L1 + Web",
        MiniAppTemplateKind::HybridWasm => "Hybrid WASM Ready",
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{title}</title>
  <style>
    :root {{
      color-scheme: light dark;
      --bg: #f8fafc;
      --card: #ffffff;
      --fg: #0f172a;
      --muted: #475569;
      --border: #e2e8f0;
      --accent: #2563eb;
      --accent-fg: #ffffff;
    }}
    @media (prefers-color-scheme: dark) {{
      :root {{
        --bg: #0b1220;
        --card: #111827;
        --fg: #f8fafc;
        --muted: #94a3b8;
        --border: #1e293b;
        --accent: #3b82f6;
        --accent-fg: #ffffff;
      }}
    }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      padding: 20px;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      background: var(--bg);
      color: var(--fg);
      line-height: 1.5;
    }}
    .card {{
      max-width: 680px;
      margin: 0 auto;
      padding: 20px;
      border-radius: 14px;
      background: var(--card);
      border: 1px solid var(--border);
    }}
    .badge {{
      display: inline-block;
      padding: 2px 10px;
      border-radius: 999px;
      font-size: 12px;
      border: 1px solid var(--border);
      color: var(--muted);
    }}
    h1 {{ margin: 10px 0 6px; font-size: 22px; }}
    p {{ margin: 0 0 16px; color: var(--muted); }}
    .row {{ display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }}
    button {{
      border: 0;
      border-radius: 10px;
      padding: 10px 16px;
      font-size: 14px;
      font-weight: 600;
      cursor: pointer;
      background: var(--accent);
      color: var(--accent-fg);
    }}
    #status {{ margin-top: 14px; font-size: 13px; color: var(--muted); }}
  </style>
</head>
<body>
  <main class="card">
    <span class="badge">Fabushi MiniApp · {mode_label}</span>
    <h1>{title}</h1>
    <p>{desc}</p>
    <div class="row">
      <button id="actionBtn" type="button">Record Check-In</button>
      <span id="counterLabel">Count: 0</span>
    </div>
    <div id="status" aria-live="polite">Host protocol: fabushi.host.v1 ({app_id})</div>
  </main>
  <script>
    (function () {{
      var count = 0;
      var counterEl = document.getElementById("counterLabel");
      var statusEl = document.getElementById("status");
      var btn = document.getElementById("actionBtn");

      function sendHostRpc(method, params) {{
        var payload = {{ jsonrpc: "2.0", protocol: "fabushi.host.v1", id: String(Date.now()), method: method, params: params }};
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
        return false;
      }}

      btn.addEventListener("click", function () {{
        count += 1;
        counterEl.textContent = "Count: " + String(count);
        var bridged = sendHostRpc("ui.toast", {{ message: "{title}: saved #" + String(count) }});
        sendHostRpc("storage.local.set", {{ key: "checkin_count", value: String(count) }});
        statusEl.textContent = bridged ? "Synced with fabushi.host.v1" : "Updated locally in preview";
      }});
    }})();
  </script>
</body>
</html>
"#
    )
}

fn render_starter_ui_schema(manifest: &FabushiAppManifestV1) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "schema": "fabushi.ui/v1",
        "title": manifest.name,
        "subtitle": manifest.description,
        "widgets": [
            {
                "id": "checkin_count",
                "kind": "Counter",
                "label": "Saved Check-Ins",
                "count": 0
            }
        ]
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

fn render_starter_svg_icon(manifest: &FabushiAppManifestV1) -> String {
    let initial = manifest
        .name
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('F');
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 128 128\" width=\"128\" height=\"128\">\
         <rect width=\"128\" height=\"128\" rx=\"28\" fill=\"#2563eb\"/>\
         <text x=\"64\" y=\"82\" text-anchor=\"middle\" font-family=\"system-ui, sans-serif\" font-size=\"64\" font-weight=\"700\" fill=\"#ffffff\">{initial}</text>\
         </svg>\n"
    )
}

fn render_starter_readme(manifest: &FabushiAppManifestV1) -> String {
    format!(
        "# {}\n\n{}\n\n- App ID: `{}`\n- Slug: `{}`\n- Schema: `{}`\n",
        manifest.name, manifest.description, manifest.id, manifest.slug, manifest.schema
    )
}

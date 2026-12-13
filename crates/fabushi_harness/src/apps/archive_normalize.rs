//! Unified standard archive normalization (`fabushi_harness::apps::archive_normalize`).
//!
//! Accepts plain `.zip`, `.tar.gz`/`.tgz`, `.tar`, or legacy `.fapp` archives across all
//! supported plugin shapes:
//! 1. Native Fabushi App / MiniApp (`manifest.json`, signed or plain zipped folder)
//! 2. Portable Agent Plugin / Codex / Claude / Cursor (`plugin.json`, `.codex-plugin/plugin.json`,
//!    `.claude-plugin/plugin.json`, `mcp.json`, `skills/`, `hooks/`)
//! 3. Plain Static Web App (`index.html` / `ui/web/index.html` / `dist/index.html`)
//! 4. Pure Skill Pack (`SKILL.md` / `skills/*/SKILL.md`)
//!
//! Security invariant: archives already carrying `integrity.sha256` or `signature.ed25519`
//! MUST pass strict `inspect_and_verify_fapp` without re-hashing or stripping signatures.

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

use super::archive_automations::{
    PluginAutomationAsset, PluginScriptAsset, check_platform_compatibility_for_automations,
    discover_plugin_automations, discover_plugin_scripts, package_requires_desktop_execution,
};
use super::archive_ingest::{
    ExtractedPluginArchive, PluginArchiveFormat, PluginHookSpec, PluginMcpServerSpec,
    PluginPackageKind, PluginSkillAsset, detect_archive_format, extract_standard_archive,
    sanitize_slug,
};
use super::archive_metadata::{
    discover_plugin_skills, parse_agent_plugin_manifests, parse_plugin_hooks,
    parse_plugin_mcp_servers,
};
use super::archive_synth::{
    find_logic_wasm_path, find_static_web_index, parse_lenient_fabushi_manifest,
    stem_from_filename_hint, synthesize_agent_plugin_manifest, synthesize_automation_pack_manifest,
    synthesize_mcp_only_manifest, synthesize_skill_pack_manifest, synthesize_static_web_manifest,
};
use super::manifest::{AppPlatform, AppTrustTier, PermissionDiffReport, SkillContribution};
use super::package::{
    FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, PackageError, PackageSecurityReport, SIGNATURE_PATH,
    VerifiedFappPackage, inspect_and_verify_fapp,
};

/// Compact summary of one discovered `SKILL.md` included in a preview report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSkillSummary {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub rel_path: String,
}

/// Complete normalized plugin bundle ready for local A/B slot installation, skill & MCP
/// activation, automation scheduler sync, Stage-1 preflight, or Official Store submission.
#[derive(Debug, Clone)]
pub struct NormalizedPluginPackage {
    pub verified: VerifiedFappPackage,
    pub canonical_zip_bytes: Vec<u8>,
    pub source_format: PluginArchiveFormat,
    pub package_kind: PluginPackageKind,
    pub stripped_root_dir: Option<String>,
    pub auto_generated_manifest: bool,
    pub was_pre_signed: bool,
    pub discovered_skills: Vec<PluginSkillAsset>,
    pub discovered_mcp_servers: Vec<PluginMcpServerSpec>,
    pub discovered_hooks: Vec<PluginHookSpec>,
    pub discovered_automations: Vec<PluginAutomationAsset>,
    pub discovered_scripts: Vec<PluginScriptAsset>,
    pub has_zero_token_automations: bool,
    pub default_prompts: Vec<String>,
    pub warnings: Vec<String>,
}

/// Serializable pre-install / pre-publish inspection report surfaced in Desktop UI, CLI, and API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginArchivePreviewReport {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub category: String,
    pub trust_tier: AppTrustTier,
    pub source_format: PluginArchiveFormat,
    pub package_kind: PluginPackageKind,
    pub file_count: usize,
    pub package_sha256: String,
    pub auto_generated_manifest: bool,
    pub was_pre_signed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_key_id: Option<String>,
    pub has_web_ui: bool,
    pub has_wasm: bool,
    #[serde(default)]
    pub has_ui_schema: bool,
    #[serde(default)]
    pub skills: Vec<PluginSkillSummary>,
    #[serde(default)]
    pub mcp_servers: Vec<PluginMcpServerSpec>,
    #[serde(default)]
    pub hooks: Vec<PluginHookSpec>,
    #[serde(default)]
    pub discovered_automations: Vec<PluginAutomationAsset>,
    #[serde(default)]
    pub discovered_scripts: Vec<PluginScriptAsset>,
    #[serde(default)]
    pub has_zero_token_automations: bool,
    #[serde(default)]
    pub default_prompts: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub optional_capabilities: Vec<String>,
    #[serde(default)]
    pub network_allow_hosts: Vec<String>,
    pub security_scan: PackageSecurityReport,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_installed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_diff: Option<PermissionDiffReport>,
}

impl NormalizedPluginPackage {
    /// Returns `true` when this plugin exposes an interactive WebView or UI Schema surface.
    pub fn has_plugin_ui(&self) -> bool {
        let entry = &self.verified.manifest.entry;
        entry.web_index.is_some() || entry.ui_schema.is_some()
    }

    /// Converts this normalized bundle into a compact UI/CLI preview report.
    pub fn to_preview_report(
        &self,
        already_installed_version: Option<String>,
        permission_diff: Option<PermissionDiffReport>,
    ) -> PluginArchivePreviewReport {
        let m = &self.verified.manifest;
        PluginArchivePreviewReport {
            app_id: m.id.clone(),
            slug: m.slug.clone(),
            name: m.name.clone(),
            version: m.version.clone(),
            description: m.description.clone(),
            category: m.category.clone(),
            trust_tier: m.trust_tier,
            source_format: self.source_format,
            package_kind: self.package_kind,
            file_count: self.verified.files.len(),
            package_sha256: self.verified.package_sha256.clone(),
            auto_generated_manifest: self.auto_generated_manifest,
            was_pre_signed: self.was_pre_signed,
            verified_key_id: self.verified.verified_key_id.clone(),
            has_web_ui: m.entry.web_index.is_some(),
            has_wasm: m.entry.logic_wasm.is_some(),
            has_ui_schema: m.entry.ui_schema.is_some(),
            skills: self
                .discovered_skills
                .iter()
                .map(|s| PluginSkillSummary {
                    slug: s.slug.clone(),
                    title: s.title.clone(),
                    description: s.description.clone(),
                    rel_path: s.rel_path.clone(),
                })
                .collect(),
            mcp_servers: self.discovered_mcp_servers.clone(),
            hooks: self.discovered_hooks.clone(),
            discovered_automations: self.discovered_automations.clone(),
            discovered_scripts: self.discovered_scripts.clone(),
            has_zero_token_automations: self.has_zero_token_automations,
            default_prompts: self.default_prompts.clone(),
            required_capabilities: m.capabilities.required.clone(),
            optional_capabilities: m.capabilities.optional.clone(),
            network_allow_hosts: m.network.allow_hosts.clone(),
            security_scan: self.verified.security_scan.clone(),
            warnings: self.warnings.clone(),
            already_installed_version,
            permission_diff,
        }
    }
}

fn build_normalized_from_plain_archive(
    extracted: ExtractedPluginArchive,
    file_name_hint: Option<&str>,
    target_trust_tier: AppTrustTier,
    signer: Option<(&SigningKey, &str)>,
    policy: &FappVerificationPolicy,
) -> Result<NormalizedPluginPackage, PackageError> {
    let mut files = extracted.files;
    let fallback_label = extracted
        .stripped_root_dir
        .clone()
        .or_else(|| stem_from_filename_hint(file_name_hint))
        .unwrap_or_else(|| "custom-plugin".to_string());
    let fallback_slug = sanitize_slug(&fallback_label, "custom-plugin");
    let allow_localhost = target_trust_tier == AppTrustTier::LocalDev;

    let agent_meta = parse_agent_plugin_manifests(&files)?;
    let discovered_mcp_servers = parse_plugin_mcp_servers(
        &files,
        agent_meta.as_ref().and_then(|m| m.mcp_rel_path.as_deref()),
        allow_localhost,
    )?;
    let discovered_skills = discover_plugin_skills(&files, &fallback_slug)?;
    let discovered_hooks = parse_plugin_hooks(&files);
    let discovered_scripts = discover_plugin_scripts(&files)?;
    let discovered_automations = discover_plugin_automations(&files, &fallback_slug)?;
    let has_zero_token_automations = discovered_automations.iter().any(|a| a.is_zero_token);
    let requires_desktop =
        package_requires_desktop_execution(&discovered_automations, &discovered_scripts);
    let web_index_detected = find_static_web_index(&files);

    let mut warnings = Vec::new();
    if extracted.skipped_junk_count > 0 {
        warnings.push(format!(
            "Ignored {} OS/VCS metadata entries (e.g. __MACOSX / .DS_Store / .git)",
            extracted.skipped_junk_count
        ));
    }
    if let Some(ref root) = extracted.stripped_root_dir {
        warnings.push(format!(
            "Normalized single wrapper folder `{root}/` to archive root"
        ));
    }
    if !discovered_hooks.is_empty() {
        warnings.push(format!(
            "Archive declares {} lifecycle hook(s) requiring explicit user trust review before execution",
            discovered_hooks.len()
        ));
    }
    if discovered_mcp_servers
        .iter()
        .any(|s| s.requires_local_execution)
    {
        warnings.push(
            "Archive declares local STDIO MCP server command(s); review command & args before enabling"
                .to_string(),
        );
    }

    let default_prompts = agent_meta
        .as_ref()
        .map(|m| m.default_prompts.clone())
        .unwrap_or_default();

    let (package_kind, mut manifest, auto_generated_manifest, explicit_platforms_declared) =
        if let Some(manifest_raw) = files.get(MANIFEST_PATH) {
            let (mut m, explicit_platforms) = parse_lenient_fabushi_manifest(
                manifest_raw,
                &fallback_slug,
                &fallback_label,
                target_trust_tier,
                requires_desktop,
            )?;
            if m.entry.logic_wasm.is_none()
                && discovered_automations.iter().any(|a| a.spec.wasm_scheduled)
            {
                m.entry.logic_wasm = find_logic_wasm_path(&files);
            }
            (PluginPackageKind::FabushiApp, m, false, explicit_platforms)
        } else if let Some(meta) = agent_meta {
            let m = synthesize_agent_plugin_manifest(
                &mut files,
                meta,
                &fallback_label,
                &fallback_slug,
                target_trust_tier,
                web_index_detected,
                &discovered_skills,
                &discovered_mcp_servers,
                &discovered_hooks,
                &default_prompts,
                requires_desktop,
            );
            (PluginPackageKind::AgentPlugin, m, true, false)
        } else if !discovered_mcp_servers.is_empty() {
            let m = synthesize_mcp_only_manifest(
                &mut files,
                &fallback_label,
                &fallback_slug,
                target_trust_tier,
                web_index_detected,
                &discovered_skills,
                &discovered_mcp_servers,
                requires_desktop,
            );
            (PluginPackageKind::AgentPlugin, m, true, false)
        } else if !discovered_automations.is_empty() {
            let m = synthesize_automation_pack_manifest(
                &files,
                &fallback_label,
                &fallback_slug,
                target_trust_tier,
                web_index_detected,
                &discovered_skills,
                &discovered_automations,
                requires_desktop,
            );
            (PluginPackageKind::AutomationPack, m, true, false)
        } else if let Some(web_index) = web_index_detected {
            let m = synthesize_static_web_manifest(
                &mut files,
                web_index,
                &fallback_label,
                target_trust_tier,
                &discovered_skills,
                requires_desktop,
            );
            (PluginPackageKind::StaticWebApp, m, true, false)
        } else if !discovered_skills.is_empty() {
            let m = synthesize_skill_pack_manifest(
                &mut files,
                &fallback_label,
                &fallback_slug,
                target_trust_tier,
                &discovered_skills,
                requires_desktop,
            );
            (PluginPackageKind::SkillPack, m, true, false)
        } else {
            return Err(PackageError::MissingRequiredFile {
                path: "manifest.json, plugin.json, automations.json, index.html, or SKILL.md"
                    .to_string(),
            });
        };

    // Enforce desktop platform boundary for desktop-native scripts.
    if requires_desktop {
        if explicit_platforms_declared {
            if let Err(reason) = check_platform_compatibility_for_automations(
                &manifest,
                &discovered_automations,
                &discovered_scripts,
            ) {
                return Err(PackageError::SecurityScanBlocked {
                    reasons: vec![reason],
                });
            }
        } else {
            manifest.platforms = vec![AppPlatform::Desktop];
            warnings.push(
                "Desktop-native automation scripts detected; platforms automatically constrained to [\"desktop\"]"
                    .to_string(),
            );
        }
    }

    // Ensure non-official plain archives cannot squat on the reserved `com.fabushi.*` namespace.
    if target_trust_tier != AppTrustTier::Official
        && (manifest.id == "com.fabushi" || manifest.id.starts_with("com.fabushi."))
    {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![
                "plain archive cannot declare reserved `com.fabushi.*` app id namespace"
                    .to_string(),
            ],
        });
    }

    for skill in &discovered_skills {
        if !manifest
            .contributions
            .skills
            .iter()
            .any(|s| s.path == skill.rel_path)
        {
            manifest.contributions.skills.push(SkillContribution {
                slug: skill.slug.clone(),
                path: skill.rel_path.clone(),
            });
        }
    }

    let mut builder = FappPackageBuilder::new(manifest)?;
    for (rel_path, data) in files {
        if matches!(
            rel_path.as_str(),
            MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
        ) {
            continue;
        }
        builder.add_file(&rel_path, data)?;
    }

    let canonical_zip_bytes = match signer {
        Some((sk, key_id)) => builder.build_signed(sk, key_id)?,
        None => builder.build_unsigned()?,
    };

    let mut verify_policy = policy.clone();
    if target_trust_tier == AppTrustTier::LocalDev {
        verify_policy.allow_unsigned_local_dev = true;
    } else if signer.is_some() && target_trust_tier == AppTrustTier::Community {
        verify_policy.allow_self_signed_community = true;
    }
    let verified = inspect_and_verify_fapp(&canonical_zip_bytes, &verify_policy)?;

    Ok(NormalizedPluginPackage {
        verified,
        canonical_zip_bytes,
        source_format: extracted.format,
        package_kind,
        stripped_root_dir: extracted.stripped_root_dir,
        auto_generated_manifest,
        was_pre_signed: false,
        discovered_skills,
        discovered_mcp_servers,
        discovered_hooks,
        discovered_automations,
        discovered_scripts,
        has_zero_token_automations,
        default_prompts,
        warnings,
    })
}

fn peek_zip_has_integrity_or_signature(raw_bytes: &[u8]) -> bool {
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
        return false;
    }
    let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(raw_bytes)) else {
        return false;
    };
    archive.by_name(INTEGRITY_PATH).is_ok() || archive.by_name(SIGNATURE_PATH).is_ok()
}

fn finish_presigned_fapp_normalization(
    raw_bytes: &[u8],
    format: PluginArchiveFormat,
    policy: &FappVerificationPolicy,
) -> Result<NormalizedPluginPackage, PackageError> {
    let verified = inspect_and_verify_fapp(raw_bytes, policy)?;
    let allow_localhost = verified.manifest.trust_tier == AppTrustTier::LocalDev;
    let agent_meta = parse_agent_plugin_manifests(&verified.files)?;
    let discovered_mcp_servers = parse_plugin_mcp_servers(
        &verified.files,
        agent_meta.as_ref().and_then(|m| m.mcp_rel_path.as_deref()),
        allow_localhost,
    )?;
    let discovered_skills = discover_plugin_skills(&verified.files, &verified.manifest.slug)?;
    let discovered_hooks = parse_plugin_hooks(&verified.files);
    let discovered_scripts = discover_plugin_scripts(&verified.files)?;
    let discovered_automations =
        discover_plugin_automations(&verified.files, &verified.manifest.slug)?;
    if let Err(reason) = check_platform_compatibility_for_automations(
        &verified.manifest,
        &discovered_automations,
        &discovered_scripts,
    ) {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![reason],
        });
    }
    let has_zero_token_automations = discovered_automations.iter().any(|a| a.is_zero_token);
    let default_prompts = agent_meta
        .as_ref()
        .map(|m| m.default_prompts.clone())
        .unwrap_or_default();
    let package_kind = if agent_meta.is_some() || !discovered_mcp_servers.is_empty() {
        PluginPackageKind::AgentPlugin
    } else if !discovered_automations.is_empty()
        && verified.manifest.entry.web_index.is_none()
        && verified.manifest.entry.ui_schema.is_none()
    {
        PluginPackageKind::AutomationPack
    } else if verified.manifest.entry.web_index.is_none()
        && verified.manifest.entry.logic_wasm.is_none()
        && !discovered_skills.is_empty()
    {
        PluginPackageKind::SkillPack
    } else {
        PluginPackageKind::FabushiApp
    };
    let was_pre_signed = verified.signature.is_some();
    Ok(NormalizedPluginPackage {
        verified,
        canonical_zip_bytes: raw_bytes.to_vec(),
        source_format: format,
        package_kind,
        stripped_root_dir: None,
        auto_generated_manifest: false,
        was_pre_signed,
        discovered_skills,
        discovered_mcp_servers,
        discovered_hooks,
        discovered_automations,
        discovered_scripts,
        has_zero_token_automations,
        default_prompts,
        warnings: Vec::new(),
    })
}

/// Ingests, verifies, and normalizes ANY standard plugin archive (`.zip`, `.tar.gz`/`.tgz`,
/// `.tar`, or legacy `.fapp`).
///
/// Security invariant: if the input archive already contains `integrity.sha256` or
/// `signature.ed25519`, strict cryptographic verification (`inspect_and_verify_fapp`) is enforced
/// fail-closed without re-packing or stripping invalid signatures.
pub fn ingest_and_normalize_plugin_archive(
    raw_bytes: &[u8],
    file_name_hint: Option<&str>,
    target_trust_tier: AppTrustTier,
    signer: Option<(&SigningKey, &str)>,
    policy: &FappVerificationPolicy,
) -> Result<NormalizedPluginPackage, PackageError> {
    if let Some(format) = detect_archive_format(raw_bytes, file_name_hint)
        && matches!(
            format,
            PluginArchiveFormat::Zip | PluginArchiveFormat::LegacyFapp
        )
        && peek_zip_has_integrity_or_signature(raw_bytes)
    {
        return finish_presigned_fapp_normalization(raw_bytes, format, policy);
    }

    let extracted = extract_standard_archive(raw_bytes, file_name_hint)?;
    if extracted.had_integrity_or_signature
        && matches!(
            extracted.format,
            PluginArchiveFormat::Zip | PluginArchiveFormat::LegacyFapp
        )
    {
        return finish_presigned_fapp_normalization(raw_bytes, extracted.format, policy);
    }

    build_normalized_from_plain_archive(
        extracted,
        file_name_hint,
        target_trust_tier,
        signer,
        policy,
    )
}

/// Convenience helper for local Desktop/CLI installation of any plain `.zip`/`.tar.gz`/`.tgz`/`.fapp`.
pub fn normalize_plugin_archive_for_local_install(
    raw_bytes: &[u8],
    file_name_hint: Option<&str>,
    policy: &FappVerificationPolicy,
) -> Result<NormalizedPluginPackage, PackageError> {
    let mut local_policy = policy.clone();
    local_policy.allow_unsigned_local_dev = true;
    local_policy.allow_self_signed_community = true;
    ingest_and_normalize_plugin_archive(
        raw_bytes,
        file_name_hint,
        AppTrustTier::LocalDev,
        None,
        &local_policy,
    )
}

/// Convenience helper for publishing any plain `.zip`/`.tar.gz`/`.tgz` or signed bundle to the store.
pub fn normalize_plugin_archive_for_store_publish(
    raw_bytes: &[u8],
    file_name_hint: Option<&str>,
    signing_key: Option<(&SigningKey, &str)>,
    policy: &FappVerificationPolicy,
) -> Result<NormalizedPluginPackage, PackageError> {
    ingest_and_normalize_plugin_archive(
        raw_bytes,
        file_name_hint,
        AppTrustTier::Community,
        signing_key,
        policy,
    )
}

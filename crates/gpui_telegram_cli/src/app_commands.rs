#![forbid(unsafe_code)]

//! Installable Mini-App (`.fapp`) and Dual-Track Official App Store CLI command execution
//! (`fabushi app <subcommand>`), powered by `fabushi_harness::apps` and `fabushi_miniapp`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::apps::manifest::FabushiAppManifestV1;
use fabushi_harness::apps::{
    AUTOMATIONS_MANIFEST_PATH, AppAuthorSpec, AppCapabilitiesSpec, AppContributions,
    AppDistributionKind, AppEntrypointsSpec, AppNetworkPolicy, AppPlatform, AppSourceTrack,
    AppStorageStore, AppTrustTier, FABUSHI_APP_SCHEMA_V1, FABUSHI_HOST_API_VERSION,
    FabushiAppInstaller, FappPackageBuilder, FappVerificationPolicy, HeadlessWasmOutcome,
    HostBridgeDispatcher, INTEGRITY_PATH, InstallOptions, InstalledAppRecord, InstalledAppStatus,
    InstallerError, InteractiveAssetKind, InteractivePackageInput, InteractiveSigningConfig,
    MANIFEST_PATH, MAX_FAPP_COMPRESSED_BYTES, MAX_FAPP_FILES, MAX_FAPP_SINGLE_FILE_BYTES,
    MAX_FAPP_UNCOMPRESSED_BYTES, PackageError, PluginAutomationSyncOptions,
    PluginAutomationSyncReport, SIGNATURE_PATH, SlashCommandContribution,
    build_interactive_fapp_package, detect_interactive_spec_from_html, extract_standard_archive,
    generate_ed25519_keypair, init_miniapp_git_repo, inspect_and_verify_fapp,
    is_bundled_script_path, is_excluded_package_entry, normalize_miniapp_category,
    normalize_plugin_archive_for_local_install, normalize_threejs_vendor_urls_for_fapp,
    sha256_hex, signing_key_from_hex, sync_installed_plugin_automations, validate_manifest,
    validate_safe_archive_rel_path, verify_bytes_sha256_ct, verifying_key_from_hex,
};
use fabushi_harness::miniapp::{
    DEFAULT_HEADLESS_MAX_FILE_BYTES, WebMcpFileResolutionPolicy,
    resolve_webmcp_file_arguments_staged,
};
use fabushi_harness::{
    BrandConfigPaths, BrandEnvResolver, ExecutionSurface, FabushiStateDb, FabushiWorkflowService,
    SafeWorkflowHttpClient, VaultWorkflowSecretResolver,
};
use fabushi_miniapp::flagship_fapp::{
    FLAGSHIP_APP_ID, FLAGSHIP_APP_VERSION, FLAGSHIP_BUILTIN_KEY_ID, FLAGSHIP_DEFAULT_SIGNED_AT,
    build_flagship_fapp_bytes, build_flagship_fapp_bytes_signed, build_flagship_fapp_bytes_unsigned,
    flagship_builtin_public_key_hex,
};
use serde_json::{Value, json};
use zip::ZipArchive;

pub use crate::app_parser::{FappCliOp, parse_app_command};
use crate::cli_parser::{GlobalOptions, OutputFormat};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;

fn map_pkg_err(e: PackageError) -> CliError {
    CliError::Validation(e.to_string())
}

fn map_inst_err(e: InstallerError) -> CliError {
    match e {
        InstallerError::PermissionDiffApprovalRequired { .. } => CliError::Forbidden(e.to_string()),
        InstallerError::Package(p) => CliError::Validation(p.to_string()),
        InstallerError::Manifest(m) => CliError::Validation(m.to_string()),
        other => CliError::Execution(other.to_string()),
    }
}

fn open_installer(apps_dir: Option<&str>) -> Result<FabushiAppInstaller, CliError> {
    match apps_dir {
        Some(dir) => FabushiAppInstaller::open(PathBuf::from(dir)).map_err(map_inst_err),
        None => FabushiAppInstaller::open_default().map_err(map_inst_err),
    }
}

fn resolve_cli_workflow_data_dir_for_apps(
    installer: &FabushiAppInstaller,
    explicit_apps_dir: Option<&str>,
) -> PathBuf {
    if explicit_apps_dir.is_some() {
        return installer
            .apps_root()
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| installer.apps_root().to_path_buf());
    }
    if let Some(resolved) = BrandEnvResolver::resolve("DATA_DIR") {
        let trimmed = resolved.value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(paths) = BrandConfigPaths::detect() {
        let primary_dir = paths.primary_config_dir();
        if !primary_dir.join("fabushi_state.db").is_file() {
            let breadcrumb = primary_dir.join("last_desktop_data_dir.txt");
            if let Ok(raw) = fs::read_to_string(&breadcrumb) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let cand = PathBuf::from(trimmed);
                    if cand.is_absolute() && cand.join("fabushi_state.db").is_file() {
                        return cand;
                    }
                }
            }
        }
        return primary_dir.to_path_buf();
    }
    installer
        .apps_root()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| installer.apps_root().to_path_buf())
}

fn installed_record_has_automations_or_scripts(rec: &InstalledAppRecord) -> bool {
    rec.file_hashes.keys().any(|p| {
        p == AUTOMATIONS_MANIFEST_PATH
            || ((p.starts_with("automations/") || p.starts_with("workflows/"))
                && p.ends_with(".json"))
            || is_bundled_script_path(p)
    })
}

fn sync_cli_installed_plugin_automations(
    installer: &FabushiAppInstaller,
    explicit_apps_dir: Option<&str>,
    app_id: &str,
) -> Result<PluginAutomationSyncReport, CliError> {
    let data_dir = resolve_cli_workflow_data_dir_for_apps(installer, explicit_apps_dir);
    fs::create_dir_all(&data_dir).map_err(|e| {
        CliError::Execution(format!(
            "create Fabushi data directory {}: {e}",
            data_dir.display()
        ))
    })?;
    let workflows_root = data_dir.join("workflows");
    fs::create_dir_all(&workflows_root).map_err(|e| {
        CliError::Execution(format!(
            "create Fabushi workflows directory {}: {e}",
            workflows_root.display()
        ))
    })?;
    let state_db = Arc::new(
        FabushiStateDb::open(data_dir.join("fabushi_state.db"))
            .map_err(|e| CliError::Execution(format!("open FabushiStateDb: {e}")))?,
    );
    let mut wf_service = FabushiWorkflowService::new(state_db, workflows_root)
        .with_apps_root(installer.apps_root().to_path_buf())
        .with_default_surface(ExecutionSurface::Desktop)
        .with_secret_resolver(Arc::new(
            VaultWorkflowSecretResolver::open_default_os_keyring(),
        ));
    if let Ok(http) = SafeWorkflowHttpClient::default_client() {
        wf_service = wf_service.with_http_client(Arc::new(http));
    }
    sync_installed_plugin_automations(
        installer,
        &wf_service,
        app_id,
        &PluginAutomationSyncOptions::default(),
    )
    .map_err(CliError::Execution)
}

fn format_automation_sync_notice(report: &PluginAutomationSyncReport) -> Option<String> {
    let mut parts = Vec::new();
    if !report.registered_workflow_ids.is_empty() {
        parts.push(format!(
            "registered {} ({})",
            report.registered_workflow_ids.len(),
            report.registered_workflow_ids.join(", ")
        ));
    }
    if !report.updated_workflow_ids.is_empty() {
        parts.push(format!(
            "updated {} ({})",
            report.updated_workflow_ids.len(),
            report.updated_workflow_ids.join(", ")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(
            "Synced plugin automations for `{}`: {}",
            report.app_id,
            parts.join("; ")
        ))
    }
}

fn load_signing_key_hex(raw_or_path: &str) -> Result<String, CliError> {
    let p = Path::new(raw_or_path);
    if p.is_file() {
        fs::read_to_string(p)
            .map(|s| s.trim().to_string())
            .map_err(|e| CliError::Execution(format!("read signing key {}: {e}", p.display())))
    } else {
        Ok(raw_or_path.trim().to_string())
    }
}

pub(crate) fn build_verification_policy(
    public_key: Option<&str>,
    key_id: Option<&str>,
    allow_local_dev: bool,
    allow_community: bool,
) -> Result<FappVerificationPolicy, CliError> {
    let mut policy = FappVerificationPolicy::default()
        .allow_local_dev(allow_local_dev)
        .allow_self_signed_community(allow_community);

    // Trust built-in official flagship key so `pack-flagship` artifacts verify out of the box.
    let flagship_vk =
        verifying_key_from_hex(&flagship_builtin_public_key_hex()).map_err(map_pkg_err)?;
    policy = policy.with_trusted_key(FLAGSHIP_BUILTIN_KEY_ID, flagship_vk);

    if let Some(pk_hex) = public_key {
        let vk = verifying_key_from_hex(pk_hex).map_err(map_pkg_err)?;
        let kid = key_id.unwrap_or("custom-publisher-v1");
        policy = policy.with_trusted_key(kid, vk);
    }
    Ok(policy)
}

fn parse_trust_tier(raw: &str) -> Result<AppTrustTier, CliError> {
    match raw.trim() {
        "official" => Ok(AppTrustTier::Official),
        "verified" => Ok(AppTrustTier::Verified),
        "community" => Ok(AppTrustTier::Community),
        "localDev" | "local_dev" | "local-dev" => Ok(AppTrustTier::LocalDev),
        other => Err(CliError::Validation(format!(
            "Invalid trust tier '{other}' (expected: localDev|community|verified|official)"
        ))),
    }
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Reads an unsigned or previously signed `.fapp` archive for signing, verifying ZIP bounds,
/// symlink/zip-slip rules, `manifest.json`, and constant-time `integrity.sha256` against
/// every archive file (signature checks are deferred to strict post-sign verification).
pub(crate) fn read_and_check_archive_for_signing(
    raw_bytes: &[u8],
) -> Result<(FabushiAppManifestV1, BTreeMap<String, Vec<u8>>), CliError> {
    if raw_bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
        return Err(CliError::Validation(format!(
            "archive exceeds maximum compressed size ({} > {MAX_FAPP_COMPRESSED_BYTES})",
            raw_bytes.len()
        )));
    }
    let mut archive = ZipArchive::new(Cursor::new(raw_bytes))
        .map_err(|e| CliError::Validation(format!("invalid .fapp ZIP archive: {e}")))?;
    if archive.len() > MAX_FAPP_FILES {
        return Err(CliError::Validation(format!(
            "archive exceeds maximum file count ({} > {MAX_FAPP_FILES})",
            archive.len()
        )));
    }
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| CliError::Validation(format!("zip entry #{i}: {e}")))?;
        let raw_name = entry
            .name()
            .map_err(|e| CliError::Validation(format!("zip entry #{i} invalid name: {e}")))?
            .into_owned();
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(CliError::Validation(format!(
                    "symlink entry rejected in archive: {raw_name}"
                )));
            }
        }
        if entry.enclosed_name().is_none() {
            return Err(CliError::Validation(format!(
                "zip-slip path rejected in archive: {raw_name}"
            )));
        }
        if entry.is_dir() {
            continue;
        }
        let clean = validate_safe_archive_rel_path(&raw_name)
            .map_err(|r| CliError::Validation(format!("unsafe archive path '{raw_name}': {r}")))?;
        if files.contains_key(&clean) {
            return Err(CliError::Validation(format!(
                "duplicate archive entry '{clean}'"
            )));
        }
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take((MAX_FAPP_SINGLE_FILE_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| CliError::Validation(format!("read archive entry '{clean}': {e}")))?;
        if buf.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(CliError::Validation(format!(
                "entry '{clean}' exceeds single-file uncompressed limit"
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(buf.len());
        if total_uncompressed > MAX_FAPP_UNCOMPRESSED_BYTES {
            return Err(CliError::Validation(
                "archive exceeds total uncompressed size limit".to_string(),
            ));
        }
        files.insert(clean, buf);
    }

    let manifest_bytes = files
        .get(MANIFEST_PATH)
        .ok_or_else(|| CliError::Validation("missing manifest.json in package".into()))?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(manifest_bytes)
        .map_err(|e| CliError::Validation(format!("invalid manifest.json: {e}")))?;
    validate_manifest(&manifest).map_err(|e| CliError::Validation(e.to_string()))?;

    let integrity_bytes = files
        .get(INTEGRITY_PATH)
        .ok_or_else(|| CliError::Validation("missing integrity.sha256 in package".into()))?;
    let integrity_raw = std::str::from_utf8(integrity_bytes)
        .map_err(|_| CliError::Validation("integrity.sha256 must be valid UTF-8".into()))?;
    let mut declared: BTreeMap<String, String> = BTreeMap::new();
    for line in integrity_raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let (digest, path) = line
            .split_once("  ")
            .ok_or_else(|| CliError::Validation("malformed line in integrity.sha256".into()))?;
        let clean = validate_safe_archive_rel_path(path)
            .map_err(|r| CliError::Validation(format!("invalid integrity path '{path}': {r}")))?;
        if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH || declared.insert(clean, digest.to_string()).is_some() {
            return Err(CliError::Validation(
                "invalid or duplicate entry in integrity.sha256".into(),
            ));
        }
    }
    for (path, data) in &files {
        if path == INTEGRITY_PATH || path == SIGNATURE_PATH {
            continue;
        }
        let Some(expected) = declared.get(path) else {
            return Err(CliError::Validation(format!(
                "archive file '{path}' missing from integrity.sha256"
            )));
        };
        if !verify_bytes_sha256_ct(data, expected) {
            return Err(CliError::Validation(format!(
                "integrity.sha256 mismatch for '{path}' (tampered input package)"
            )));
        }
    }
    for path in declared.keys() {
        if !files.contains_key(path) {
            return Err(CliError::Validation(format!(
                "integrity.sha256 references missing file '{path}'"
            )));
        }
    }
    Ok((manifest, files))
}

fn collect_interactive_dir_entries(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), CliError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| CliError::Validation(format!("read dir '{}': {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CliError::Validation(format!("read dir entry: {e}")))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| CliError::Validation(format!("stat '{}': {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(CliError::Validation(format!(
                "symlinks are forbidden in interactive .fapp inputs: '{}'",
                path.display()
            )));
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_excluded_package_entry)
        {
            continue;
        }
        if meta.is_dir() {
            collect_interactive_dir_entries(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| CliError::Validation(e.to_string()))?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if matches!(
                rel_str.as_str(),
                MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
            ) {
                continue;
            }
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fapp"))
            {
                continue;
            }
            let clean = validate_safe_archive_rel_path(&rel_str)
                .map_err(|r| CliError::Validation(format!("unsafe path '{rel_str}': {r}")))?;
            if meta.len() as usize > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(CliError::Validation(format!(
                    "file '{clean}' exceeds single-file limit ({MAX_FAPP_SINGLE_FILE_BYTES} bytes)"
                )));
            }
            let bytes = fs::read(&path)
                .map_err(|e| CliError::Validation(format!("read '{}': {e}", path.display())))?;
            out.insert(clean, bytes);
        }
    }
    Ok(())
}

fn collect_interactive_input_files(
    input_path: &Path,
) -> Result<(String, BTreeMap<String, Vec<u8>>), CliError> {
    if input_path.is_file() {
        let html = fs::read_to_string(input_path).map_err(|e| {
            CliError::Validation(format!(
                "read HTML input '{}': {e}",
                input_path.display()
            ))
        })?;
        return Ok((html, BTreeMap::new()));
    }
    if !input_path.is_dir() {
        return Err(CliError::Validation(format!(
            "Input '{}' must be an HTML file or directory",
            input_path.display()
        )));
    }

    let mut raw_files = BTreeMap::new();
    collect_interactive_dir_entries(input_path, input_path, &mut raw_files)?;

    let entry_key = if raw_files.contains_key("ui/web/index.html") {
        "ui/web/index.html".to_string()
    } else if raw_files.contains_key("index.html") {
        "index.html".to_string()
    } else {
        raw_files
            .keys()
            .find(|k| k.ends_with(".html") || k.ends_with(".htm"))
            .cloned()
            .ok_or_else(|| {
                CliError::Validation(format!(
                    "No HTML entrypoint found in directory '{}' (expected ui/web/index.html or index.html)",
                    input_path.display()
                ))
            })?
    };

    let entry_bytes = raw_files.remove(&entry_key).ok_or_else(|| {
        CliError::Validation(format!("Missing HTML entrypoint '{entry_key}'"))
    })?;
    let html_content = String::from_utf8(entry_bytes).map_err(|_| {
        CliError::Validation(format!("HTML entrypoint '{entry_key}' must be valid UTF-8"))
    })?;

    let already_has_web_dir = entry_key.starts_with("ui/web/");
    let mut extra_files = BTreeMap::new();
    for (rel, bytes) in raw_files {
        let target_rel = if already_has_web_dir
            || rel.starts_with("ui/")
            || rel.starts_with("assets/")
            || rel.starts_with("skills/")
            || rel.starts_with("workflows/")
        {
            rel
        } else {
            format!("ui/web/{rel}")
        };
        if target_rel == "ui/web/index.html" {
            continue;
        }
        extra_files.insert(target_rel, bytes);
    }

    Ok((html_content, extra_files))
}

fn render(opts: &GlobalOptions, data: Value) -> Result<CliOutcome, CliError> {
    if opts.output_format == Some(OutputFormat::Text) {
        Ok(CliOutcome::ok(
            serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string()),
        ))
    } else {
        Ok(CliOutcome::ok(format_json(
            &ok_envelope(data),
            opts.pretty,
        )?))
    }
}

pub async fn execute_fapp_op(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    op: FappCliOp,
) -> Result<CliOutcome, CliError> {
    match op {
        FappCliOp::Init {
            dir,
            app_id,
            slug,
            name,
            version,
            trust_tier,
        } => {
            let root = PathBuf::from(&dir);
            let folder_slug = root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("my-app")
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string();
            let slug = slug.unwrap_or_else(|| {
                if folder_slug.is_empty() {
                    "my-app".to_string()
                } else {
                    folder_slug
                }
            });
            let id = app_id.unwrap_or_else(|| format!("com.example.{slug}"));
            let display_name = name.unwrap_or_else(|| slug.clone());
            let tier = parse_trust_tier(&trust_tier)?;

            let manifest = FabushiAppManifestV1 {
                schema: FABUSHI_APP_SCHEMA_V1.to_string(),
                id: id.clone(),
                slug: slug.clone(),
                name: display_name.clone(),
                version: version.clone(),
                description: format!("{display_name} — Fabushi installable Mini-App"),
                author: AppAuthorSpec {
                    name: "Fabushi Developer".to_string(),
                    url: None,
                    public_key_id: None,
                    creator_bot_user_id: None,
                },
                license: Some("Apache-2.0".to_string()),
                icon: None,
                icon_emoji: Some("✨".to_string()),
                category: "utilities".to_string(),
                trust_tier: tier,
                min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
                target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
                platforms: vec![
                    AppPlatform::Desktop,
                    AppPlatform::Ios,
                    AppPlatform::Android,
                    AppPlatform::Web,
                    AppPlatform::Extension,
                ],
                i18n: Default::default(),
                entry: AppEntrypointsSpec {
                    logic_wasm: None,
                    ui_schema: Some("ui/schema.json".to_string()),
                    web_dir: Some("ui/web".to_string()),
                    web_index: Some("ui/web/index.html".to_string()),
                    fallback_web_url: None,
                },
                capabilities: AppCapabilitiesSpec {
                    required: vec![
                        "identity.read".into(),
                        "storage.local".into(),
                        "ui.toast".into(),
                    ],
                    optional: vec!["storage.sync".into()],
                },
                network: AppNetworkPolicy::default(),
                contributions: AppContributions {
                    slash_commands: vec![SlashCommandContribution {
                        command: format!("/{slug}"),
                        description: format!("Open {display_name}"),
                        args_hint: None,
                        handler: format!("slash:{slug}"),
                    }],
                    ..AppContributions::default()
                },
                compat: None,
                distribution_kind: AppDistributionKind::FappBundle,
                hosted_web: None,
                listing: None,
                source_policy: None,
                monetization: None,
                interactive: None,
            };
            validate_manifest(&manifest).map_err(|e| CliError::Validation(e.to_string()))?;

            fs::create_dir_all(root.join("ui/web"))
                .and_then(|_| fs::create_dir_all(root.join("skills")))
                .map_err(|e| CliError::Execution(format!("create scaffold dirs: {e}")))?;
            let manifest_json = serde_json::to_string_pretty(&manifest)
                .map_err(|e| CliError::Execution(e.to_string()))?;
            fs::write(root.join("manifest.json"), format!("{manifest_json}\n"))
                .map_err(|e| CliError::Execution(e.to_string()))?;
            let ui_schema = json!({
                "title": display_name,
                "subtitle": format!("{id} · v{version}"),
                "widgets": [{ "id": "welcome", "kind": "Text", "label": "Status", "value": "Offline-ready Fabushi Mini-App" }]
            });
            fs::write(
                root.join("ui/schema.json"),
                format!("{}\n", serde_json::to_string_pretty(&ui_schema).unwrap()),
            )
            .map_err(|e| CliError::Execution(e.to_string()))?;
            let escaped_title = escape_html(&display_name);
            let index_html = format!(
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{escaped_title}</title></head><body><h1>{escaped_title}</h1></body></html>\n"
            );
            fs::write(root.join("ui/web/index.html"), index_html)
                .map_err(|e| CliError::Execution(e.to_string()))?;
            let skill_md =
                format!("# {display_name}\n\nStarter Fabushi Mini-App skill for `{id}`.\n");
            fs::write(root.join("skills/SKILL.md"), skill_md)
                .map_err(|e| CliError::Execution(e.to_string()))?;
            let git_commit = init_miniapp_git_repo(&root, &version).ok().flatten();

            render(
                opts,
                json!({
                    "initialized": true,
                    "dir": root.display().to_string(),
                    "appId": id,
                    "slug": slug,
                    "version": version,
                    "trustTier": trust_tier,
                    "gitCommit": git_commit
                }),
            )
        }
        FappCliOp::Pack {
            dir,
            out,
            key,
            key_id,
        } => {
            let root = PathBuf::from(&dir);
            let manifest_raw = fs::read_to_string(root.join("manifest.json")).map_err(|e| {
                CliError::Validation(format!("read {}/manifest.json: {e}", root.display()))
            })?;
            let manifest: FabushiAppManifestV1 = serde_json::from_str(&manifest_raw)
                .map_err(|e| CliError::Validation(format!("invalid manifest.json: {e}")))?;
            let mut builder = FappPackageBuilder::new(manifest.clone()).map_err(map_pkg_err)?;
            builder.add_directory(&root).map_err(map_pkg_err)?;

            let (bytes, signed_key_id, pub_hex) = if let Some(raw_key) = key {
                let hex_key = load_signing_key_hex(&raw_key)?;
                let sk = signing_key_from_hex(&hex_key).map_err(map_pkg_err)?;
                let kid = key_id.unwrap_or_else(|| "publisher-v1".to_string());
                let pub_key = hex::encode(sk.verifying_key().to_bytes());
                let b = builder.build_signed(&sk, &kid).map_err(map_pkg_err)?;
                (b, Some(kid), Some(pub_key))
            } else {
                (builder.build_unsigned().map_err(map_pkg_err)?, None, None)
            };

            let out_path = out.map(PathBuf::from).unwrap_or_else(|| {
                root.join(format!("{}-{}.zip", manifest.slug, manifest.version))
            });
            if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|e| CliError::Execution(e.to_string()))?;
            }
            fs::write(&out_path, &bytes).map_err(|e| CliError::Execution(e.to_string()))?;

            render(
                opts,
                json!({
                    "packed": true,
                    "path": out_path.display().to_string(),
                    "appId": manifest.id,
                    "version": manifest.version,
                    "sizeBytes": bytes.len(),
                    "sha256": sha256_hex(&bytes),
                    "signed": signed_key_id.is_some(),
                    "keyId": signed_key_id,
                    "publicKey": pub_hex
                }),
            )
        }
        FappCliOp::PackInteractive {
            input,
            app_id,
            name,
            slug,
            version,
            description,
            kind,
            category,
            author,
            controls_hint,
            attribution,
            cover,
            trust_tier,
            out,
            key,
            key_id,
        } => {
            let input_path = PathBuf::from(&input);
            if !input_path.exists() {
                return Err(CliError::Validation(format!(
                    "Input path '{}' does not exist",
                    input_path.display()
                )));
            }

            let asset_kind_override = match kind {
                Some(raw) => Some(InteractiveAssetKind::parse(&raw).ok_or_else(|| {
                    CliError::Validation(format!(
                        "Unsupported interactive asset kind '{raw}'. Expected one of: scene3d, game3d, game2d, animation2d, ui_plugin, web_game"
                    ))
                })?),
                None => None,
            };

            let derived_slug = slug.unwrap_or_else(|| {
                let tail = app_id.rsplit('.').next().unwrap_or(&app_id);
                let clean: String = tail
                    .trim()
                    .to_ascii_lowercase()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                let mut collapsed = String::new();
                for ch in clean.chars() {
                    if ch == '-' && collapsed.ends_with('-') {
                        continue;
                    }
                    collapsed.push(ch);
                }
                let trimmed = collapsed.trim_matches('-').to_string();
                if trimmed.is_empty() {
                    "interactive-app".to_string()
                } else {
                    trimmed
                }
            });

            let (html_content, extra_files) = collect_interactive_input_files(&input_path)?;

            let normalized_html = normalize_threejs_vendor_urls_for_fapp(&html_content);
            let cat_hint = category.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let mut interactive_spec = detect_interactive_spec_from_html(&normalized_html, cat_hint);
            if let Some(k) = asset_kind_override {
                interactive_spec.asset_kind = k;
            }
            if let Some(hint) = controls_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                interactive_spec.controls_hint = Some(hint.to_string());
            }
            if let Some(attr) = attribution
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                interactive_spec.source_attribution = Some(attr.to_string());
            }

            let cover_bytes = if let Some(ref cover_path_str) = cover {
                let cover_path = PathBuf::from(cover_path_str);
                let bytes = fs::read(&cover_path).map_err(|e| {
                    CliError::Validation(format!(
                        "read cover asset '{}': {e}",
                        cover_path.display()
                    ))
                })?;
                let ext = cover_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg"))
                    .unwrap_or_else(|| "png".to_string());
                interactive_spec.cover_asset = Some(format!("assets/cover.{ext}"));
                Some(bytes)
            } else {
                None
            };

            let signing = if let Some(raw_key) = key {
                let hex_key = load_signing_key_hex(&raw_key)?;
                Some(InteractiveSigningConfig {
                    signing_key_hex: Some(hex_key),
                    key_id: key_id.unwrap_or_else(|| "publisher-v1".to_string()),
                })
            } else {
                None
            };

            let parsed_trust_tier = match trust_tier.as_deref() {
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    "official" => AppTrustTier::Official,
                    "verified" => AppTrustTier::Verified,
                    "community" => AppTrustTier::Community,
                    "localdev" | "local_dev" | "local-dev" => AppTrustTier::LocalDev,
                    other => {
                        return Err(CliError::Validation(format!(
                            "Unsupported trust tier '{other}' (expected: localDev, community, verified, official)"
                        )));
                    }
                },
                None => {
                    if signing.is_some() {
                        AppTrustTier::Community
                    } else {
                        AppTrustTier::LocalDev
                    }
                }
            };

            let resolved_category = category
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(normalize_miniapp_category)
                .unwrap_or_else(|| {
                    if interactive_spec.asset_kind.is_game() {
                        "game".to_string()
                    } else if interactive_spec.asset_kind.is_3d()
                        || interactive_spec.asset_kind == InteractiveAssetKind::Animation2d
                    {
                        "entertainment".to_string()
                    } else {
                        "productivity".to_string()
                    }
                });

            let resolved_desc = description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{name} — interactive {} packaged for Fabushi Plugin Market & Swipe Feed",
                        interactive_spec.asset_kind.as_str()
                    )
                });

            let pkg_input = InteractivePackageInput {
                app_id: app_id.clone(),
                slug: derived_slug.clone(),
                name: name.clone(),
                version: version.clone(),
                description: resolved_desc,
                category: resolved_category,
                author_name: author.unwrap_or_else(|| "Fabushi Creator".to_string()),
                trust_tier: parsed_trust_tier,
                source_track: AppSourceTrack::SdkUploaded,
                html_content: normalized_html,
                cover_png: cover_bytes,
                extra_files,
                asset_kind_override,
                interactive_override: Some(interactive_spec),
                source_attribution: attribution,
                normalize_threejs_vendor: true,
                signing,
                ..InteractivePackageInput::default()
            };

            let built = build_interactive_fapp_package(&pkg_input)
                .map_err(CliError::Validation)?;

            let out_path = out
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(format!("{derived_slug}-{version}.fapp")));
            if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|e| CliError::Execution(e.to_string()))?;
            }
            fs::write(&out_path, &built.fapp_bytes)
                .map_err(|e| CliError::Execution(e.to_string()))?;

            render(
                opts,
                json!({
                    "packed": true,
                    "interactivePackage": true,
                    "path": out_path.display().to_string(),
                    "appId": built.manifest.id,
                    "slug": built.manifest.slug,
                    "name": built.manifest.name,
                    "version": built.manifest.version,
                    "category": built.manifest.category,
                    "trustTier": built.manifest.trust_tier.as_str(),
                    "sizeBytes": built.fapp_bytes.len(),
                    "sha256": built.package_sha256,
                    "signed": built.key_id.is_some(),
                    "keyId": built.key_id,
                    "publicKey": built.public_key_hex,
                    "interactive": built.interactive,
                }),
            )
        }
        FappCliOp::Sign {
            package,
            out,
            key,
            key_id,
            generate_key,
            save_key,
        } => {
            let pkg_path = PathBuf::from(&package);
            let raw_bytes = fs::read(&pkg_path).map_err(|e| {
                CliError::Validation(format!("read package {}: {e}", pkg_path.display()))
            })?;
            let (manifest, files) = read_and_check_archive_for_signing(&raw_bytes)?;

            let sk = if let Some(raw_key) = key {
                let hex_key = load_signing_key_hex(&raw_key)?;
                signing_key_from_hex(&hex_key).map_err(map_pkg_err)?
            } else if generate_key {
                let (sk, _) = generate_ed25519_keypair().map_err(map_pkg_err)?;
                if let Some(ref save_path) = save_key {
                    let sp = PathBuf::from(save_path);
                    if let Some(parent) = sp.parent().filter(|p| !p.as_os_str().is_empty()) {
                        fs::create_dir_all(parent)
                            .map_err(|e| CliError::Execution(e.to_string()))?;
                    }
                    fs::write(&sp, format!("{}\n", hex::encode(sk.to_bytes())))
                        .map_err(|e| CliError::Execution(e.to_string()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&sp, fs::Permissions::from_mode(0o600));
                    }
                }
                sk
            } else {
                return Err(CliError::Usage(
                    "'app sign' requires --key <hex-or-file> or --generate-key".into(),
                ));
            };

            let kid = key_id.unwrap_or_else(|| "publisher-v1".to_string());
            let mut builder = FappPackageBuilder::new(manifest.clone()).map_err(map_pkg_err)?;
            for (path, data) in &files {
                if matches!(
                    path.as_str(),
                    MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
                ) {
                    continue;
                }
                builder.add_file(path, data.clone()).map_err(map_pkg_err)?;
            }
            let signed_bytes = builder.build_signed(&sk, &kid).map_err(map_pkg_err)?;

            // Fail-closed: run full fabushi_harness verification (WASM, workflows, SKILL.md,
            // HTML static scan, constant-time integrity, AND Ed25519 signature) before writing!
            let post_sign_policy =
                FappVerificationPolicy::default().with_trusted_key(&kid, sk.verifying_key());
            inspect_and_verify_fapp(&signed_bytes, &post_sign_policy).map_err(map_pkg_err)?;

            let out_path = out.map(PathBuf::from).unwrap_or(pkg_path);
            fs::write(&out_path, &signed_bytes).map_err(|e| CliError::Execution(e.to_string()))?;

            render(
                opts,
                json!({
                    "signed": true,
                    "path": out_path.display().to_string(),
                    "appId": manifest.id,
                    "version": manifest.version,
                    "keyId": kid,
                    "publicKey": hex::encode(sk.verifying_key().to_bytes()),
                    "savedKeyPath": save_key,
                    "sha256": sha256_hex(&signed_bytes)
                }),
            )
        }
        FappCliOp::Verify {
            package,
            public_key,
            key_id,
            allow_local_dev,
            allow_community,
        } => {
            let bytes = fs::read(&package)
                .map_err(|e| CliError::Validation(format!("read package {package}: {e}")))?;
            let policy = build_verification_policy(
                public_key.as_deref(),
                key_id.as_deref(),
                allow_local_dev,
                allow_community,
            )?;
            let extracted =
                extract_standard_archive(&bytes, Some(&package)).map_err(map_pkg_err)?;
            if extracted.had_integrity_or_signature {
                let verified = inspect_and_verify_fapp(&bytes, &policy).map_err(map_pkg_err)?;
                let eff_sp = fabushi_harness::apps::resolve_effective_source_policy(
                    &verified.manifest,
                );
                render(
                    opts,
                    json!({
                        "verified": true,
                        "appId": verified.manifest.id,
                        "slug": verified.manifest.slug,
                        "name": verified.manifest.name,
                        "version": verified.manifest.version,
                        "trustTier": verified.manifest.trust_tier,
                        "license": eff_sp.license,
                        "effectiveSourcePolicy": eff_sp,
                        "monetization": verified.manifest.monetization,
                        "verifiedKeyId": verified.verified_key_id,
                        "fileCount": verified.files.len(),
                        "sha256": verified.package_sha256,
                        "securityPassed": verified.security_scan.passed,
                        "findingsCount": verified.security_scan.findings.len(),
                        "sourceFormat": extracted.format.as_str()
                    }),
                )
            } else {
                let normalized = normalize_plugin_archive_for_local_install(
                    &bytes,
                    Some(&package),
                    &policy,
                )
                .map_err(map_pkg_err)?;
                let verified = &normalized.verified;
                let eff_sp = fabushi_harness::apps::resolve_effective_source_policy(
                    &verified.manifest,
                );
                render(
                    opts,
                    json!({
                        "verified": true,
                        "appId": verified.manifest.id,
                        "slug": verified.manifest.slug,
                        "name": verified.manifest.name,
                        "version": verified.manifest.version,
                        "trustTier": verified.manifest.trust_tier,
                        "license": eff_sp.license,
                        "effectiveSourcePolicy": eff_sp,
                        "monetization": verified.manifest.monetization,
                        "verifiedKeyId": verified.verified_key_id,
                        "fileCount": verified.files.len(),
                        "sha256": verified.package_sha256,
                        "securityPassed": verified.security_scan.passed,
                        "findingsCount": verified.security_scan.findings.len(),
                        "sourceFormat": normalized.source_format.as_str(),
                        "packageKind": normalized.package_kind.as_str(),
                        "skillsCount": normalized.discovered_skills.len(),
                        "mcpServersCount": normalized.discovered_mcp_servers.len(),
                        "hooksCount": normalized.discovered_hooks.len(),
                        "autoGeneratedManifest": normalized.auto_generated_manifest
                    }),
                )
            }
        }
        FappCliOp::Install {
            package,
            apps_dir,
            public_key,
            key_id,
            allow_local_dev,
            allow_community,
            approve_diff,
            pin,
        } => {
            let bytes = fs::read(&package)
                .map_err(|e| CliError::Validation(format!("read package {package}: {e}")))?;
            let policy = build_verification_policy(
                public_key.as_deref(),
                key_id.as_deref(),
                allow_local_dev,
                allow_community,
            )?;
            let installer = open_installer(apps_dir.as_deref())?;
            let install_opts = InstallOptions {
                approved_permission_diff: approve_diff,
                pin_nav_rail: pin,
                ..InstallOptions::default()
            };
            let extracted =
                extract_standard_archive(&bytes, Some(&package)).map_err(map_pkg_err)?;
            let (outcome, mut val) = if extracted.had_integrity_or_signature {
                let outcome = installer
                    .install_from_bytes(&bytes, &policy, &install_opts)
                    .map_err(map_inst_err)?;
                let val = serde_json::to_value(&outcome)
                    .map_err(|e| CliError::Execution(e.to_string()))?;
                (outcome, val)
            } else {
                let (outcome, normalized) = installer
                    .install_standard_archive(&bytes, Some(&package), &policy, &install_opts)
                    .map_err(map_inst_err)?;
                let mut val = serde_json::to_value(&outcome)
                    .map_err(|e| CliError::Execution(e.to_string()))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "sourceFormat".to_string(),
                        json!(normalized.source_format.as_str()),
                    );
                    obj.insert(
                        "packageKind".to_string(),
                        json!(normalized.package_kind.as_str()),
                    );
                    obj.insert(
                        "discoveredSkills".to_string(),
                        json!(
                            normalized
                                .discovered_skills
                                .iter()
                                .map(|s| s.slug.as_str())
                                .collect::<Vec<_>>()
                        ),
                    );
                    obj.insert(
                        "discoveredMcpServers".to_string(),
                        json!(
                            normalized
                                .discovered_mcp_servers
                                .iter()
                                .map(|m| m.name.as_str())
                                .collect::<Vec<_>>()
                        ),
                    );
                }
                (outcome, val)
            };

            let mut sync_notice: Option<String> = None;
            if installed_record_has_automations_or_scripts(&outcome.record) {
                let sync_report = sync_cli_installed_plugin_automations(
                    &installer,
                    apps_dir.as_deref(),
                    &outcome.record.app_id,
                )?;
                sync_notice = format_automation_sync_notice(&sync_report);
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "automationSync".to_string(),
                        serde_json::to_value(&sync_report)
                            .map_err(|e| CliError::Execution(e.to_string()))?,
                    );
                    if let Some(ref notice) = sync_notice {
                        obj.insert("automationSyncNotice".to_string(), json!(notice));
                    }
                }
            }

            if opts.output_format == Some(OutputFormat::Text) {
                let pretty = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                match sync_notice {
                    Some(notice) => Ok(CliOutcome::ok(format!("{notice}\n{pretty}"))),
                    None => Ok(CliOutcome::ok(pretty)),
                }
            } else {
                render(opts, val)
            }
        }
        FappCliOp::List { apps_dir } => {
            let installer = open_installer(apps_dir.as_deref())?;
            let records = installer.list_installed();
            let items: Vec<Value> = records
                .iter()
                .map(|r| {
                    json!({
                        "appId": r.app_id,
                        "slug": r.slug,
                        "name": r.name,
                        "version": r.version,
                        "previousVersion": r.previous_version,
                        "activeSlot": r.active_slot,
                        "status": r.status,
                        "trustTier": r.trust_tier,
                        "verifiedKeyId": r.verified_key_id,
                        "grantedCapabilities": r.granted_capabilities
                    })
                })
                .collect();
            render(opts, json!({ "count": items.len(), "apps": items }))
        }
        FappCliOp::Info { app_id, apps_dir } => {
            let installer = open_installer(apps_dir.as_deref())?;
            let rec = installer.get_installed(&app_id).ok_or_else(|| {
                CliError::UnknownCommand(format!("Installed app '{app_id}' not found"))
            })?;
            render(
                opts,
                serde_json::to_value(&rec).map_err(|e| CliError::Execution(e.to_string()))?,
            )
        }
        FappCliOp::Tools { app_id, apps_dir } => {
            let installer = Arc::new(open_installer(apps_dir.as_deref())?);
            let rec = installer.get_installed(&app_id).ok_or_else(|| {
                CliError::UnknownCommand(format!("Installed app '{app_id}' not found"))
            })?;
            let storage_path = installer.apps_root().join("app_storage.sqlite3");
            let storage = Arc::new(
                AppStorageStore::open(&storage_path, "fabushi-cli")
                    .map_err(|e| CliError::Execution(format!("open app storage: {e}")))?,
            );
            let dispatcher = HostBridgeDispatcher::new(
                Arc::clone(&installer),
                storage,
                AppPlatform::Desktop,
            );
            let declared_tools: Vec<Value> = rec
                .manifest
                .contributions
                .ai_tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "riskLevel": t.risk_level,
                        "requiresApproval": t.requires_approval,
                        "requiresUi": t.requires_ui,
                        "executionMode": t.effective_execution_mode().as_str(),
                        "headlessEligible": dispatcher.can_invoke_tool_headlessly(&app_id, &t.name),
                        "inputSchema": t.input_schema,
                    })
                })
                .collect();

            let wasm_reported = if rec.manifest.entry.logic_wasm.is_some()
                && rec.status == InstalledAppStatus::Active
            {
                match dispatcher.list_headless_tools(&app_id) {
                    HeadlessWasmOutcome::Executed(exec) => Some(exec.result),
                    _ => None,
                }
            } else {
                None
            };

            render(
                opts,
                json!({
                    "appId": rec.app_id,
                    "version": rec.version,
                    "status": rec.status,
                    "hasLogicWasm": rec.manifest.entry.logic_wasm.is_some(),
                    "logicWasm": rec.manifest.entry.logic_wasm,
                    "count": declared_tools.len(),
                    "tools": declared_tools,
                    "wasmReportedTools": wasm_reported,
                }),
            )
        }
        FappCliOp::Call {
            app_id,
            tool,
            args_json,
            files,
            apps_dir,
        } => {
            let mut raw_args: Value = match args_json.as_deref() {
                Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
                    .map_err(|e| CliError::Validation(format!("Invalid --args JSON: {e}")))?,
                _ => json!({}),
            };
            let Some(arg_map) = raw_args.as_object_mut() else {
                return Err(CliError::Validation(
                    "--args must decode to a JSON object".into(),
                ));
            };
            if !files.is_empty() {
                if files.len() == 1
                    && !arg_map.contains_key("file_path")
                    && !arg_map.contains_key("filePath")
                    && !arg_map.contains_key("files")
                {
                    arg_map.insert("file_path".to_string(), Value::String(files[0].clone()));
                } else {
                    let existing = arg_map
                        .entry("files".to_string())
                        .or_insert_with(|| Value::Array(Vec::new()));
                    let Some(arr) = existing.as_array_mut() else {
                        return Err(CliError::Validation(
                            "--args field 'files' must be an array when combined with --file".into(),
                        ));
                    };
                    for path in &files {
                        arr.push(Value::String(path.clone()));
                    }
                }
            }

            let installer = Arc::new(open_installer(apps_dir.as_deref())?);
            if installer.get_installed(&app_id).is_none() {
                return Err(CliError::UnknownCommand(format!(
                    "Installed app '{app_id}' not found"
                )));
            }
            let storage_path = installer.apps_root().join("app_storage.sqlite3");
            let storage = Arc::new(
                AppStorageStore::open(&storage_path, "fabushi-cli")
                    .map_err(|e| CliError::Execution(format!("open app storage: {e}")))?,
            );
            let dispatcher = HostBridgeDispatcher::new(
                Arc::clone(&installer),
                storage,
                AppPlatform::Desktop,
            );

            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let mut file_policy = WebMcpFileResolutionPolicy::for_workspace(cwd);
            file_policy.allow_external_paths = true;
            file_policy.max_file_bytes = DEFAULT_HEADLESS_MAX_FILE_BYTES;

            let staged = resolve_webmcp_file_arguments_staged(&raw_args, &file_policy)
                .map_err(CliError::Validation)?;

            match dispatcher.invoke_headless_tool(
                &app_id,
                &tool,
                staged.sanitized_args,
                staged.staged_files,
            ) {
                HeadlessWasmOutcome::Executed(exec) => render(
                    opts,
                    json!({
                        "executed": true,
                        "mode": "headless_wasm",
                        "appId": app_id,
                        "tool": tool,
                        "result": exec.result,
                        "stateMutated": exec.state_mutated,
                        "mutatedKeys": exec.mutated_keys,
                        "emittedEvents": exec.emitted_events,
                        "fuelConsumed": exec.fuel_consumed,
                        "bytesReadFromFiles": exec.bytes_read_from_files,
                        "stateSummary": exec.state_summary,
                    }),
                ),
                HeadlessWasmOutcome::FallbackToWebMcp { reason, detail } => {
                    Err(CliError::Execution(format!(
                        "Tool '{tool}' on '{app_id}' cannot run headlessly ({reason:?}): {detail}"
                    )))
                }
                HeadlessWasmOutcome::ToolError(err) => Err(CliError::Execution(format!(
                    "Tool '{tool}' on '{app_id}' returned error: {err}"
                ))),
                HeadlessWasmOutcome::SandboxFault(fault) => Err(CliError::Execution(format!(
                    "WASM sandbox fault running '{tool}' on '{app_id}': {fault}"
                ))),
            }
        }
        FappCliOp::Rollback { app_id, apps_dir } => {
            let installer = open_installer(apps_dir.as_deref())?;
            let rolled = installer.rollback(&app_id).map_err(map_inst_err)?;
            render(
                opts,
                json!({
                    "rolledBack": true,
                    "appId": rolled.app_id,
                    "version": rolled.version,
                    "activeSlot": rolled.active_slot,
                    "previousVersion": rolled.previous_version,
                    "status": rolled.status
                }),
            )
        }
        FappCliOp::Uninstall {
            app_id,
            apps_dir,
            purge_data,
        } => {
            let installer = open_installer(apps_dir.as_deref())?;
            let removed = installer
                .uninstall(&app_id, purge_data)
                .map_err(map_inst_err)?;
            if !removed {
                return Err(CliError::UnknownCommand(format!(
                    "Installed app '{app_id}' not found"
                )));
            }
            render(
                opts,
                json!({
                    "uninstalled": true,
                    "appId": app_id,
                    "purgedData": purge_data
                }),
            )
        }
        FappCliOp::PackFlagship {
            out,
            key,
            key_id,
            unsigned,
        } => {
            let (bytes, resolved_kid, resolved_pub) = if unsigned {
                (
                    build_flagship_fapp_bytes_unsigned().map_err(CliError::Execution)?,
                    None,
                    None,
                )
            } else if let Some(raw_key) = key {
                let hex_key = load_signing_key_hex(&raw_key)?;
                let sk = signing_key_from_hex(&hex_key).map_err(map_pkg_err)?;
                let seed = sk.to_bytes();
                let kid = key_id.unwrap_or_else(|| FLAGSHIP_BUILTIN_KEY_ID.to_string());
                let pub_hex = hex::encode(sk.verifying_key().to_bytes());
                let b =
                    build_flagship_fapp_bytes_signed(&seed, &kid, FLAGSHIP_DEFAULT_SIGNED_AT)
                        .map_err(CliError::Execution)?;
                (b, Some(kid), Some(pub_hex))
            } else {
                (
                    build_flagship_fapp_bytes().map_err(CliError::Execution)?,
                    Some(FLAGSHIP_BUILTIN_KEY_ID.to_string()),
                    Some(flagship_builtin_public_key_hex()),
                )
            };

            // Fail-closed self-verification through fabushi_harness::apps before writing artifact.
            let verify_policy = build_verification_policy(
                resolved_pub.as_deref(),
                resolved_kid.as_deref(),
                unsigned,
                false,
            )?;
            let verified = if unsigned {
                let mut p = verify_policy;
                p.allow_unsigned_local_dev = true;
                inspect_and_verify_fapp(&bytes, &p).ok()
            } else {
                Some(inspect_and_verify_fapp(&bytes, &verify_policy).map_err(map_pkg_err)?)
            };

            let out_path = out.map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from(format!("{FLAGSHIP_APP_ID}-{FLAGSHIP_APP_VERSION}.zip"))
            });
            if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|e| CliError::Execution(e.to_string()))?;
            }
            fs::write(&out_path, &bytes).map_err(|e| CliError::Execution(e.to_string()))?;

            render(
                opts,
                json!({
                    "packed": true,
                    "flagship": true,
                    "path": out_path.display().to_string(),
                    "appId": FLAGSHIP_APP_ID,
                    "version": FLAGSHIP_APP_VERSION,
                    "sizeBytes": bytes.len(),
                    "sha256": sha256_hex(&bytes),
                    "signed": !unsigned,
                    "keyId": resolved_kid,
                    "publicKey": resolved_pub,
                    "verified": verified.is_some()
                }),
            )
        }
        store_op @ (FappCliOp::InspectUrl { .. }
        | FappCliOp::Preflight { .. }
        | FappCliOp::Publish { .. }
        | FappCliOp::Submissions
        | FappCliOp::Unpublish { .. }
        | FappCliOp::Republish { .. }
        | FappCliOp::DomainChallenge { .. }
        | FappCliOp::DomainVerify { .. }
        | FappCliOp::Domains
        | FappCliOp::ReviewQueue { .. }
        | FappCliOp::ReviewDecision { .. }
        | FappCliOp::Shortcuts { .. }) => {
            crate::app_store_commands::execute_app_store_op(opts, backend, store_op).await
        }
        repo_op @ (FappCliOp::Pull { .. }
        | FappCliOp::Push { .. }
        | FappCliOp::History { .. }
        | FappCliOp::Diff { .. }
        | FappCliOp::Revert { .. }
        | FappCliOp::Bump { .. }
        | FappCliOp::Channel { .. }
        | FappCliOp::Fork { .. }
        | FappCliOp::GithubInit { .. }
        | FappCliOp::KeySync { .. }) => {
            crate::app_repo_commands::execute_app_repo_op(opts, backend, repo_op).await
        }
    }
}

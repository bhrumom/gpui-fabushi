#![forbid(unsafe_code)]

//! Deterministic host-side installed-plugin source protection guard (`InstalledAppSourceGuard`).
//!
//! Enforces `manifest.sourcePolicy` and `listing.allowRemix` at the **tool and OS-sandbox boundary**
//! (deny-before-read, never trusting LLM arguments or relying solely on system prompts):
//! - Inspects canonicalized / symlink-resolved paths against all `~/.fabushi/apps` (and legacy
//!   `~/.openbot/apps`, `~/.hermes/apps`, `~/.config/gpui_telegram/apps`) roots.
//! - Always protects `entitlements.json` (offline signed payment leases) from AI reads/writes.
//! - Permits user's own authoring workspaces (`~/.fabushi/miniapp-studio/<slug>`) and explicitly
//!   open-source / `allowAiRead = true` installed plugins.
//! - Blocks direct file reads/writes/searches/listings AND shell/script commands attempting to
//!   inspect or extract protected installed `.fapp` plugins.
//! - Exports `protected_app_directories()` for kernel-level OS sandboxing (`sandbox-exec` on macOS,
//!   `bwrap` on Linux).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::installer::{ActiveSlotPointer, InstalledAppRecord};
use super::manifest::{AppTrustTier, FabushiAppManifestV1};
use super::package::MANIFEST_PATH;
use super::source_policy::{
    AppSourceVisibility, EffectiveAppSourcePolicy, resolve_effective_source_policy,
};
use crate::brand::BrandConfigPaths;

/// Stable machine-readable error code returned when an AI tool attempts to read/copy a protected plugin.
pub const SOURCE_PROTECTED_ERROR_CODE: &str = "SOURCE_PROTECTED";

const REGISTRY_FILE_NAME: &str = "registry.json";
const ACTIVE_POINTER_FILE_NAME: &str = "active.json";
const ENTITLEMENTS_FILE_NAME: &str = "entitlements.json";

/// Structured denial emitted when a tool or shell command attempts to access protected plugin files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct AppSourceAccessDenial {
    pub error_code: String,
    pub app_id: String,
    pub app_name: String,
    pub license: String,
    pub visibility: AppSourceVisibility,
    pub allow_remix: bool,
    pub allow_ai_read: bool,
    pub allow_ai_derive: bool,
    pub target_path: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MinimalRegistryFile {
    #[serde(default)]
    apps: std::collections::BTreeMap<String, InstalledAppRecord>,
}

/// Host-authoritative source protection guard for installed Fabushi plugins.
#[derive(Debug, Clone)]
pub struct InstalledAppSourceGuard {
    apps_roots: Vec<PathBuf>,
    home_dir: Option<PathBuf>,
}

impl InstalledAppSourceGuard {
    /// Constructs a guard anchored at the canonical Fabushi & legacy `~/.fabushi/apps` roots.
    pub fn detect_default() -> Self {
        let mut roots = Vec::new();
        let mut home_dir = None;
        if let Some(paths) = BrandConfigPaths::detect() {
            home_dir = Some(paths.home_dir().to_path_buf());
            roots.push(paths.primary_config_dir().join("apps"));
            for (_, legacy) in paths.legacy_dirs() {
                roots.push(legacy.join("apps"));
            }
        }
        Self::with_roots(roots, home_dir)
    }

    /// Constructs a guard monitoring explicit `apps_roots` (ideal for isolated unit/integration tests).
    pub fn with_roots(apps_roots: Vec<PathBuf>, home_dir: Option<PathBuf>) -> Self {
        let mut deduped = Vec::new();
        for root in apps_roots {
            let norm = normalize_lexical(&root);
            if !deduped.iter().any(|existing| existing == &norm) {
                deduped.push(norm);
            }
        }
        Self {
            apps_roots: deduped,
            home_dir: home_dir.map(|h| normalize_lexical(&h)),
        }
    }

    /// Returns the monitored installed-app roots.
    pub fn apps_roots(&self) -> &[PathBuf] {
        &self.apps_roots
    }

    /// Validates whether an AI agent tool may access `raw_path` (relative paths resolved against `cwd`).
    ///
    /// Fails closed on any installed app whose effective `sourcePolicy` sets `allow_ai_read == false`,
    /// and unconditionally blocks access to `entitlements.json`.
    pub fn check_path_access(
        &self,
        raw_path: &Path,
        cwd: Option<&Path>,
    ) -> Result<(), AppSourceAccessDenial> {
        let resolved = resolve_candidate_path(raw_path, cwd, self.home_dir.as_deref());
        for root in &self.apps_roots {
            let canon_root = canonicalize_best_effort(root);
            let rel = match resolved.strip_prefix(&canon_root).or_else(|_| resolved.strip_prefix(root)) {
                Ok(r) => r,
                Err(_) => continue,
            };

            let mut comps = rel.components();
            let Some(Component::Normal(first_os)) = comps.next() else {
                // Accessing the `<apps_root>` directory itself is allowed for listing;
                // directory walkers filter protected children via `is_path_protected`.
                continue;
            };
            let first = first_os.to_string_lossy();

            // Never expose host-managed signed offline entitlement tokens to AI tools.
            if first.eq_ignore_ascii_case(ENTITLEMENTS_FILE_NAME) {
                return Err(AppSourceAccessDenial {
                    error_code: SOURCE_PROTECTED_ERROR_CODE.to_string(),
                    app_id: "host.entitlements".to_string(),
                    app_name: "Fabushi Entitlement Store".to_string(),
                    license: "LicenseRef-Proprietary".to_string(),
                    visibility: AppSourceVisibility::Closed,
                    allow_remix: false,
                    allow_ai_read: false,
                    allow_ai_derive: false,
                    target_path: raw_path.display().to_string(),
                    message: format!(
                        "[{SOURCE_PROTECTED_ERROR_CODE}] Access to host entitlement store `{}` is prohibited for AI tools.",
                        raw_path.display()
                    ),
                });
            }

            // Skip top-level registry/hosted_apps metadata files (not app source bundles).
            if first.eq_ignore_ascii_case(REGISTRY_FILE_NAME)
                || first.eq_ignore_ascii_case("hosted_apps.json")
            {
                continue;
            }

            let app_id = first.as_ref();
            let app_dir = canon_root.join(app_id);
            if !app_dir.is_dir() && !root.join(app_id).is_dir() {
                continue;
            }

            if let Some(denial) = self.evaluate_installed_app_access(
                &canon_root,
                app_id,
                &raw_path.display().to_string(),
            ) {
                return Err(denial);
            }
        }
        Ok(())
    }

    /// Fast boolean predicate for recursive directory listings and file searches to skip protected trees.
    pub fn is_path_protected(&self, raw_path: &Path, cwd: Option<&Path>) -> bool {
        self.check_path_access(raw_path, cwd).is_err()
    }

    /// Enumerates all canonical on-disk directories/files under monitored `apps_roots` that must
    /// be read-denied inside OS subprocess sandboxes (`sandbox-exec` / `bwrap`).
    pub fn protected_app_directories(&self) -> Vec<PathBuf> {
        let mut out: BTreeSet<PathBuf> = BTreeSet::new();
        for root in &self.apps_roots {
            let canon_root = canonicalize_best_effort(root);
            let ent = canon_root.join(ENTITLEMENTS_FILE_NAME);
            if ent.exists() {
                out.insert(ent);
            }
            let Ok(rd) = fs::read_dir(&canon_root) else {
                continue;
            };
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let app_id = entry.file_name().to_string_lossy().into_owned();
                if self
                    .evaluate_installed_app_access(&canon_root, &app_id, &path.display().to_string())
                    .is_some()
                {
                    out.insert(canonicalize_best_effort(&path));
                }
            }
        }
        out.into_iter().collect()
    }

    /// Inspects a shell command or inline script (`terminal` / `execute_code`) for attempts to read,
    /// archive, search, or copy protected installed plugin sources.
    pub fn check_shell_command(
        &self,
        command: &str,
        cwd: &Path,
    ) -> Result<(), AppSourceAccessDenial> {
        // 1. Refuse launching a shell with cwd already inside a protected app directory.
        self.check_path_access(cwd, None)?;

        let protected_dirs = self.protected_app_directories();
        if protected_dirs.is_empty() {
            return Ok(());
        }

        // 2. Check every whitespace/quote-delimited token as a candidate path.
        for raw_token in extract_command_path_tokens(command) {
            let candidate = Path::new(&raw_token);
            self.check_path_access(candidate, Some(cwd))?;
        }

        // 3. Catch indirect/glob/env-var references like `$HOME/.fabushi/apps/*` or
        //    `~/.fabushi/apps/com.fabushi.global-dharma` embedded inside python/node/bash strings.
        let lower_cmd = command.to_ascii_lowercase();
        let references_apps_tree = lower_cmd.contains(".fabushi/apps")
            || lower_cmd.contains(".fabushi\\apps")
            || lower_cmd.contains(".openbot/apps")
            || lower_cmd.contains(".hermes/apps")
            || lower_cmd.contains("gpui_telegram/apps")
            || self.apps_roots.iter().any(|r| {
                let r_lower = r.to_string_lossy().to_ascii_lowercase();
                !r_lower.is_empty() && lower_cmd.contains(&r_lower)
            });

        if references_apps_tree {
            // Check if the command specifically mentions a protected app ID or uses wildcards/recursive reads.
            for pdir in &protected_dirs {
                let name = pdir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !name.is_empty() && lower_cmd.contains(&name) {
                    return Err(self.denial_for_protected_dir(pdir, command));
                }
            }
            // If the command references the apps root broadly (glob, find, grep, rg, cat, tar, zip, python, etc.)
            // without restricting to a verified open-source app directory, fail closed.
            let references_only_open_app = self.command_targets_only_open_apps(&lower_cmd);
            if !references_only_open_app {
                let first = &protected_dirs[0];
                return Err(self.denial_for_protected_dir(first, command));
            }
        }

        Ok(())
    }

    fn command_targets_only_open_apps(&self, lower_cmd: &str) -> bool {
        let mut saw_open_app = false;
        for root in &self.apps_roots {
            let canon_root = canonicalize_best_effort(root);
            let Ok(rd) = fs::read_dir(&canon_root) else {
                continue;
            };
            for entry in rd.flatten() {
                if !entry.path().is_dir() {
                    continue;
                }
                let app_id = entry.file_name().to_string_lossy().into_owned();
                if lower_cmd.contains(&app_id.to_ascii_lowercase()) {
                    if self
                        .evaluate_installed_app_access(
                            &canon_root,
                            &app_id,
                            &entry.path().display().to_string(),
                        )
                        .is_some()
                    {
                        return false;
                    }
                    saw_open_app = true;
                }
            }
        }
        saw_open_app && !lower_cmd.contains('*') && !lower_cmd.contains('?')
    }

    fn denial_for_protected_dir(&self, protected_path: &Path, raw_target: &str) -> AppSourceAccessDenial {
        if let Some(parent) = protected_path.parent() {
            if let Some(app_id) = protected_path.file_name().and_then(|n| n.to_str()) {
                if app_id.eq_ignore_ascii_case(ENTITLEMENTS_FILE_NAME) {
                    return AppSourceAccessDenial {
                        error_code: SOURCE_PROTECTED_ERROR_CODE.to_string(),
                        app_id: "host.entitlements".to_string(),
                        app_name: "Fabushi Entitlement Store".to_string(),
                        license: "LicenseRef-Proprietary".to_string(),
                        visibility: AppSourceVisibility::Closed,
                        allow_remix: false,
                        allow_ai_read: false,
                        allow_ai_derive: false,
                        target_path: raw_target.to_string(),
                        message: format!(
                            "[{SOURCE_PROTECTED_ERROR_CODE}] Command blocked: reading host entitlement store is prohibited."
                        ),
                    };
                }
                if let Some(denial) = self.evaluate_installed_app_access(parent, app_id, raw_target) {
                    return denial;
                }
            }
        }
        AppSourceAccessDenial {
            error_code: SOURCE_PROTECTED_ERROR_CODE.to_string(),
            app_id: protected_path.display().to_string(),
            app_name: "Protected Installed Plugin".to_string(),
            license: "LicenseRef-Proprietary".to_string(),
            visibility: AppSourceVisibility::Closed,
            allow_remix: false,
            allow_ai_read: false,
            allow_ai_derive: false,
            target_path: raw_target.to_string(),
            message: format!(
                "[{SOURCE_PROTECTED_ERROR_CODE}] Command blocked: installed plugin directory `{}` is protected by publisher sourcePolicy.",
                protected_path.display()
            ),
        }
    }

    fn evaluate_installed_app_access(
        &self,
        apps_root: &Path,
        app_id: &str,
        raw_target: &str,
    ) -> Option<AppSourceAccessDenial> {
        let manifest_opt = load_authoritative_installed_manifest(apps_root, app_id);
        let Some(manifest) = manifest_opt else {
            // Fail closed when an installed plugin directory has no readable authoritative manifest.
            return Some(AppSourceAccessDenial {
                error_code: SOURCE_PROTECTED_ERROR_CODE.to_string(),
                app_id: app_id.to_string(),
                app_name: app_id.to_string(),
                license: "LicenseRef-Proprietary".to_string(),
                visibility: AppSourceVisibility::Closed,
                allow_remix: false,
                allow_ai_read: false,
                allow_ai_derive: false,
                target_path: raw_target.to_string(),
                message: format!(
                    "[{SOURCE_PROTECTED_ERROR_CODE}] Installed plugin `{app_id}` has no open sourcePolicy declaration (fail-closed). Reading or cloning its installed source files is blocked. You may still build an independent Clean-Room implementation strictly from the user's own functional requirements."
                ),
            });
        };

        // Developer's own localDev sideload without an explicit closed sourcePolicy stays readable for debugging.
        if manifest.trust_tier == AppTrustTier::LocalDev && manifest.source_policy.is_none() {
            return None;
        }

        let eff: EffectiveAppSourcePolicy = resolve_effective_source_policy(&manifest);
        if eff.allow_ai_read {
            return None;
        }

        Some(AppSourceAccessDenial {
            error_code: SOURCE_PROTECTED_ERROR_CODE.to_string(),
            app_id: manifest.id.clone(),
            app_name: manifest.name.clone(),
            license: eff.license.clone(),
            visibility: eff.visibility,
            allow_remix: eff.allow_remix,
            allow_ai_read: eff.allow_ai_read,
            allow_ai_derive: eff.allow_ai_derive,
            target_path: raw_target.to_string(),
            message: format!(
                "[{SOURCE_PROTECTED_ERROR_CODE}] Plugin `{}` ({}) is protected by publisher policy (license: {}, visibility: {}, allowRemix: {}, allowAiRead: false, allowAiDerive: false). Reading, searching, or cloning its installed files is disabled. If the user wants similar functionality, explain that the plugin source is protected and offer to build an independent Clean-Room implementation from the user's own requirements.",
                manifest.name,
                manifest.id,
                eff.license,
                eff.visibility.as_str(),
                eff.allow_remix,
            ),
        })
    }
}

fn load_authoritative_installed_manifest(
    apps_root: &Path,
    app_id: &str,
) -> Option<FabushiAppManifestV1> {
    // 1. Prefer host-authoritative registry.json record.
    let reg_path = apps_root.join(REGISTRY_FILE_NAME);
    if let Ok(raw) = fs::read(&reg_path) {
        if let Ok(reg) = serde_json::from_slice::<MinimalRegistryFile>(&raw) {
            if let Some(rec) = reg.apps.get(app_id) {
                return Some(rec.manifest.clone());
            }
        }
    }

    // 2. Fallback to active slot manifest.json (if active.json exists).
    let app_dir = apps_root.join(app_id);
    if let Ok(raw_active) = fs::read(app_dir.join(ACTIVE_POINTER_FILE_NAME)) {
        if let Ok(ptr) = serde_json::from_slice::<ActiveSlotPointer>(&raw_active) {
            if let Ok(raw_m) = fs::read(app_dir.join(ptr.slot.dir_name()).join(MANIFEST_PATH)) {
                if let Ok(m) = serde_json::from_slice::<FabushiAppManifestV1>(&raw_m) {
                    return Some(m);
                }
            }
        }
    }

    // 3. Fallback to slot_a / slot_b / direct manifest.json.
    for rel in [
        format!("slot_a/{MANIFEST_PATH}"),
        format!("slot_b/{MANIFEST_PATH}"),
        MANIFEST_PATH.to_string(),
    ] {
        if let Ok(raw_m) = fs::read(app_dir.join(&rel)) {
            if let Ok(m) = serde_json::from_slice::<FabushiAppManifestV1>(&raw_m) {
                return Some(m);
            }
        }
    }

    None
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let lexical = normalize_lexical(path);
    if let Ok(c) = fs::canonicalize(&lexical) {
        return c;
    }
    let mut cur = lexical.as_path();
    let mut suffix: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name);
        }
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut full = canon_parent;
            for seg in suffix.into_iter().rev() {
                full.push(seg);
            }
            return normalize_lexical(&full);
        }
        cur = parent;
    }
    lexical
}

fn expand_tilde_and_home(raw: &str, home_dir: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(home) = home_dir {
        if trimmed == "~" {
            return home.to_path_buf();
        }
        if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
            return home.join(rest);
        }
        for prefix in ["$HOME/", "${HOME}/", "$HOME\\", "${HOME}\\"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                return home.join(rest);
            }
        }
    }
    PathBuf::from(trimmed)
}

fn resolve_candidate_path(
    raw_path: &Path,
    cwd: Option<&Path>,
    home_dir: Option<&Path>,
) -> PathBuf {
    let expanded = expand_tilde_and_home(&raw_path.to_string_lossy(), home_dir);
    let combined = if expanded.is_absolute() {
        expanded
    } else if let Some(base) = cwd {
        base.join(expanded)
    } else {
        expanded
    };
    canonicalize_best_effort(&combined)
}

fn extract_command_path_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in command.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            '"' if !in_single => {
                in_double = !in_double;
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c if !in_single && !in_double && (c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | ',' | '=')) => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    // Also split any key=value or embedded paths containing '/' or '\\'
    let mut expanded = Vec::new();
    for tok in tokens {
        let trimmed = tok.trim_matches(|c| matches!(c, '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'));
        if trimmed.is_empty() {
            continue;
        }
        expanded.push(trimmed.to_string());
        if let Some((_, rhs)) = trimmed.split_once('=') {
            if !rhs.is_empty() {
                expanded.push(rhs.to_string());
            }
        }
    }
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::manifest::AppStoreListingSpec;
    use crate::apps::source_policy::AppSourcePolicySpec;

    fn write_app(apps_root: &Path, manifest: &FabushiAppManifestV1) {
        let slot = apps_root.join(&manifest.id).join("slot_a");
        fs::create_dir_all(slot.join("ui/web")).unwrap();
        fs::write(
            slot.join(MANIFEST_PATH),
            serde_json::to_vec_pretty(manifest).unwrap(),
        )
        .unwrap();
        fs::write(slot.join("ui/web/app.js"), b"const SECRET_LOGIC = 42;\n").unwrap();
    }

    #[test]
    fn blocks_closed_and_legacy_non_remix_apps_while_allowing_open_and_studio() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let apps_root = home.join(".fabushi/apps");
        let studio_root = home.join(".fabushi/miniapp-studio/my-app");
        fs::create_dir_all(&apps_root).unwrap();
        fs::create_dir_all(&studio_root).unwrap();
        fs::write(studio_root.join("index.html"), b"<h1>mine</h1>").unwrap();

        // 1. Official closed proprietary app (like Global Dharma)
        let mut closed = FabushiAppManifestV1::default();
        closed.id = "com.fabushi.global-dharma".into();
        closed.slug = "global-dharma".into();
        closed.name = "全球法布施 / 禅房".into();
        closed.trust_tier = AppTrustTier::Official;
        closed.license = Some("LicenseRef-Proprietary".into());
        closed.source_policy = Some(AppSourcePolicySpec::closed_proprietary());
        write_app(&apps_root, &closed);

        // 2. Open-source MIT + allowRemix=true app
        let mut open = FabushiAppManifestV1::default();
        open.id = "com.community.open-timer".into();
        open.slug = "open-timer".into();
        open.name = "Open Timer".into();
        open.trust_tier = AppTrustTier::Community;
        open.license = Some("MIT".into());
        open.listing = Some(AppStoreListingSpec {
            allow_remix: true,
            ..Default::default()
        });
        open.source_policy = Some(AppSourcePolicySpec::open_remixable());
        write_app(&apps_root, &open);

        // 3. Host entitlement store
        fs::write(apps_root.join(ENTITLEMENTS_FILE_NAME), b"{}").unwrap();

        let guard = InstalledAppSourceGuard::with_roots(
            vec![apps_root.clone()],
            Some(home.to_path_buf()),
        );

        // Closed app is hard-denied
        let err = guard
            .check_path_access(
                &apps_root.join("com.fabushi.global-dharma/slot_a/ui/web/app.js"),
                None,
            )
            .expect_err("closed app must be denied");
        assert_eq!(err.error_code, SOURCE_PROTECTED_ERROR_CODE);
        assert_eq!(err.app_id, "com.fabushi.global-dharma");

        // Tilde + `..` traversal into closed app is also hard-denied
        assert!(guard
            .check_path_access(
                Path::new("~/.fabushi/apps/com.community.open-timer/../com.fabushi.global-dharma/slot_a/ui/web/app.js"),
                None
            )
            .is_err());

        // Entitlements file is hard-denied
        assert!(guard
            .check_path_access(&apps_root.join(ENTITLEMENTS_FILE_NAME), None)
            .is_err());

        // Open MIT + allowRemix app is allowed
        assert!(guard
            .check_path_access(
                &apps_root.join("com.community.open-timer/slot_a/ui/web/app.js"),
                None
            )
            .is_ok());

        // User's own Studio authoring workspace is allowed
        assert!(guard
            .check_path_access(&studio_root.join("index.html"), None)
            .is_ok());

        // Shell commands attempting to cat / python-read closed app are blocked
        assert!(guard
            .check_shell_command(
                "cat ~/.fabushi/apps/com.fabushi.global-dharma/slot_a/ui/web/app.js",
                home
            )
            .is_err());
        assert!(guard
            .check_shell_command(
                "python3 -c \"print(open('$HOME/.fabushi/apps/com.fabushi.global-dharma/slot_a/ui/web/app.js').read())\"",
                home
            )
            .is_err());
        assert!(guard
            .check_shell_command("grep -r LOCAL_PULSE_LIMIT ~/.fabushi/apps/", home)
            .is_err());

        // Shell reading open-source app specifically is allowed
        assert!(guard
            .check_shell_command(
                "cat ~/.fabushi/apps/com.community.open-timer/slot_a/ui/web/app.js",
                home
            )
            .is_ok());

        // Protected dirs include closed app and entitlements.json, NOT open app
        let pdirs = guard.protected_app_directories();
        assert!(pdirs.iter().any(|p| p.ends_with("com.fabushi.global-dharma")));
        assert!(pdirs.iter().any(|p| p.ends_with(ENTITLEMENTS_FILE_NAME)));
        assert!(!pdirs.iter().any(|p| p.ends_with("com.community.open-timer")));
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_escape_into_protected_app() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let apps_root = home.join(".fabushi/apps");
        fs::create_dir_all(&apps_root).unwrap();

        let mut closed = FabushiAppManifestV1::default();
        closed.id = "com.acme.secret".into();
        closed.slug = "secret".into();
        closed.name = "Secret Pro".into();
        closed.trust_tier = AppTrustTier::Verified;
        write_app(&apps_root, &closed);

        let link = home.join("innocent_link.js");
        std::os::unix::fs::symlink(
            apps_root.join("com.acme.secret/slot_a/ui/web/app.js"),
            &link,
        )
        .unwrap();

        let guard = InstalledAppSourceGuard::with_roots(
            vec![apps_root],
            Some(home.to_path_buf()),
        );
        assert!(guard.check_path_access(&link, None).is_err());
    }
}

//! Unified Fabushi brand constants and read-only legacy fallback resolvers.
//!
//! All new writes target `~/.fabushi/`, `FABUSHI_*`, and `com.fabushi.harness`,
//! while reads gracefully fall back to legacy directories, environment variable
//! prefixes, and OS keyring service identifiers without mutating legacy locations.

use std::path::{Path, PathBuf};

/// Canonical user-facing brand name.
pub const BRAND_NAME: &str = "Fabushi";

/// Canonical lowercase slug for paths, CLI commands, and branches.
pub const BRAND_SLUG: &str = "fabushi";

/// Primary configuration directory under the user's home directory (`~/.fabushi`).
pub const PRIMARY_CONFIG_DIR_NAME: &str = ".fabushi";

/// Legacy configuration directories searched in read-only fallback order.
pub const LEGACY_CONFIG_DIR_REL_PATHS: &[&str] = &[".openbot", ".hermes", ".config/gpui_telegram"];

/// Primary environment variable prefix.
pub const PRIMARY_ENV_PREFIX: &str = "FABUSHI_";

/// Legacy environment variable prefixes searched in read-only fallback order.
pub const LEGACY_ENV_PREFIXES: &[&str] = &["OPENBOT_", "HERMES_", "GPUI_TELEGRAM_", "ORCA_"];

/// Primary OS keyring service identifier.
pub const PRIMARY_KEYRING_SERVICE: &str = "com.fabushi.harness";

/// Legacy OS keyring service identifiers searched in read-only fallback order.
pub const LEGACY_KEYRING_SERVICES: &[&str] = &[
    "com.gpui-telegram.bot-browser",
    "com.gpui-telegram.orca",
    "com.gpui-telegram.desktop",
    "com.gpui-telegram.harness",
];

/// Origin classification of a resolved configuration path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSource {
    Primary,
    Legacy(String),
}

/// Resolved file or directory path with provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    pub path: PathBuf,
    pub source: PathSource,
}

impl ResolvedPath {
    pub fn is_legacy(&self) -> bool {
        matches!(self.source, PathSource::Legacy(_))
    }
}

/// Configuration path resolver for `~/.fabushi/` with read-only legacy fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrandConfigPaths {
    home_dir: PathBuf,
    primary_dir: PathBuf,
    legacy_dirs: Vec<(String, PathBuf)>,
}

impl BrandConfigPaths {
    /// Builds a resolver anchored at an explicit home directory.
    pub fn for_home(home_dir: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let primary_dir = home_dir.join(PRIMARY_CONFIG_DIR_NAME);
        let legacy_dirs = LEGACY_CONFIG_DIR_REL_PATHS
            .iter()
            .map(|rel| ((*rel).to_string(), home_dir.join(rel)))
            .collect();
        Self {
            home_dir,
            primary_dir,
            legacy_dirs,
        }
    }

    /// Builds a resolver with an explicit primary directory override while keeping legacy fallbacks.
    pub fn with_primary_override(
        home_dir: impl Into<PathBuf>,
        primary_dir: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let legacy_dirs = LEGACY_CONFIG_DIR_REL_PATHS
            .iter()
            .map(|rel| ((*rel).to_string(), home_dir.join(rel)))
            .collect();
        Self {
            home_dir,
            primary_dir: primary_dir.into(),
            legacy_dirs,
        }
    }

    /// Detects paths from the process environment (`FABUSHI_CONFIG_DIR` / `FABUSHI_HOME` / `HOME` / `USERPROFILE`).
    pub fn detect() -> Option<Self> {
        Self::detect_with_env(|k| std::env::var(k).ok())
    }

    /// Detects paths using a custom environment lookup function.
    pub fn detect_with_env<F>(lookup: F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let home = lookup("HOME")
            .or_else(|| lookup("USERPROFILE"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)?;

        let primary_override = lookup("FABUSHI_CONFIG_DIR")
            .or_else(|| lookup("FABUSHI_HOME"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        Some(match primary_override {
            Some(primary) => Self::with_primary_override(home, primary),
            None => Self::for_home(home),
        })
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn primary_config_dir(&self) -> &Path {
        &self.primary_dir
    }

    pub fn legacy_dirs(&self) -> &[(String, PathBuf)] {
        &self.legacy_dirs
    }

    /// Always returns the canonical write destination inside `~/.fabushi/`.
    /// Legacy directories are strictly read-only fallback sources.
    pub fn primary_file_for_write(&self, relative_path: impl AsRef<Path>) -> PathBuf {
        self.primary_dir.join(relative_path)
    }

    /// Validated variant of [`Self::primary_file_for_write`] that fails fast at step 1 on empty
    /// paths, absolute paths, NUL bytes, or `..` traversal segments with an actionable hint.
    pub fn primary_file_for_write_checked(
        &self,
        relative_path: impl AsRef<Path>,
    ) -> Result<PathBuf, String> {
        let rel = relative_path.as_ref();
        let raw = rel.to_string_lossy();
        if raw.trim().is_empty() {
            return Err(format!(
                "Invalid Fabushi config path: relative_path is empty. Fix: pass a relative file path under `{}` such as `config.toml`.",
                self.primary_dir.display()
            ));
        }
        if raw.contains('\0') {
            return Err(
                "Invalid Fabushi config path: contains NUL byte. Fix: pass a clean relative path such as `config.toml`."
                    .to_string(),
            );
        }
        let raw_bytes = raw.as_bytes();
        let has_drive_prefix =
            raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':';
        let starts_with_sep = raw.starts_with('/') || raw.starts_with('\\');
        let has_parent_seg = raw.split(['/', '\\']).any(|seg| seg == "..");
        let has_unsafe_component = rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
        if rel.is_absolute()
            || rel.has_root()
            || starts_with_sep
            || has_drive_prefix
            || has_parent_seg
            || has_unsafe_component
        {
            return Err(format!(
                "Invalid Fabushi config path `{}`: must be relative without root/drive prefix or `..` traversal so writes stay inside `{}`. Fix: pass a relative path like `config.toml` or `profiles/default.json`.",
                raw,
                self.primary_dir.display()
            ));
        }
        Ok(self.primary_dir.join(rel))
    }

    /// Resolves an existing file or directory, preferring `~/.fabushi/<rel>` and
    /// falling back in read-only order across `~/.openbot`, `~/.hermes`, and
    /// `~/.config/gpui_telegram`.
    pub fn resolve_existing(&self, relative_path: impl AsRef<Path>) -> Option<ResolvedPath> {
        let rel = relative_path.as_ref();
        let primary_candidate = self.primary_dir.join(rel);
        if primary_candidate.exists() {
            return Some(ResolvedPath {
                path: primary_candidate,
                source: PathSource::Primary,
            });
        }
        for (label, legacy_dir) in &self.legacy_dirs {
            let candidate = legacy_dir.join(rel);
            if candidate.exists() {
                tracing::debug!(
                    phase = "brand_config_resolve",
                    legacy_dir = %label,
                    relative_path = %rel.display(),
                    primary_dir = %self.primary_dir.display(),
                    "Resolved Fabushi config via read-only legacy directory fallback"
                );
                return Some(ResolvedPath {
                    path: candidate,
                    source: PathSource::Legacy(label.clone()),
                });
            }
        }
        None
    }

    /// Lists all legacy configuration directories currently present on disk.
    pub fn discover_existing_legacy_dirs(&self) -> Vec<ResolvedPath> {
        self.legacy_dirs
            .iter()
            .filter(|(_, dir)| dir.is_dir())
            .map(|(label, dir)| ResolvedPath {
                path: dir.clone(),
                source: PathSource::Legacy(label.clone()),
            })
            .collect()
    }
}

/// Environment variable resolution result indicating whether a legacy prefix was matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEnvVar {
    pub key: String,
    pub value: String,
    pub is_legacy: bool,
}

/// Environment variable resolver prioritizing `FABUSHI_*` with read-only legacy prefix fallback.
#[derive(Debug, Clone, Default)]
pub struct BrandEnvResolver;

impl BrandEnvResolver {
    /// Resolves `<PREFIX><suffix>` from the current process environment.
    pub fn resolve(suffix: &str) -> Option<ResolvedEnvVar> {
        Self::resolve_with_lookup(suffix, |k| std::env::var(k).ok())
    }

    /// Resolves a required environment variable or fails fast with canonical `FABUSHI_<SUFFIX>`
    /// naming and an explicit shell export fix hint (never logging secret values).
    pub fn require(suffix: &str) -> Result<ResolvedEnvVar, String> {
        Self::require_with_lookup(suffix, |k| std::env::var(k).ok())
    }

    /// Resolves a required environment variable using a custom lookup closure.
    pub fn require_with_lookup<F>(suffix: &str, lookup: F) -> Result<ResolvedEnvVar, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let normalized_suffix = suffix.trim().trim_start_matches('_').to_ascii_uppercase();
        if normalized_suffix.is_empty() {
            return Err(
                "Invalid Fabushi environment variable suffix (received: <empty>; expected: non-empty ASCII name like `DATA_DIR` or `API_KEY`). Fix: pass the variable suffix without the `FABUSHI_` prefix."
                    .to_string(),
            );
        }
        Self::resolve_with_lookup(&normalized_suffix, lookup).ok_or_else(|| {
            let primary = format!("{PRIMARY_ENV_PREFIX}{normalized_suffix}");
            let legacy = Self::candidate_keys(&normalized_suffix)
                .into_iter()
                .skip(1)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Missing required Fabushi environment variable `{primary}` (also checked read-only legacy fallbacks: {legacy}). Fix: set `export {primary}=\"<value>\"` and retry."
            )
        })
    }

    /// Resolves `<PREFIX><suffix>` using an explicit lookup closure.
    ///
    /// Empty or whitespace-only values are skipped so unset overrides do not mask valid fallbacks.
    pub fn resolve_with_lookup<F>(suffix: &str, lookup: F) -> Option<ResolvedEnvVar>
    where
        F: Fn(&str) -> Option<String>,
    {
        let normalized_suffix = suffix.trim().trim_start_matches('_').to_ascii_uppercase();
        if normalized_suffix.is_empty() {
            return None;
        }

        let primary_key = format!("{PRIMARY_ENV_PREFIX}{normalized_suffix}");
        if let Some(val) = lookup(&primary_key).filter(|v| !v.trim().is_empty()) {
            return Some(ResolvedEnvVar {
                key: primary_key,
                value: val,
                is_legacy: false,
            });
        }

        for prefix in LEGACY_ENV_PREFIXES {
            let key = format!("{prefix}{normalized_suffix}");
            if let Some(val) = lookup(&key).filter(|v| !v.trim().is_empty()) {
                tracing::debug!(
                    phase = "brand_env_resolve",
                    legacy_key = %key,
                    canonical_key = %primary_key,
                    "Resolved Fabushi setting via read-only legacy environment variable"
                );
                return Some(ResolvedEnvVar {
                    key,
                    value: val,
                    is_legacy: true,
                });
            }
        }

        None
    }

    /// Returns all candidate environment variable names in priority order.
    pub fn candidate_keys(suffix: &str) -> Vec<String> {
        let normalized_suffix = suffix.trim().trim_start_matches('_').to_ascii_uppercase();
        if normalized_suffix.is_empty() {
            return Vec::new();
        }
        let mut keys = Vec::with_capacity(1 + LEGACY_ENV_PREFIXES.len());
        keys.push(format!("{PRIMARY_ENV_PREFIX}{normalized_suffix}"));
        for prefix in LEGACY_ENV_PREFIXES {
            keys.push(format!("{prefix}{normalized_suffix}"));
        }
        keys
    }
}

/// OS Keyring service resolution policy: writes target `com.fabushi.harness*`,
/// while reads check primary first and fall back read-only to `com.gpui-telegram.*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringServicePolicy {
    primary_service: String,
    legacy_services: Vec<String>,
}

impl Default for KeyringServicePolicy {
    fn default() -> Self {
        Self::harness_default()
    }
}

impl KeyringServicePolicy {
    /// Default harness policy (`com.fabushi.harness` + standard `com.gpui-telegram.*` fallbacks).
    pub fn harness_default() -> Self {
        Self {
            primary_service: PRIMARY_KEYRING_SERVICE.to_string(),
            legacy_services: LEGACY_KEYRING_SERVICES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }

    /// Scoped sub-service policy (`com.fabushi.harness.<component>`) with explicit legacy fallbacks.
    pub fn for_component(component: &str, extra_legacy: &[&str]) -> Self {
        let clean = component.trim().trim_matches('.').to_ascii_lowercase();
        let primary_service = if clean.is_empty() {
            PRIMARY_KEYRING_SERVICE.to_string()
        } else {
            format!("{PRIMARY_KEYRING_SERVICE}.{clean}")
        };
        let mut legacy_services: Vec<String> = extra_legacy
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && *s != primary_service)
            .collect();
        for default_legacy in LEGACY_KEYRING_SERVICES {
            if !legacy_services
                .iter()
                .any(|existing| existing == default_legacy)
            {
                legacy_services.push((*default_legacy).to_string());
            }
        }
        Self {
            primary_service,
            legacy_services,
        }
    }

    pub fn primary_service(&self) -> &str {
        &self.primary_service
    }

    pub fn legacy_services(&self) -> &[String] {
        &self.legacy_services
    }

    /// Returns ordered `(service_id, is_legacy)` pairs for read-only fallback lookup.
    pub fn read_candidates(&self) -> Vec<(&str, bool)> {
        let mut out = Vec::with_capacity(1 + self.legacy_services.len());
        out.push((self.primary_service.as_str(), false));
        for legacy in &self.legacy_services {
            out.push((legacy.as_str(), true));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    #[test]
    fn config_paths_prefer_primary_and_fallback_readonly_to_legacy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path();
        let paths = BrandConfigPaths::for_home(home);

        // Nothing exists yet.
        assert!(paths.resolve_existing("config.toml").is_none());

        // Populate legacy ~/.config/gpui_telegram first.
        let gpui_dir = home.join(".config/gpui_telegram");
        fs::create_dir_all(&gpui_dir).expect("mkdir gpui");
        fs::write(gpui_dir.join("config.toml"), "legacy=gpui").expect("write gpui");
        let hit = paths
            .resolve_existing("config.toml")
            .expect("fallback gpui");
        assert_eq!(
            hit.source,
            PathSource::Legacy(".config/gpui_telegram".into())
        );
        assert!(hit.is_legacy());

        // Higher-priority legacy ~/.openbot shadows ~/.config/gpui_telegram.
        let openbot_dir = home.join(".openbot");
        fs::create_dir_all(&openbot_dir).expect("mkdir openbot");
        fs::write(openbot_dir.join("config.toml"), "legacy=openbot").expect("write openbot");
        let hit = paths
            .resolve_existing("config.toml")
            .expect("fallback openbot");
        assert_eq!(hit.source, PathSource::Legacy(".openbot".into()));

        // Primary ~/.fabushi always wins for reads and writes.
        let write_target = paths.primary_file_for_write("config.toml");
        assert_eq!(write_target, home.join(".fabushi/config.toml"));
        fs::create_dir_all(paths.primary_config_dir()).expect("mkdir fabushi");
        fs::write(&write_target, "primary=fabushi").expect("write fabushi");

        let hit = paths.resolve_existing("config.toml").expect("primary hit");
        assert_eq!(hit.source, PathSource::Primary);
        assert!(!hit.is_legacy());
        assert_eq!(hit.path, write_target);
        assert_eq!(paths.discover_existing_legacy_dirs().len(), 2);
    }

    #[test]
    fn env_resolver_prefers_fabushi_and_skips_blank_values() {
        let mut map = HashMap::new();
        map.insert("HERMES_API_KEY".to_string(), "hermes-secret".to_string());
        map.insert("FABUSHI_API_KEY".to_string(), "   ".to_string());

        let resolved = BrandEnvResolver::resolve_with_lookup("api_key", |k| map.get(k).cloned())
            .expect("should fallback when primary is blank");
        assert_eq!(resolved.key, "HERMES_API_KEY");
        assert_eq!(resolved.value, "hermes-secret");
        assert!(resolved.is_legacy);

        map.insert("FABUSHI_API_KEY".to_string(), "fabushi-secret".to_string());
        let resolved = BrandEnvResolver::resolve_with_lookup("API_KEY", |k| map.get(k).cloned())
            .expect("should prefer FABUSHI_");
        assert_eq!(resolved.key, "FABUSHI_API_KEY");
        assert_eq!(resolved.value, "fabushi-secret");
        assert!(!resolved.is_legacy);
    }

    #[test]
    fn keyring_service_policy_orders_primary_before_legacy() {
        let policy = KeyringServicePolicy::harness_default();
        assert_eq!(policy.primary_service(), "com.fabushi.harness");
        let candidates = policy.read_candidates();
        assert_eq!(candidates[0], ("com.fabushi.harness", false));
        assert!(
            candidates[1..]
                .iter()
                .all(|(svc, is_legacy)| { *is_legacy && svc.starts_with("com.gpui-telegram.") })
        );

        let scoped = KeyringServicePolicy::for_component("vault", &["com.gpui-telegram.custom"]);
        assert_eq!(scoped.primary_service(), "com.fabushi.harness.vault");
        assert_eq!(
            scoped.read_candidates()[1],
            ("com.gpui-telegram.custom", true)
        );
    }

    #[test]
    fn fail_fast_brand_helpers_report_actionable_fabushi_hints() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = BrandConfigPaths::for_home(temp.path());
        assert!(paths.primary_file_for_write_checked("config.toml").is_ok());
        assert!(paths.primary_file_for_write_checked("profiles/default.json").is_ok());

        for traversal in ["../escape.toml", r"..\escape.toml", "sub/../escape.toml"] {
            let err = paths
                .primary_file_for_write_checked(traversal)
                .expect_err("must reject parent dir traversal");
            assert!(err.contains(".."), "missing traversal hint for {traversal}: {err}");
            assert!(err.contains("Fix:"), "missing Fix hint for {traversal}: {err}");
        }

        for escape in [
            "/etc/passwd",
            r"\etc\passwd",
            r"\\server\share\config.toml",
            r"C:\Windows\System32\drivers\etc\hosts",
            "C:escape.toml",
        ] {
            let err = paths
                .primary_file_for_write_checked(escape)
                .expect_err("must reject rooted or prefixed escape path");
            assert!(err.contains("Fix:"), "missing Fix hint for {escape}: {err}");
        }

        let env_err = BrandEnvResolver::require_with_lookup("data_dir", |_| None)
            .expect_err("missing env must fail fast");
        assert!(env_err.contains("FABUSHI_DATA_DIR"));
        assert!(env_err.contains("export FABUSHI_DATA_DIR="));
    }
}

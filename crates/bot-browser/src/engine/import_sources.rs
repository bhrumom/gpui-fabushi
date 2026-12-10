//! External browser discovery and read-only browsing history & cookie-file import modeled after
//! OpenCode (`cookies/sources.rs` and `history/import.rs`).
//!
//! Safety properties:
//! - Never mutates external browser profiles; snapshots SQLite files into a temporary directory
//!   before opening read-only so running browsers are never locked or corrupted.
//! - Discovers Chrome, Arc, Brave, Edge, Helium, Dia, Comet, Vivaldi, Opera, Chromium, Safari
//!   (macOS), Firefox, Zen, LibreWolf, and Floorp sorted by most-recently-used.

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OpenFlags};

use crate::engine::history::HistoryStore;
use crate::engine::protocol::{CookieSameSite, WireCookie};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalBrowserEngine {
    Chromium,
    Firefox,
    Safari,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedBrowserProfile {
    pub id: String,
    pub name: String,
    pub directory: PathBuf,
    pub history_db: Option<PathBuf>,
    pub cookies_db: Option<PathBuf>,
    pub used_ms: u128,
}

impl DetectedBrowserProfile {
    /// Returns `<profile>/Local Storage/leveldb` when present on disk (Chromium-family profiles).
    pub fn local_storage_leveldb_dir(&self) -> Option<PathBuf> {
        let dir = self.directory.join("Local Storage").join("leveldb");
        dir.is_dir().then_some(dir)
    }

    /// Returns the Chromium `Local State` JSON file adjacent to or one directory above the profile.
    pub fn local_state_path(&self) -> Option<PathBuf> {
        let direct = self.directory.join("Local State");
        if direct.is_file() {
            return Some(direct);
        }
        let parent = self.directory.parent()?.join("Local State");
        parent.is_file().then_some(parent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedBrowserSource {
    pub id: String,
    pub name: String,
    pub engine: ExternalBrowserEngine,
    pub profiles: Vec<DetectedBrowserProfile>,
}

struct BrowserDefinition {
    id: &'static str,
    name: &'static str,
    engine: ExternalBrowserEngine,
    root: PathBuf,
    flat: bool,
}

fn user_home() -> PathBuf {
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn chromium_def(id: &'static str, name: &'static str, root: PathBuf, flat: bool) -> BrowserDefinition {
    BrowserDefinition {
        id,
        name,
        engine: ExternalBrowserEngine::Chromium,
        root,
        flat,
    }
}

fn firefox_def(id: &'static str, name: &'static str, root: PathBuf) -> BrowserDefinition {
    BrowserDefinition {
        id,
        name,
        engine: ExternalBrowserEngine::Firefox,
        root,
        flat: false,
    }
}

#[cfg(target_os = "macos")]
fn platform_definitions() -> Vec<BrowserDefinition> {
    let home = user_home();
    let support = home.join("Library").join("Application Support");
    vec![
        chromium_def("chrome", "Google Chrome", support.join("Google").join("Chrome"), false),
        chromium_def("arc", "Arc", support.join("Arc").join("User Data"), false),
        chromium_def("edge", "Microsoft Edge", support.join("Microsoft Edge"), false),
        chromium_def("brave", "Brave", support.join("BraveSoftware").join("Brave-Browser"), false),
        chromium_def("helium", "Helium", support.join("net.imput.helium"), false),
        chromium_def("dia", "Dia", support.join("Dia").join("User Data"), false),
        chromium_def("comet", "Comet", support.join("Comet"), false),
        chromium_def("vivaldi", "Vivaldi", support.join("Vivaldi"), false),
        chromium_def("opera", "Opera", support.join("com.operasoftware.Opera"), true),
        chromium_def("chromium", "Chromium", support.join("Chromium"), false),
        BrowserDefinition {
            id: "safari",
            name: "Safari",
            engine: ExternalBrowserEngine::Safari,
            root: home.join("Library").join("Safari"),
            flat: true,
        },
        firefox_def("firefox", "Firefox", support.join("Firefox")),
        firefox_def("zen", "Zen", support.join("zen")),
        firefox_def("librewolf", "LibreWolf", support.join("librewolf")),
        firefox_def("floorp", "Floorp", support.join("Floorp")),
    ]
}

#[cfg(windows)]
fn platform_definitions() -> Vec<BrowserDefinition> {
    let home = user_home();
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"));
    let roaming = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"));
    vec![
        chromium_def("chrome", "Google Chrome", local.join("Google").join("Chrome").join("User Data"), false),
        chromium_def("edge", "Microsoft Edge", local.join("Microsoft").join("Edge").join("User Data"), false),
        chromium_def("brave", "Brave", local.join("BraveSoftware").join("Brave-Browser").join("User Data"), false),
        chromium_def("helium", "Helium", local.join("imput").join("Helium").join("User Data"), false),
        chromium_def(
            "arc",
            "Arc",
            local
                .join("Packages")
                .join("TheBrowserCompany.Arc_ttt1ap7aakyb4")
                .join("LocalCache")
                .join("Local")
                .join("Arc")
                .join("User Data"),
            false,
        ),
        chromium_def("vivaldi", "Vivaldi", local.join("Vivaldi").join("User Data"), false),
        chromium_def("opera", "Opera", roaming.join("Opera Software").join("Opera Stable"), true),
        chromium_def("chromium", "Chromium", local.join("Chromium").join("User Data"), false),
        firefox_def("firefox", "Firefox", roaming.join("Mozilla").join("Firefox")),
        firefox_def("zen", "Zen", roaming.join("zen")),
        firefox_def("librewolf", "LibreWolf", roaming.join("librewolf")),
        firefox_def("floorp", "Floorp", roaming.join("Floorp")),
    ]
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_definitions() -> Vec<BrowserDefinition> {
    let home = user_home();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    vec![
        chromium_def("chrome", "Google Chrome", config.join("google-chrome"), false),
        chromium_def("chromium", "Chromium", config.join("chromium"), false),
        chromium_def("brave", "Brave", config.join("BraveSoftware").join("Brave-Browser"), false),
        chromium_def("edge", "Microsoft Edge", config.join("microsoft-edge"), false),
        chromium_def("vivaldi", "Vivaldi", config.join("vivaldi"), false),
        chromium_def("opera", "Opera", config.join("opera"), true),
        firefox_def("firefox", "Firefox", home.join(".mozilla").join("firefox")),
        firefox_def("zen", "Zen", home.join(".zen")),
        firefox_def("librewolf", "LibreWolf", home.join(".librewolf")),
        firefox_def("floorp", "Floorp", home.join(".floorp")),
    ]
}

fn modified_ms(path: &Path) -> u128 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn chromium_profile_display_name(root: &Path, profile_dir_name: &str) -> String {
    let local_state = root.join("Local State");
    if let Ok(raw) = fs::read_to_string(&local_state) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(name) = val
                .get("profile")
                .and_then(|p| p.get("info_cache"))
                .and_then(|c| c.get(profile_dir_name))
                .and_then(|entry| entry.get("name"))
                .and_then(|n| n.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return name.to_owned();
            }
        }
    }
    if profile_dir_name == "Default" {
        "Default".to_owned()
    } else {
        profile_dir_name.to_owned()
    }
}

fn discover_chromium_profiles(def: &BrowserDefinition) -> Vec<DetectedBrowserProfile> {
    if !def.root.is_dir() {
        return Vec::new();
    }
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    if def.flat {
        dirs.push(("Default".to_owned(), def.root.clone()));
    } else if let Ok(entries) = fs::read_dir(&def.root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "Default" || name.starts_with("Profile ") {
                dirs.push((name, p));
            }
        }
    }
    let mut out = Vec::new();
    for (dir_name, dir_path) in dirs {
        let hist = dir_path.join("History");
        let history_db = hist.is_file().then_some(hist);
        let cookies_net = dir_path.join("Network").join("Cookies");
        let cookies_legacy = dir_path.join("Cookies");
        let cookies_db = if cookies_net.is_file() {
            Some(cookies_net)
        } else if cookies_legacy.is_file() {
            Some(cookies_legacy)
        } else {
            None
        };
        if history_db.is_none() && cookies_db.is_none() {
            continue;
        }
        let used_ms = history_db
            .as_deref()
            .map(modified_ms)
            .unwrap_or(0)
            .max(cookies_db.as_deref().map(modified_ms).unwrap_or(0));
        let display_name = chromium_profile_display_name(&def.root, &dir_name);
        out.push(DetectedBrowserProfile {
            id: dir_name,
            name: display_name,
            directory: dir_path,
            history_db,
            cookies_db,
            used_ms,
        });
    }
    out.sort_by_key(|p| Reverse(p.used_ms));
    out
}

fn discover_firefox_profiles(def: &BrowserDefinition) -> Vec<DetectedBrowserProfile> {
    let profiles_dir = def.root.join("Profiles");
    let search_root = if profiles_dir.is_dir() {
        profiles_dir
    } else if def.root.is_dir() {
        def.root.clone()
    } else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&search_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let places = p.join("places.sqlite");
        let cookies = p.join("cookies.sqlite");
        let history_db = places.is_file().then_some(places);
        let cookies_db = cookies.is_file().then_some(cookies);
        if history_db.is_none() && cookies_db.is_none() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        let display_name = folder
            .split_once('.')
            .map(|(_, rest)| rest.to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| folder.clone());
        let used_ms = history_db
            .as_deref()
            .map(modified_ms)
            .unwrap_or(0)
            .max(cookies_db.as_deref().map(modified_ms).unwrap_or(0));
        out.push(DetectedBrowserProfile {
            id: folder,
            name: display_name,
            directory: p,
            history_db,
            cookies_db,
            used_ms,
        });
    }
    out.sort_by_key(|p| Reverse(p.used_ms));
    out
}

fn discover_safari_profiles(def: &BrowserDefinition) -> Vec<DetectedBrowserProfile> {
    let hist = def.root.join("History.db");
    let history_db = hist.is_file().then_some(hist);
    if history_db.is_none() {
        return Vec::new();
    }
    let used_ms = history_db.as_deref().map(modified_ms).unwrap_or(0);
    vec![DetectedBrowserProfile {
        id: "default".to_owned(),
        name: "Default".to_owned(),
        directory: def.root.clone(),
        history_db,
        cookies_db: None,
        used_ms,
    }]
}

/// Discovers locally installed external browsers and their profiles, sorted by most recently used.
pub fn discover_external_browsers() -> Vec<DetectedBrowserSource> {
    let mut sources = Vec::new();
    for def in platform_definitions() {
        let profiles = match def.engine {
            ExternalBrowserEngine::Chromium => discover_chromium_profiles(&def),
            ExternalBrowserEngine::Firefox => discover_firefox_profiles(&def),
            ExternalBrowserEngine::Safari => discover_safari_profiles(&def),
        };
        if !profiles.is_empty() {
            sources.push(DetectedBrowserSource {
                id: def.id.to_owned(),
                name: def.name.to_owned(),
                engine: def.engine,
                profiles,
            });
        }
    }
    sources.sort_by_key(|s| Reverse(s.profiles.iter().map(|p| p.used_ms).max().unwrap_or(0)));
    sources
}

fn snapshot_sqlite_for_read(db_path: &Path) -> Result<(tempfile::TempDir, PathBuf), String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("create temp dir: {e}"))?;
    let dest = tmp.path().join("snapshot.sqlite");
    fs::copy(db_path, &dest).map_err(|e| format!("copy {}: {e}", db_path.display()))?;
    for suffix in ["-wal", "-shm"] {
        let mut side = db_path.as_os_str().to_os_string();
        side.push(suffix);
        let side_path = PathBuf::from(side);
        if side_path.is_file() {
            let mut dest_side = dest.as_os_str().to_os_string();
            dest_side.push(suffix);
            let _ = fs::copy(&side_path, PathBuf::from(dest_side));
        }
    }
    Ok((tmp, dest))
}

/// Reads up to `limit` most-recent `http(s)` `(url, title)` entries from an external browser profile
/// via a temporary SQLite snapshot (never locks or modifies the source browser).
pub fn read_history_from_profile(
    profile: &DetectedBrowserProfile,
    engine: ExternalBrowserEngine,
    limit: usize,
) -> Result<Vec<(String, String)>, String> {
    let Some(db_path) = profile.history_db.as_deref() else {
        return Ok(Vec::new());
    };
    let (_tmp, snap) = snapshot_sqlite_for_read(db_path)?;
    let conn = Connection::open_with_flags(&snap, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("open history snapshot: {e}"))?;

    let sql = match engine {
        ExternalBrowserEngine::Chromium => {
            "SELECT url, COALESCE(title, '') FROM urls WHERE url LIKE 'http%' ORDER BY last_visit_time DESC LIMIT ?1"
        }
        ExternalBrowserEngine::Firefox => {
            "SELECT url, COALESCE(title, '') FROM moz_places WHERE url LIKE 'http%' ORDER BY COALESCE(last_visit_date, 0) DESC LIMIT ?1"
        }
        ExternalBrowserEngine::Safari => {
            "SELECT hi.url, COALESCE((SELECT title FROM history_visits hv WHERE hv.history_item = hi.id ORDER BY hv.visit_time DESC LIMIT 1), '') FROM history_items hi WHERE hi.url LIKE 'http%' ORDER BY hi.id DESC LIMIT ?1"
        }
    };

    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("prepare history query: {e}"))?;
    let rows = stmt
        .query_map([limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| format!("query history rows: {e}"))?;

    let mut out = Vec::new();
    for row in rows.flatten() {
        let (url, title) = row;
        if browser_policy::destination_origin(&url).is_some() {
            out.push((url, title));
        }
    }
    Ok(out)
}

/// Imports up to `limit` most-recent `http(s)` visits from an external browser profile into `history`.
pub fn import_history_from_profile(
    profile: &DetectedBrowserProfile,
    engine: ExternalBrowserEngine,
    history: &HistoryStore,
    limit: usize,
) -> Result<usize, String> {
    let items = read_history_from_profile(profile, engine, limit)?;
    let mut imported = 0usize;
    for (url, title) in items {
        history.record(&url, &title, None);
        imported += 1;
    }
    Ok(imported)
}

/// Parses a Netscape `cookies.txt` or JSON cookie file into engine `WireCookie` items.
pub fn parse_cookie_file_to_wire(path: &Path) -> Result<Vec<WireCookie>, String> {
    let meta = fs::metadata(path).map_err(|e| format!("read cookie file metadata: {e}"))?;
    if meta.len() > 16 * 1024 * 1024 {
        return Err("cookie file exceeds 16 MiB limit".to_owned());
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read cookie file: {e}"))?;
    let parsed = crate::import_cookies_from_text(&raw)
        .map_err(|e| format!("invalid cookie file format: {e}"))?;
    Ok(parsed
        .iter()
        .map(|c| WireCookie {
            host: c.domain.clone(),
            name: c.name.clone(),
            value: c.value.clone(),
            path: if c.path.is_empty() {
                "/".to_owned()
            } else {
                c.path.clone()
            },
            secure: c.secure,
            http_only: c.http_only,
            expires: c.expires.map(|s| s as f64),
            same_site: match c.same_site {
                Some(crate::SameSitePolicy::Strict) => CookieSameSite::Strict,
                Some(crate::SameSitePolicy::Lax) => CookieSameSite::Lax,
                Some(crate::SameSitePolicy::None) => CookieSameSite::NoRestriction,
                None => CookieSameSite::Unspecified,
            },
        })
        .collect())
}

/// Imports cookies and Chromium `Local Storage` from a discovered external browser profile using
/// browser-specific OS Keychain / Secret Service / Windows DPAPI credentials without mutating or
/// locking the source browser.
pub fn import_login_from_detected_profile(
    source: &DetectedBrowserSource,
    profile: &DetectedBrowserProfile,
    options: &crate::session_import::ChromeImportOptions,
) -> Result<crate::session_import::FullBrowserImportReport, crate::types::BotBrowserError> {
    let key_provider = crate::session_import::SystemChromeKeyProvider::for_browser(&source.id);
    crate::session_import::import_browser_profile_full(
        &source.id,
        source.engine,
        &profile.directory,
        profile.cookies_db.as_deref(),
        &key_provider,
        options,
    )
}

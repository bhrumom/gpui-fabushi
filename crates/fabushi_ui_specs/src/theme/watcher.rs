//! Appearance preference store and OS-backed live theme directory watcher
//! using `notify::RecommendedWatcher` with 40ms debounce (zero GPUI dependency).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::thread;
use std::time::Duration;

use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

use super::oklab::is_valid_app_font_family;
use super::tokens::{AppThemePalette, OpenBotColorScheme, OpenBotPalette, ThemePaletteError};
use super::watcher_validate::{
    APPEARANCE_PREFERENCE_FILE_NAME, THEME_PALETTE_DIRECTORY, THEME_WATCHER_DEBOUNCE_MS,
    is_valid_palette_id, read_theme_palettes_dir, validate_chat_background_hex,
};

/// User-facing appearance preference mode (`"system" | "light" | "dark"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppAppearanceMode {
    System,
    Light,
    #[default]
    Dark,
}

impl AppAppearanceMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub const fn resolve_scheme(self, system_scheme: OpenBotColorScheme) -> OpenBotColorScheme {
        match self {
            Self::Dark => OpenBotColorScheme::Dark,
            Self::Light => OpenBotColorScheme::Light,
            Self::System => system_scheme,
        }
    }
}

/// Persisted appearance preference record (`openbot-appearance-preference-v1.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearancePreference {
    pub version: u32,
    pub appearance: AppAppearanceMode,
    pub transparent_window: bool,
    pub palette: Option<String>,
    pub chat_background_light: Option<String>,
    pub chat_background_dark: Option<String>,
    pub interface_font: Option<String>,
    pub code_font: Option<String>,
    pub theme_chosen: bool,
}

impl Default for AppearancePreference {
    fn default() -> Self {
        Self {
            version: 1,
            appearance: AppAppearanceMode::Dark,
            transparent_window: false,
            palette: None,
            chat_background_light: None,
            chat_background_dark: None,
            interface_font: None,
            code_font: None,
            theme_chosen: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppearancePreferencePatch {
    pub appearance: Option<AppAppearanceMode>,
    pub transparent_window: Option<bool>,
    pub palette: Option<Option<String>>,
    pub chat_background_light: Option<Option<String>>,
    pub chat_background_dark: Option<Option<String>>,
    pub interface_font: Option<Option<String>>,
    pub code_font: Option<Option<String>>,
}

fn write_json_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first) if path.exists() => {
            fs::remove_file(path)?;
            fs::rename(&tmp, path).map_err(|_| first)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn decode_stored_preference(raw_json: &str) -> AppearancePreference {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return AppearancePreference {
            theme_chosen: true,
            ..AppearancePreference::default()
        };
    };
    let Some(obj) = val.as_object() else {
        return AppearancePreference {
            theme_chosen: true,
            ..AppearancePreference::default()
        };
    };
    let version_ok = obj.get("version").and_then(serde_json::Value::as_u64) == Some(1);
    let appearance = obj
        .get("appearance")
        .and_then(serde_json::Value::as_str)
        .and_then(AppAppearanceMode::parse);
    let (true, Some(appearance)) = (version_ok, appearance) else {
        return AppearancePreference {
            theme_chosen: true,
            ..AppearancePreference::default()
        };
    };

    let palette = obj
        .get("palette")
        .and_then(serde_json::Value::as_str)
        .filter(|id| is_valid_palette_id(id))
        .map(str::to_string);
    let chat_background_light = obj
        .get("chatBackgroundLight")
        .and_then(serde_json::Value::as_str)
        .and_then(|c| validate_chat_background_hex(c).ok());
    let chat_background_dark = obj
        .get("chatBackgroundDark")
        .and_then(serde_json::Value::as_str)
        .and_then(|c| validate_chat_background_hex(c).ok());
    let interface_font = obj
        .get("interfaceFont")
        .and_then(serde_json::Value::as_str)
        .filter(|f| is_valid_app_font_family(f))
        .map(str::to_string);
    let code_font = obj
        .get("codeFont")
        .and_then(serde_json::Value::as_str)
        .filter(|f| is_valid_app_font_family(f))
        .map(str::to_string);
    let theme_chosen = obj.get("themeChosen").and_then(serde_json::Value::as_bool) != Some(false);
    let transparent_window = obj
        .get("transparentWindow")
        .and_then(serde_json::Value::as_bool)
        == Some(true);

    AppearancePreference {
        version: 1,
        appearance,
        transparent_window,
        palette,
        chat_background_light,
        chat_background_dark,
        interface_font,
        code_font,
        theme_chosen,
    }
}

/// Stateful appearance & custom palette store.
#[derive(Debug, Clone)]
pub struct AppearancePreferenceStore {
    preference_path: PathBuf,
    themes_dir: PathBuf,
    supports_transparent_window: bool,
    system_scheme: OpenBotColorScheme,
    stored: AppearancePreference,
    palettes: Vec<AppThemePalette>,
}

impl AppearancePreferenceStore {
    pub fn new(preference_path: impl Into<PathBuf>, themes_dir: impl Into<PathBuf>) -> Self {
        Self {
            preference_path: preference_path.into(),
            themes_dir: themes_dir.into(),
            supports_transparent_window: true,
            system_scheme: OpenBotColorScheme::Dark,
            stored: AppearancePreference::default(),
            palettes: Vec::new(),
        }
    }

    pub fn for_data_dir(data_dir: impl AsRef<Path>) -> Self {
        let base = data_dir.as_ref();
        Self::new(
            base.join(APPEARANCE_PREFERENCE_FILE_NAME),
            base.join(THEME_PALETTE_DIRECTORY),
        )
    }

    pub fn themes_dir(&self) -> &Path {
        &self.themes_dir
    }

    fn show_first_palette(&mut self) {
        if self.stored.theme_chosen {
            return;
        }
        if let Some(ref shown) = self.stored.palette
            && self.palettes.iter().any(|p| &p.id == shown)
        {
            return;
        }
        self.stored.palette = self.palettes.first().map(|p| p.id.clone());
    }

    pub fn load(&mut self) -> AppearancePreference {
        self.stored = match fs::read_to_string(&self.preference_path) {
            Ok(raw) => decode_stored_preference(&raw),
            Err(err) if err.kind() == io::ErrorKind::NotFound => AppearancePreference::default(),
            Err(_) => AppearancePreference {
                theme_chosen: true,
                ..AppearancePreference::default()
            },
        };
        self.palettes = read_theme_palettes_dir(&self.themes_dir);
        self.show_first_palette();
        self.effective_preference()
    }

    pub fn refresh_palettes_with(&mut self, next: Vec<AppThemePalette>) -> bool {
        if next == self.palettes {
            return false;
        }
        self.palettes = next;
        self.show_first_palette();
        true
    }

    pub fn effective_preference(&self) -> AppearancePreference {
        let active_id = self
            .stored
            .palette
            .as_ref()
            .filter(|wanted| self.palettes.iter().any(|p| &p.id == *wanted))
            .cloned();
        AppearancePreference {
            version: 1,
            appearance: self.stored.appearance,
            transparent_window: self.supports_transparent_window && self.stored.transparent_window,
            palette: active_id,
            chat_background_light: self.stored.chat_background_light.clone(),
            chat_background_dark: self.stored.chat_background_dark.clone(),
            interface_font: self.stored.interface_font.clone(),
            code_font: self.stored.code_font.clone(),
            theme_chosen: self.stored.theme_chosen,
        }
    }

    pub fn palettes(&self) -> &[AppThemePalette] {
        &self.palettes
    }

    pub fn selected_custom_palette(&self) -> Option<&AppThemePalette> {
        let wanted = self.stored.palette.as_deref()?;
        self.palettes.iter().find(|p| p.id == wanted)
    }

    pub fn effective_palette(&self) -> OpenBotPalette {
        if let Some(custom) = self.selected_custom_palette() {
            OpenBotPalette::from_custom_palette(custom.clone())
        } else {
            let scheme = self.stored.appearance.resolve_scheme(self.system_scheme);
            OpenBotPalette::for_scheme(scheme)
        }
    }

    pub fn save_atomic(&self) -> Result<(), ThemePaletteError> {
        let mut json = serde_json::to_vec_pretty(&self.stored)?;
        json.push(b'\n');
        write_json_atomic(&self.preference_path, &json)?;
        Ok(())
    }

    pub fn update(
        &mut self,
        patch: AppearancePreferencePatch,
    ) -> Result<AppearancePreference, ThemePaletteError> {
        if let Some(Some(ref id)) = patch.palette
            && !is_valid_palette_id(id)
        {
            return Err(ThemePaletteError::InvalidPaletteId(id.clone()));
        }
        if let Some(Some(ref light)) = patch.chat_background_light {
            validate_chat_background_hex(light)?;
        }
        if let Some(Some(ref dark)) = patch.chat_background_dark {
            validate_chat_background_hex(dark)?;
        }
        if let Some(Some(ref font)) = patch.interface_font
            && !is_valid_app_font_family(font)
        {
            return Err(ThemePaletteError::InvalidFontFamily(font.clone()));
        }
        if let Some(Some(ref font)) = patch.code_font
            && !is_valid_app_font_family(font)
        {
            return Err(ThemePaletteError::InvalidFontFamily(font.clone()));
        }

        let theme_touched = patch.appearance.is_some() || patch.palette.is_some();
        if let Some(app) = patch.appearance {
            self.stored.appearance = app;
        }
        if let Some(tw) = patch.transparent_window {
            self.stored.transparent_window = tw;
        }
        if let Some(pal) = patch.palette {
            self.stored.palette = pal;
        }
        if let Some(c) = patch.chat_background_light {
            self.stored.chat_background_light = c;
        }
        if let Some(c) = patch.chat_background_dark {
            self.stored.chat_background_dark = c;
        }
        if let Some(f) = patch.interface_font {
            self.stored.interface_font = f;
        }
        if let Some(f) = patch.code_font {
            self.stored.code_font = f;
        }
        self.stored.version = 1;
        self.stored.theme_chosen = self.stored.theme_chosen || theme_touched;
        self.save_atomic()?;
        Ok(self.effective_preference())
    }

    pub fn set_appearance(
        &mut self,
        appearance: AppAppearanceMode,
    ) -> Result<AppearancePreference, ThemePaletteError> {
        self.update(AppearancePreferencePatch {
            appearance: Some(appearance),
            ..AppearancePreferencePatch::default()
        })
    }

    pub fn set_palette(
        &mut self,
        palette_id: Option<String>,
    ) -> Result<AppearancePreference, ThemePaletteError> {
        self.update(AppearancePreferencePatch {
            palette: Some(palette_id),
            ..AppearancePreferencePatch::default()
        })
    }
}

type StoreUpdateCallback =
    Arc<dyn Fn(Vec<AppThemePalette>, OpenBotPalette) + Send + Sync + 'static>;

struct WatcherSharedState {
    dir: PathBuf,
    store: Arc<RwLock<AppearancePreferenceStore>>,
    store_callback: Option<StoreUpdateCallback>,
    reload_count: AtomicU64,
    generation: AtomicU64,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

impl WatcherSharedState {
    fn handle_directory_scan(&self) -> Vec<AppThemePalette> {
        let next = read_theme_palettes_dir(&self.dir);
        let (changed, effective) = {
            let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
            let changed = guard.refresh_palettes_with(next.clone());
            let effective = guard.effective_palette();
            (changed, effective)
        };
        if changed {
            self.reload_count.fetch_add(1, Ordering::AcqRel);
            if let Some(ref cb) = self.store_callback {
                cb(next.clone(), effective);
            }
        }
        next
    }

    fn schedule_debounced_scan(weak: Weak<Self>) {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let current_gen = shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(THEME_WATCHER_DEBOUNCE_MS));
            if let Some(shared) = weak.upgrade()
                && shared.generation.load(Ordering::Acquire) == current_gen
            {
                let _ = shared.handle_directory_scan();
            }
        });
    }
}

/// Live OS directory watcher (`40ms` debounce) over `<themes_dir>/*.json`.
#[derive(Clone)]
pub struct ThemeDirectoryWatcher {
    shared: Arc<WatcherSharedState>,
}

impl ThemeDirectoryWatcher {
    pub fn start_with_store(
        mut store: AppearancePreferenceStore,
        on_update: impl Fn(Vec<AppThemePalette>, OpenBotPalette) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let themes_dir = store.themes_dir().to_path_buf();
        fs::create_dir_all(&themes_dir).map_err(|e| e.to_string())?;
        store.load();

        let shared = Arc::new(WatcherSharedState {
            dir: themes_dir.clone(),
            store: Arc::new(RwLock::new(store)),
            store_callback: Some(Arc::new(on_update)),
            reload_count: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            watcher: Mutex::new(None),
        });

        let weak = Arc::downgrade(&shared);
        let mut watcher = RecommendedWatcher::new(
            move |event_res: notify::Result<notify::Event>| {
                if let Ok(event) = event_res
                    && !matches!(event.kind, EventKind::Access(_))
                {
                    WatcherSharedState::schedule_debounced_scan(Weak::clone(&weak));
                }
            },
            Config::default(),
        )
        .map_err(|e| e.to_string())?;

        watcher
            .watch(&themes_dir, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;

        *shared.watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
        Ok(Self { shared })
    }

    pub fn palettes(&self) -> Vec<AppThemePalette> {
        self.shared
            .store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .palettes()
            .to_vec()
    }

    pub fn effective_palette(&self) -> OpenBotPalette {
        self.shared
            .store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .effective_palette()
    }

    pub fn preference_store(&self) -> Arc<RwLock<AppearancePreferenceStore>> {
        Arc::clone(&self.shared.store)
    }

    pub fn reload_count(&self) -> u64 {
        self.shared.reload_count.load(Ordering::Acquire)
    }

    pub fn rescan_now(&self) -> Vec<AppThemePalette> {
        self.shared.handle_directory_scan()
    }

    pub fn stop(&self) {
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        *self.shared.watcher.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

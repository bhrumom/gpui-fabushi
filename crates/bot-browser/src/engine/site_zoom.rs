//! Chromium 17-step page zoom ladder and per-site persisted zoom store matching OpenCode (`site_zoom.rs`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Standard 17-step Chromium zoom stops (`25%`..`500%`).
pub const ZOOM_STEPS: &[f64] = &[
    0.25, 0.33, 0.50, 0.67, 0.75, 0.80, 0.90, 1.00, 1.10, 1.25, 1.50, 1.75, 2.00, 2.50, 3.00,
    4.00, 5.00,
];

pub fn zoom_step_in(current: f64) -> f64 {
    for &step in ZOOM_STEPS {
        if step > current + 0.005 {
            return step;
        }
    }
    *ZOOM_STEPS.last().unwrap_or(&5.0)
}

pub fn zoom_step_out(current: f64) -> f64 {
    for &step in ZOOM_STEPS.iter().rev() {
        if step < current - 0.005 {
            return step;
        }
    }
    *ZOOM_STEPS.first().unwrap_or(&0.25)
}

pub fn clamp_zoom(factor: f64) -> f64 {
    if !factor.is_finite() {
        return 1.0;
    }
    factor.clamp(0.25, 5.0)
}

/// Extracts lowercased `host[:port]` for per-site zoom persistence.
pub fn site_key_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

#[derive(Clone, Debug, Default)]
pub struct SiteZoomStore {
    levels: HashMap<String, f64>,
    storage_path: Option<PathBuf>,
}

impl SiteZoomStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let p = path.as_ref().to_path_buf();
        let levels = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, f64>>(&raw).ok())
            .unwrap_or_default();
        Self {
            levels,
            storage_path: Some(p),
        }
    }

    pub fn get(&self, url: &str) -> f64 {
        site_key_of(url)
            .and_then(|k| self.levels.get(&k).copied())
            .map(clamp_zoom)
            .unwrap_or(1.0)
    }

    pub fn set(&mut self, url: &str, zoom: f64) {
        let Some(site) = site_key_of(url) else {
            return;
        };
        let z = clamp_zoom(zoom);
        let changed = if (z - 1.0).abs() < 0.001 {
            self.levels.remove(&site).is_some()
        } else {
            self.levels.insert(site, z) != Some(z)
        };
        if changed {
            self.flush();
        }
    }

    fn flush(&self) {
        let Some(ref path) = self.storage_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(&self.levels) {
            let _ = std::fs::write(path, json);
        }
    }
}

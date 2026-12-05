//! Pure-Rust Browser Design Mode domain contracts shared across `browser-policy`,
//! `bot-browser`, desktop views, and orchestration layers without pulling in heavy runtime crates.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignViewport {
    pub width_px: u32,
    pub height_px: u32,
    /// Device scale factor scaled by 100 (e.g., `200` == 2.0x Retina).
    pub device_scale_factor_x100: u16,
    pub is_mobile: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignPin {
    pub pin_id: String,
    /// Normalized X coordinate in basis points (`0..=10_000`).
    pub x_norm_bp: u16,
    /// Normalized Y coordinate in basis points (`0..=10_000`).
    pub y_norm_bp: u16,
    pub selector: String,
    pub note: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignDiffMode {
    Overlay,
    SplitSwipe,
    OnionSkin,
    SideBySide,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignSourceMapRef {
    pub file_path: String,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignCaptureContract {
    pub url: String,
    pub viewport: DesignViewport,
    pub outer_html: String,
    #[serde(default)]
    pub computed_styles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_map: Option<DesignSourceMapRef>,
    pub captured_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignOverlaySpec {
    pub enabled: bool,
    pub diff_mode: DesignDiffMode,
    pub opacity_percent: u8,
    pub show_spacing_guides: bool,
    #[serde(default)]
    pub pins: Vec<DesignPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignModeSpec {
    pub workspace_id: String,
    pub viewport: DesignViewport,
    pub overlay: DesignOverlaySpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_capture: Option<DesignCaptureContract>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesignModeError {
    InvalidViewport,
    InvalidOpacity(u8),
    PinOutOfBounds(String),
    EmptyCaptureUrl,
}

impl fmt::Display for DesignModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidViewport => {
                f.write_str("viewport dimensions and scale factor must be non-zero")
            }
            Self::InvalidOpacity(v) => write!(f, "overlay opacity {v} exceeds 100%"),
            Self::PinOutOfBounds(id) => {
                write!(
                    f,
                    "design pin '{id}' has normalized coordinate outside 0..=10000"
                )
            }
            Self::EmptyCaptureUrl => f.write_str("design capture URL cannot be empty"),
        }
    }
}

impl Error for DesignModeError {}

impl DesignModeSpec {
    pub fn validate(&self) -> Result<(), DesignModeError> {
        if self.viewport.width_px == 0
            || self.viewport.height_px == 0
            || self.viewport.device_scale_factor_x100 == 0
        {
            return Err(DesignModeError::InvalidViewport);
        }
        if self.overlay.opacity_percent > 100 {
            return Err(DesignModeError::InvalidOpacity(
                self.overlay.opacity_percent,
            ));
        }
        for pin in &self.overlay.pins {
            if pin.x_norm_bp > 10_000 || pin.y_norm_bp > 10_000 {
                return Err(DesignModeError::PinOutOfBounds(pin.pin_id.clone()));
            }
        }
        if let Some(cap) = &self.last_capture
            && cap.url.trim().is_empty()
        {
            return Err(DesignModeError::EmptyCaptureUrl);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> DesignModeSpec {
        DesignModeSpec {
            workspace_id: "ws-1".to_string(),
            viewport: DesignViewport {
                width_px: 1440,
                height_px: 900,
                device_scale_factor_x100: 200,
                is_mobile: false,
            },
            overlay: DesignOverlaySpec {
                enabled: true,
                diff_mode: DesignDiffMode::OnionSkin,
                opacity_percent: 50,
                show_spacing_guides: true,
                pins: vec![DesignPin {
                    pin_id: "p1".to_string(),
                    x_norm_bp: 5_000,
                    y_norm_bp: 5_000,
                    selector: "#hero".to_string(),
                    note: "align".to_string(),
                    resolved: false,
                }],
            },
            last_capture: Some(DesignCaptureContract {
                url: "https://example.com".to_string(),
                viewport: DesignViewport {
                    width_px: 1440,
                    height_px: 900,
                    device_scale_factor_x100: 200,
                    is_mobile: false,
                },
                outer_html: "<div></div>".to_string(),
                computed_styles: BTreeMap::new(),
                screenshot_sha256: None,
                source_map: Some(DesignSourceMapRef {
                    file_path: "src/App.tsx".to_string(),
                    line: 12,
                    column: Some(4),
                    component_name: Some("App".to_string()),
                }),
                captured_at_ms: 1_700_000_000_000,
            }),
        }
    }

    #[test]
    fn validates_design_mode_spec_invariants() {
        let mut spec = sample_spec();
        assert_eq!(spec.validate(), Ok(()));

        spec.overlay.opacity_percent = 101;
        assert_eq!(spec.validate(), Err(DesignModeError::InvalidOpacity(101)));

        spec.overlay.opacity_percent = 50;
        spec.overlay.pins[0].x_norm_bp = 10_001;
        assert_eq!(
            spec.validate(),
            Err(DesignModeError::PinOutOfBounds("p1".to_string()))
        );

        spec.overlay.pins[0].x_norm_bp = 5_000;
        spec.viewport.width_px = 0;
        assert_eq!(spec.validate(), Err(DesignModeError::InvalidViewport));

        spec.viewport.width_px = 1440;
        if let Some(cap) = spec.last_capture.as_mut() {
            cap.url = "   ".to_string();
        }
        assert_eq!(spec.validate(), Err(DesignModeError::EmptyCaptureUrl));
    }
}

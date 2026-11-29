//! Browser device viewport emulation presets & fit math matching OpenCode (`device.rs`, `device.luau`).
//! Shared with `apps/browser-engine` via `#[path = "..."]` so wire types never drift.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Desktop,
    Phone,
    Tablet,
    WindowsTablet,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub width: u16,
    pub height: u16,
    pub preset: Option<String>,
    pub profile: Profile,
    /// `None` fits the available area; a manual scale (e.g. `0.5`..`2.0`) may overflow it.
    pub scale: Option<f32>,
}

impl Device {
    pub fn fit(&self, area: [f32; 2]) -> f32 {
        self.scale.unwrap_or_else(|| {
            (area[0].floor().max(1.0) / self.width as f32)
                .min(area[1].floor().max(1.0) / self.height as f32)
                .min(1.0)
        })
    }

    pub fn rotated(&self) -> Self {
        Self {
            width: self.height,
            height: self.width,
            preset: self.preset.clone(),
            profile: self.profile,
            scale: self.scale,
        }
    }
}

/// Device preset descriptor matching OpenCode's `QUICK_PRESETS` and `MORE_DEVICES` (`device.luau`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevicePreset {
    pub id: &'static str,
    pub label: &'static str,
    pub width: u16,
    pub height: u16,
    pub profile: Profile,
}

pub const QUICK_DEVICE_PRESETS: &[DevicePreset] = &[
    DevicePreset { id: "galaxy-s26", label: "Galaxy S26", width: 360, height: 780, profile: Profile::Phone },
    DevicePreset { id: "iphone-18-pro", label: "iPhone 18 Pro", width: 402, height: 874, profile: Profile::Phone },
    DevicePreset { id: "ipad-air-11", label: "iPad Air 11\"", width: 820, height: 1180, profile: Profile::Tablet },
    DevicePreset { id: "laptop", label: "Laptop", width: 1280, height: 720, profile: Profile::Desktop },
    DevicePreset { id: "desktop", label: "Desktop", width: 1440, height: 900, profile: Profile::Desktop },
];

pub const MORE_DEVICE_PRESETS: &[DevicePreset] = &[
    DevicePreset { id: "iphone-se", label: "iPhone SE", width: 375, height: 667, profile: Profile::Phone },
    DevicePreset { id: "iphone-16", label: "iPhone 16", width: 393, height: 852, profile: Profile::Phone },
    DevicePreset { id: "iphone-17e", label: "iPhone 17e", width: 390, height: 844, profile: Profile::Phone },
    DevicePreset { id: "iphone-16-pro-max", label: "iPhone 16 Pro Max", width: 440, height: 956, profile: Profile::Phone },
    DevicePreset { id: "iphone-duo-closed", label: "iPhone Duo (Closed)", width: 466, height: 678, profile: Profile::Phone },
    DevicePreset { id: "iphone-duo-open", label: "iPhone Duo (Open)", width: 951, height: 669, profile: Profile::Phone },
    DevicePreset { id: "compact-phone", label: "Compact Phone", width: 360, height: 800, profile: Profile::Phone },
    DevicePreset { id: "pixel-10", label: "Pixel 10", width: 412, height: 924, profile: Profile::Phone },
    DevicePreset { id: "pixel-9-pro-fold", label: "Pixel 9 Pro Fold", width: 412, height: 922, profile: Profile::Phone },
    DevicePreset { id: "ipad-mini-a20-pro", label: "iPad mini", width: 756, height: 1158, profile: Profile::Tablet },
    DevicePreset { id: "ipad-pro-13", label: "iPad Pro 13\"", width: 1032, height: 1376, profile: Profile::Tablet },
    DevicePreset { id: "surface-pro-10", label: "Surface Pro 10", width: 960, height: 1440, profile: Profile::WindowsTablet },
];

pub const DEVICE_SCALE_OPTIONS: &[f32] = &[0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

pub fn find_device_preset(id: &str) -> Option<&'static DevicePreset> {
    QUICK_DEVICE_PRESETS
        .iter()
        .chain(MORE_DEVICE_PRESETS.iter())
        .find(|p| p.id == id)
}

pub fn valid_device_dimension(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u16 = trimmed.parse().ok()?;
    (1..=4096).contains(&val).then_some(val)
}

impl DevicePreset {
    pub fn to_device(&self, scale: Option<f32>) -> Device {
        Device {
            width: self.width,
            height: self.height,
            preset: Some(self.id.to_owned()),
            profile: self.profile,
            scale,
        }
    }
}

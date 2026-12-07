use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[derive(Debug, Default)]
pub struct DisplayPrivacyManager {
    active_display_index: AtomicU32,
    privacy_enabled: AtomicBool,
    privacy_message: Mutex<Option<String>>,
    virtual_displays: Mutex<Vec<DisplayInfoDto>>,
}

impl DisplayPrivacyManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_display_index(&self) -> u32 {
        self.active_display_index.load(Ordering::SeqCst)
    }

    pub fn switch_display(&self, display_index: u32) -> EngineResult<u32> {
        self.active_display_index.store(display_index, Ordering::SeqCst);
        Ok(display_index)
    }

    pub fn set_privacy_screen(&self, enabled: bool, message: Option<String>) -> EngineResult<bool> {
        if !is_headless_test_env() {
            if enabled {
                return Err(RemoteEngineError::Unavailable(
                    "OS display privacy curtain driver is not active on this host".to_string(),
                ));
            }
            self.privacy_enabled.store(false, Ordering::SeqCst);
            *self.privacy_message.lock() = None;
            return Ok(false);
        }
        self.privacy_enabled.store(enabled, Ordering::SeqCst);
        *self.privacy_message.lock() = message;
        Ok(enabled)
    }

    pub fn is_privacy_screen_enabled(&self) -> bool {
        self.privacy_enabled.load(Ordering::SeqCst)
    }

    pub fn privacy_message(&self) -> Option<String> {
        self.privacy_message.lock().clone()
    }

    pub fn create_virtual_display(
        &self,
        width: u32,
        height: u32,
        refresh_hz: u32,
    ) -> EngineResult<DisplayInfoDto> {
        if !is_headless_test_env() {
            return Err(RemoteEngineError::Unavailable(
                "OS virtual display driver (CGVirtualDisplay / IDD) is not active on this host"
                    .to_string(),
            ));
        }
        let mut list = self.virtual_displays.lock();
        let id = 1000 + list.len() as u32;
        let w = width.max(640);
        let h = height.max(480);
        let dto = DisplayInfoDto {
            display_id: id,
            name: format!("Fabushi Virtual Display {id}"),
            width: w,
            height: h,
            scale_factor_x100: 100,
            is_primary: false,
            is_virtual: true,
            refresh_hz: refresh_hz.max(30),
            origin_x: (list.len() as i32 + 1) * 1920,
            origin_y: 0,
            logical_width: w,
            logical_height: h,
            native_display_id: id,
        };
        list.push(dto.clone());
        Ok(dto)
    }

    pub fn remove_virtual_display(&self, display_id: u32) -> bool {
        let mut list = self.virtual_displays.lock();
        let before = list.len();
        list.retain(|d| d.display_id != display_id);
        list.len() < before
    }

    pub fn virtual_displays(&self) -> Vec<DisplayInfoDto> {
        self.virtual_displays.lock().clone()
    }
}

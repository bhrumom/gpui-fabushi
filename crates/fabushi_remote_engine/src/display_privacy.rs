use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use fabushi_proto::remote_control_contracts::DisplayInfoDto;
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



    pub fn virtual_displays(&self) -> Vec<DisplayInfoDto> {
        self.virtual_displays.lock().clone()
    }
}

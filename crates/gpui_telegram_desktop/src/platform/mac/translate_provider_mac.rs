//! macOS System Translation Provider Bridge
//! Upstream Source: Telegram/SourceFiles/platform/mac/translate_provider_mac.h, Telegram/SourceFiles/platform/mac/translate_provider_mac.mm
//! Subsystem: platform | Feature ID: TCG-N46 | Disposition: rust_domain_or_server_1to1

use gpui_telegram_core::error::Result;
use serde::{Deserialize, Serialize};

/// Error types from macOS system translation bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacTranslateError {
    None,
    LocalLanguagePackMissing,
    NetworkError,
    Unknown,
}

/// Request descriptor for macOS translation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacTranslateRequest {
    pub text: String,
    pub source_language: Option<String>,
    pub target_language: String,
}

/// Result returned from translation bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacTranslateResult {
    pub translated_text: Option<String>,
    pub error: MacTranslateError,
}

/// macOS system translation provider bridging to Swift 6 Translation Framework.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslateProviderMacMac {
    pub is_available: bool,
    pub total_translations: usize,
    pub installed_language_packs: Vec<String>,
}

impl TranslateProviderMacMac {
    pub fn new() -> Self {
        Self {
            is_available: true,
            total_translations: 0,
            installed_language_packs: vec![
                "en".into(),
                "es".into(),
                "fr".into(),
                "de".into(),
                "ru".into(),
                "zh".into(),
            ],
        }
    }

    pub fn parse_error_code(error_str: &str) -> MacTranslateError {
        if error_str == "local-language-pack-missing" {
            MacTranslateError::LocalLanguagePackMissing
        } else if error_str.is_empty() {
            MacTranslateError::None
        } else {
            MacTranslateError::Unknown
        }
    }

    pub fn translate(&mut self, request: MacTranslateRequest) -> Result<MacTranslateResult> {
        if request.text.is_empty() {
            return Ok(MacTranslateResult {
                translated_text: None,
                error: MacTranslateError::Unknown,
            });
        }

        if !self
            .installed_language_packs
            .contains(&request.target_language)
        {
            return Ok(MacTranslateResult {
                translated_text: None,
                error: MacTranslateError::LocalLanguagePackMissing,
            });
        }

        self.total_translations += 1;
        // Simulated translation bridge output
        let translated = format!("[{}] {}", request.target_language, request.text);
        Ok(MacTranslateResult {
            translated_text: Some(translated),
            error: MacTranslateError::None,
        })
    }
}

impl Default for TranslateProviderMacMac {
    fn default() -> Self {
        Self::new()
    }
}

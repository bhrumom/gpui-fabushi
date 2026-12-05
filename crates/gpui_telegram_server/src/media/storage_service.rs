use crate::media::cas_store::CasStore;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_media::range_stream::ByteRange;
use std::path::PathBuf;

/// High-level media storage service integrating Content-Addressable Storage (CAS).
#[derive(Debug, Clone)]
pub struct MediaStorageService {
    cas: CasStore,
}

impl MediaStorageService {
    /// Initializes a media storage service with default path `./data`.
    pub fn new() -> Self {
        let base_dir = std::env::var("MEDIA_STORAGE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        Self {
            cas: CasStore::new(base_dir),
        }
    }

    /// Accessor to the underlying CAS store.
    pub fn cas(&self) -> &CasStore {
        &self.cas
    }

    /// Stores raw media blob under its SHA-256 hash.
    pub fn store(&self, _sha256_hash: String, data: Vec<u8>) -> Result<()> {
        self.cas.store_blob_sync(&data)?;
        Ok(())
    }
}

impl Default for MediaStorageService {
    fn default() -> Self {
        Self::new()
    }
}

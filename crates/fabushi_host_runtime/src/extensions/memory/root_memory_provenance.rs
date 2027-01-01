use std::path::{Path, PathBuf};
use sha2::{Digest, Sha256};

pub const CANONICAL_ROOT_MEMORY_FILENAME: &str = "MEMORY.md";
pub const LEGACY_ROOT_MEMORY_FILENAME: &str = "memory.md";
pub const ROOT_MEMORY_REPAIR_RELATIVE_DIR: &str = ".openclaw-repair/root-memory";







#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryArtifactOriginClass {
    Agent,
    Untrusted,
}

impl MemoryArtifactOriginClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Untrusted => "untrusted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryArtifactProvenance {
    pub file_hash: String,
    pub origin_class: MemoryArtifactOriginClass,
    pub observed_at: u64,
    pub session_id: Option<String>,
    pub session_key: Option<String>,
}


//! Unified Fabushi Skills subsystem (`FabushiSkillsManager`).
//!
//! Provides progressive-disclosure indexing with hard entry/token budgets,
//! static security scanning, human-approved [`SkillWriteProposal`] queues,
//! and transactional atomic installation with automatic rollback under
//! `~/.fabushi/skills/<slug>/SKILL.md` (with read-only legacy fallback).

pub mod manager;
mod scanner;

pub use manager::{
    DEFAULT_SKILL_INDEX_MAX_ENTRIES, DEFAULT_SKILL_INDEX_MAX_TOKENS, FabushiSkillsManager,
    SkillIndexBudget, SkillIndexEntry, SkillProgressiveIndex, SkillProposalStatus,
    SkillScanFinding, SkillScanReport, SkillScanSeverity, SkillWriteProposal, SkillsError,
    scan_skill_content,
};

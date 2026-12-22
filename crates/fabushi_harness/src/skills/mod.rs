//! Unified Fabushi Skills subsystem (`FabushiSkillsManager`).
//!
//! Provides progressive-disclosure indexing with hard entry/token budgets,
//! static security scanning, human-approved [`SkillWriteProposal`] queues,
//! and transactional atomic installation with automatic rollback under
//! `~/.fabushi/skills/<slug>/SKILL.md` (with read-only legacy fallback).

pub mod manager;
pub mod routing;
mod scanner;

pub use manager::{
    DEFAULT_SKILL_INDEX_MAX_ENTRIES, DEFAULT_SKILL_INDEX_MAX_TOKENS, FabushiSkillsManager,
    SkillIndexBudget, SkillIndexEntry, SkillProgressiveIndex, SkillProposalStatus,
    SkillScanFinding, SkillScanReport, SkillScanSeverity, SkillWriteProposal, SkillsError,
    scan_skill_content,
};
pub use routing::{
    DeferredSkillDescriptor, MAX_ASSIGNED_SKILLS_PER_STEP, MAX_SKILL_DESCRIPTION_CHARS,
    ParsedSkillDocument, PlannerSkillCatalogEntry, SkillExecutionProfile, SkillKind,
    SkillRoleRouter, SkillRoutingError, extract_markdown_h2_section, parse_skill_document,
};

use std::path::PathBuf;
use std::sync::Arc;

use crate::extensions::inference::production::ProductionInferenceExtension;
use crate::extensions::telemetry::host_telemetry_service::HostStructuredLogTelemetry;
use crate::extensions::telemetry::memory_synthesis_telemetry::{
    MemorySynthesisReport,
};
use crate::extensions::telemetry::sand_error_tags::SandErrorValue;
use crate::storage::agent_paths::get_sand_agents_root_dir;

use super::extension::{HostMemoryExtension, start_memory_extension};
use super::memory_service::{
    FileMemoryStore, MemoryService, SynthesisApplyResult, SynthesisChange, SynthesisSnapshot,
};
use super::memory_synthesis_service::{
    MemorySynthesisOptions, MemorySynthesisService, SynthesisCancelSignal,
    SynthesisProposalRequest, SynthesisReport, SynthesisReportOutcome, SynthesisTarget,
    SynthesisVerificationRequest, parse_json_object, synthesis_request_json,
    synthesis_system_prompt, verification_request_json, verification_system_prompt,
};


pub fn memory_synthesis_telemetry_report(report: &SynthesisReport) -> MemorySynthesisReport {
    match report.outcome {
        SynthesisReportOutcome::Committed | SynthesisReportOutcome::NoWork => {
            MemorySynthesisReport::Ok {
                duration_ms: report.duration_ms as f64,
                item_count: report.change_count as i64,
            }
        }
        SynthesisReportOutcome::Dropped => MemorySynthesisReport::Shed {
            cause: SandErrorValue::new("SAND-E0412"),
            item_count: report.evidence_count as i64,
        },
        SynthesisReportOutcome::InvalidOutput => MemorySynthesisReport::Failed {
            cause: SandErrorValue::new("SAND-E0409"),
            duration_ms: report.duration_ms as f64,
            item_count: report.change_count as i64,
        },
        SynthesisReportOutcome::Rejected => MemorySynthesisReport::Failed {
            cause: SandErrorValue::new("SAND-E0410"),
            duration_ms: report.duration_ms as f64,
            item_count: report.change_count as i64,
        },
        SynthesisReportOutcome::Stale => MemorySynthesisReport::Failed {
            cause: SandErrorValue::new("SAND-E0411"),
            duration_ms: report.duration_ms as f64,
            item_count: report.change_count as i64,
        },
        SynthesisReportOutcome::Failed => MemorySynthesisReport::Failed {
            cause: SandErrorValue::new("SAND-E0413"),
            duration_ms: report.duration_ms as f64,
            item_count: report.change_count as i64,
        },
    }
}

struct ProductionSynthesisTarget {
    agent_id: String,
    store: FileMemoryStore,
    service: Arc<MemoryService>,
}

impl SynthesisTarget for ProductionSynthesisTarget {
    fn prepare_synthesis(&self) -> SynthesisSnapshot {
        self.store.prepare_synthesis()
    }

    fn apply_synthesis(
        &self,
        snapshot: &SynthesisSnapshot,
        changes: &[SynthesisChange],
        now_ms: i64,
    ) -> SynthesisApplyResult {
        self.service.apply_synthesis_with_gate(
            &self.agent_id,
            &self.store,
            snapshot,
            changes,
            now_ms,
        )
    }

    fn has_memories(&self) -> bool {
        self.store.has_memories()
    }

    fn is_temporal_review_due(&self, now_ms: i64) -> bool {
        self.store.is_temporal_review_due(now_ms)
    }

    fn mark_temporal_review(&self, now_ms: i64) {
        let _ = self.store.mark_temporal_review(now_ms);
    }
}


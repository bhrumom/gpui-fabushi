//! OCRM Session Work Admission Submodule (OCRM-MODULAR-01)
//!
//! Decomposed from `production.rs` to satisfy single responsibility
//! and cohesive file size budget. Implements `ProductionSessionWorkers` work admission,
//! media custody, session work archiving, and result commitment fences.

use std::path::Path;

use super::agent_db::{SessionWorkAdmissionRecord, SessionWorkResultCommitOutcome};
use super::production::ProductionSessionWorkers;

impl ProductionSessionWorkers {
    /// Reject new session-owned writes while the existing deletion owner has
    /// custody of the agent directory. Deletion itself uses its own file and
    /// store owner path and does not call these transcript mutation wrappers.
    pub fn assert_agent_work_admission(&self, agent_id: &str) -> Result<(), String> {
        self.with_agent_filesystem_mutation(agent_id, || {
            self.assert_agent_work_admission_locked(agent_id)
        })
    }

    /// Admission check for callers that already hold the per-agent
    /// filesystem/deletion boundary. This must not call the public admission
    /// facade, because that facade intentionally acquires the same mutex.
    pub(crate) fn assert_agent_work_admission_locked(&self, agent_id: &str) -> Result<(), String> {
        if self.is_agent_being_deleted(agent_id) {
            return Err(format!(
                "agent {agent_id} deletion cleanup is pending; new session work is not admitted"
            ));
        }
        self.existing_session_db_path(agent_id)?;
        let Some(record) = self
            .open_agent_db_owner_locked(agent_id)?
            .read_session_work_admission()
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        let expected_session_key = format!("agent:{agent_id}:main");
        if record.session_id != agent_id
            || record.session_key != expected_session_key
            || record.lifecycle_revision.trim().is_empty()
        {
            return Err(format!(
                "agent {agent_id} session admission identity is malformed"
            ));
        }
        if record.deletion_pending {
            return Err(format!(
                "agent {agent_id} durable deletion cleanup is pending; new session work is not admitted"
            ));
        }
        Ok(())
    }

    pub(crate) fn assert_agent_transcript_write_admission_locked(
        &self,
        agent_id: &str,
    ) -> Result<(), String> {
        self.assert_agent_work_admission_locked(agent_id)?;
        if self
            .open_agent_db_owner_locked(agent_id)?
            .read_session_work_admission()
            .map_err(|error| error.to_string())?
            .is_some_and(|record| record.archived_at_ms.is_some())
        {
            return Err(format!(
                "agent {agent_id} session is archived; agent-only transcript writes are not admitted"
            ));
        }
        Ok(())
    }

    pub fn ensure_main_session_work_admission(&self, agent_id: &str) -> Result<(), String> {
        self.with_agent_filesystem_mutation(agent_id, || {
            self.ensure_main_session_work_admission_locked(agent_id)
        })
    }

    fn ensure_main_session_work_admission_locked(&self, agent_id: &str) -> Result<(), String> {
        let db = self.open_agent_db_owner_locked(agent_id)?;
        let expected_session_key = format!("agent:{agent_id}:main");
        if let Some(record) = db
            .read_session_work_admission()
            .map_err(|error| error.to_string())?
        {
            if record.session_id != agent_id
                || record.session_key != expected_session_key
                || record.lifecycle_revision.trim().is_empty()
            {
                return Err(format!(
                    "agent {agent_id} session admission identity is malformed"
                ));
            }
            return Ok(());
        }
        let lifecycle_revision = db
            .ensure_lifecycle_revision()
            .map_err(|error| error.to_string())?;
        let record = SessionWorkAdmissionRecord {
            session_key: format!("agent:{agent_id}:main"),
            session_id: agent_id.to_string(),
            lifecycle_revision,
            deletion_pending: false,
            archived_at_ms: None,
            archived_by: None,
            archive_reason: None,
            admitted_work_id: None,
            admitted_media_work_id: None,
            admitted_media_paths: Vec::new(),
            terminal_result_idempotency_key: None,
            provider_review_id: None,
            provider_review_phase: None,
            provider_review_continuation_run_id: None,
            provider_review: None,
        };
        let changed = db
            .compare_and_set_session_work_admission(None, &record)
            .map_err(|error| error.to_string())?;
        if changed {
            return Ok(());
        }
        let current = db
            .read_session_work_admission()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "agent {agent_id} session admission creation lost its race without a record"
                )
            })?;
        if current.session_id != agent_id
            || current.session_key != expected_session_key
            || current.lifecycle_revision.trim().is_empty()
        {
            return Err(format!(
                "agent {agent_id} session admission identity is malformed after create race"
            ));
        }
        Ok(())
    }

    pub fn assert_session_work_admission(
        &self,
        agent_id: &str,
        session_key: Option<&str>,
    ) -> Result<(), String> {
        self.assert_agent_work_admission(agent_id)?;
        let Some(session_key) = session_key.map(str::trim).filter(|value| !value.is_empty())
        else {
            return Ok(());
        };
        let Some(record) = self.read_session_work_admission(agent_id)? else {
            return Ok(());
        };
        if record.session_key != session_key {
            return Err(format!(
                "session work admission key mismatch: expected {}, got {}",
                record.session_key, session_key
            ));
        }
        if record.archived_at_ms.is_some() {
            return Err(format!(
                "session {session_key} is archived and does not admit new work"
            ));
        }
        Ok(())
    }





    pub fn read_session_work_admission(
        &self,
        agent_id: &str,
    ) -> Result<Option<SessionWorkAdmissionRecord>, String> {
        if agent_id.trim().is_empty() {
            return Err("session admission read requires a non-empty agent identity".into());
        }
        let record = self
            .open_agent_db_owner(agent_id)?
            .read_session_work_admission()
            .map_err(|error| error.to_string())?;
        let Some(record) = record else {
            return Ok(None);
        };
        let expected_session_key = format!("agent:{agent_id}:main");
        if record.session_id != agent_id
            || record.session_key != expected_session_key
            || record.lifecycle_revision.trim().is_empty()
        {
            return Err(format!(
                "agent {agent_id} session admission identity is malformed"
            ));
        }
        Ok(Some(record))
    }


    pub fn compare_and_set_session_work_admission(
        &self,
        agent_id: &str,
        expected_lifecycle_revision: Option<&str>,
        next: &SessionWorkAdmissionRecord,
    ) -> Result<bool, String> {
        self.with_agent_admitted_filesystem_mutation(agent_id, || {
            self.open_agent_db_owner_locked(agent_id)?
                .compare_and_set_session_work_admission(expected_lifecycle_revision, next)
                .map_err(|error| error.to_string())
        })
    }


    pub fn transition_session_work_archive(
        &self,
        agent_id: &str,
        session_key: &str,
        expected_session_id: &str,
        expected_lifecycle_revision: Option<&str>,
        archived: bool,
        archived_by: Option<&str>,
        archive_reason: Option<&str>,
        archived_at_ms: f64,
    ) -> Result<SessionWorkAdmissionRecord, String> {
        let expected_key = format!("agent:{agent_id}:main");
        if session_key.trim() != expected_key {
            return Err("session archive transition requires the canonical main session key".into());
        }
        self.with_agent_filesystem_mutation(agent_id, || {
            self.assert_agent_work_admission_locked(agent_id)?;
            self.ensure_main_session_work_admission_locked(agent_id)?;
            self.open_agent_db_owner_locked(agent_id)?
                .transition_session_work_archive(
                    session_key,
                    expected_session_id,
                    expected_lifecycle_revision,
                    archived,
                    archived_by,
                    archive_reason,
                    archived_at_ms,
                )
                .map_err(|error| error.to_string())
        })
    }

    pub fn commit_session_work_result(
        &self,
        agent_id: &str,
        session_key: &str,
        expected_lifecycle_revision: &str,
        work_id: &str,
        idempotency_key: &str,
        content: &str,
        sent_message_count: usize,
    ) -> Result<SessionWorkResultCommitOutcome, String> {
        self.with_agent_admitted_filesystem_mutation(agent_id, || {
            self.open_agent_db_owner_locked(agent_id)?
                .commit_session_work_result(
                    session_key,
                    expected_lifecycle_revision,
                    work_id,
                    idempotency_key,
                    content,
                    sent_message_count,
                )
                .map_err(|error| error.to_string())
        })
    }


}

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::sand_ack_obligation_store::{
    AckObligation, RecordSendOutcome, SandAckObligationStore,
};
use crate::extensions::telemetry::queue_telemetry_mappers::AckObligationReport;
use crate::extensions::telemetry::turn_empty_delivery_telemetry::TurnEmptyDeliveryReport;

pub const MAX_ACK_REDRIVES: u64 = 3;
pub const ACK_REDRIVE_IDLE_DELAY_MS: u64 = 5_000;

pub type AckObligationTelemetryReporter =
    Arc<dyn Fn(&AckObligationReport) + Send + Sync + 'static>;

pub fn build_ack_redrive_prompt() -> &'static str {
    "[System recovery] The user sent one or more messages that were never visibly acknowledged — the turns handling them were interrupted, or the app restarted before a reply went out. Their newest message may be MISSING from your context entirely. Respond now by actually invoking the SendMessage tool: if you can see their latest message and already completed what it asked, send a brief confirmation with the result; if you can see it but the work is not done, acknowledge them and continue the work; if you cannot be certain what they last asked, say you may have missed their latest message and ask them to resend it — NEVER guess or claim completion of work you cannot see. Plain assistant text is NEVER shown to the user; only a real SendMessage tool invocation reaches them. Do NOT end this turn with only thinking, an empty reply, or a plan to send later — ending the turn without a real SendMessage invocation delivers nothing and is a failure. Invoke SendMessage now, even if all you can send is a brief status update."
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckRedriveTrigger {
    Boot,
    Idle,
}

impl AckRedriveTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AckRedriveSchedule {
    pub trigger: AckRedriveTrigger,
    pub due_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AckRedrivePreparation {
    Missing,
    Ready(AckObligation),
    LostAgentDeleted(AckObligation),
    LostMaxRedrives(AckObligation),
}



#[derive(Debug, Clone, PartialEq)]
pub struct AckReservation {
    pub ack_token: String,
    pub obligation: AckObligation,
    pub created: bool,
}

#[derive(Debug, Clone)]
struct ReservationState {
    agent_id: String,
    previous: Option<AckObligation>,
    recorded: AckObligation,
}

/// Frozen Grok SendAckGuard translated to Rust RAII.
///
/// The guard is armed only after a durable user echo has been accepted. If the
/// surrounding send path exits before the ordinary record_send call sticks, Drop
/// recreates the obligation best-effort. An already-recorded obligation is never
/// coalesced a second time by the guard.
fn frozen_count(value: f64) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    value.max(0.0).round().min(i64::MAX as f64) as i64
}

fn wall_clock_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64() * 1_000.0)
        .unwrap_or_default()
}

pub struct AckSendGuard {
    obligations: Arc<AckObligations>,
    agent_id: String,
    accepted_at_ms: f64,
    armed: bool,
}

impl AckSendGuard {
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }
}

impl Drop for AckSendGuard {
    fn drop(&mut self) {
        if !self.armed || self.obligations.store.get(&self.agent_id).is_some() {
            return;
        }
        let _ = self
            .obligations
            .record_send(&self.agent_id, self.accepted_at_ms);
    }
}

pub struct AckObligations {
    store: SandAckObligationStore,
    reservations: Mutex<HashMap<String, ReservationState>>,
    redrive_schedules: Mutex<HashMap<String, AckRedriveSchedule>>,
    telemetry_reporter: Mutex<Option<AckObligationTelemetryReporter>>,
}

impl AckObligations {
    pub fn new(root_dir: impl AsRef<Path>) -> Self {
        Self {
            store: SandAckObligationStore::new(root_dir),
            reservations: Mutex::new(HashMap::new()),
            redrive_schedules: Mutex::new(HashMap::new()),
            telemetry_reporter: Mutex::new(None),
        }
    }

    pub fn store(&self) -> &SandAckObligationStore {
        &self.store
    }

    pub fn set_telemetry_reporter(&self, reporter: Option<AckObligationTelemetryReporter>) {
        if let Ok(mut slot) = self.telemetry_reporter.lock() {
            *slot = reporter;
        }
    }

    /// Settle process-local redrive state while preserving durable obligations
    /// that must survive Host restart.
    pub fn dispose(&self) {
        if let Ok(mut reservations) = self.reservations.lock() {
            reservations.clear();
        }
        if let Ok(mut schedules) = self.redrive_schedules.lock() {
            schedules.clear();
        }
        self.set_telemetry_reporter(None);
    }

    fn report_telemetry(&self, report: AckObligationReport) {
        let reporter = self
            .telemetry_reporter
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        if let Some(reporter) = reporter {
            reporter(&report);
        }
    }

    fn report_recorded(&self, outcome: &RecordSendOutcome, at_ms: f64) {
        self.report_telemetry(AckObligationReport {
            conversation_id: outcome.obligation.agent_id.clone(),
            outcome: if outcome.created { "created" } else { "coalesced" }.into(),
            age_ms: Some((at_ms - outcome.obligation.created_at_ms).max(0.0)),
            coalesced_count: Some(frozen_count(outcome.obligation.coalesced_count)),
            redrive_attempts: None,
            time_to_first_visible_ack_ms: None,
            interrupt_to_replacement_ack_ms: None,
            reason: None,
        });
    }


    pub fn record_send(
        &self,
        agent_id: &str,
        at_ms: f64,
    ) -> io::Result<RecordSendOutcome> {
        self.clear_redrive_timer(agent_id);
        let outcome = self.store.record_send(agent_id, at_ms)?;
        self.report_recorded(&outcome, at_ms);
        Ok(outcome)
    }






    pub fn record_interrupt(&self, agent_id: &str, at_ms: f64) -> io::Result<bool> {
        self.store.record_interrupt(agent_id, at_ms)
    }

    pub fn record_redrive_attempt(&self, agent_id: &str) -> io::Result<Option<AckObligation>> {
        self.store.record_redrive_attempt(agent_id)
    }

    pub fn pending_obligations(&self) -> Vec<AckObligation> {
        self.store.list()
    }

    pub fn arm_redrive_timer(
        &self,
        agent_id: &str,
        trigger: AckRedriveTrigger,
        now_ms: u64,
    ) -> bool {
        if agent_id.trim().is_empty() || self.store.get(agent_id).is_none() {
            return false;
        }
        let Ok(mut schedules) = self.redrive_schedules.lock() else {
            return false;
        };
        schedules.insert(
            agent_id.to_string(),
            AckRedriveSchedule {
                trigger,
                due_at_ms: now_ms.saturating_add(ACK_REDRIVE_IDLE_DELAY_MS),
            },
        );
        true
    }



    pub fn redrive_schedule(&self, agent_id: &str) -> Option<AckRedriveSchedule> {
        self.redrive_schedules
            .lock()
            .ok()
            .and_then(|schedules| schedules.get(agent_id).copied())
    }


    pub fn clear_redrive_timer(&self, agent_id: &str) -> bool {
        self.redrive_schedules
            .lock()
            .map(|mut schedules| schedules.remove(agent_id).is_some())
            .unwrap_or(false)
    }

    pub fn prepare_redrive(
        &self,
        agent_id: &str,
        agent_exists: bool,
    ) -> io::Result<AckRedrivePreparation> {
        let Some(obligation) = self.store.get(agent_id) else {
            return Ok(AckRedrivePreparation::Missing);
        };
        if !agent_exists {
            self.store.clear(agent_id)?;
            return Ok(AckRedrivePreparation::LostAgentDeleted(obligation));
        }
        if obligation.redrive_attempts >= MAX_ACK_REDRIVES as f64 {
            self.store.clear(agent_id)?;
            return Ok(AckRedrivePreparation::LostMaxRedrives(obligation));
        }
        Ok(match self.store.record_redrive_attempt(agent_id)? {
            Some(bumped) => AckRedrivePreparation::Ready(bumped),
            None => AckRedrivePreparation::Missing,
        })
    }


    fn report_lost(&self, obligation: &AckObligation, reason: &str, now_ms: f64) {
        self.report_telemetry(AckObligationReport {
            conversation_id: obligation.agent_id.clone(),
            outcome: "lost".into(),
            age_ms: Some((now_ms - obligation.created_at_ms).max(0.0)),
            coalesced_count: Some(frozen_count(obligation.coalesced_count)),
            redrive_attempts: Some(frozen_count(obligation.redrive_attempts)),
            time_to_first_visible_ack_ms: None,
            interrupt_to_replacement_ack_ms: None,
            reason: Some(reason.into()),
        });
    }


    pub fn forget_agent(&self, agent_id: &str) -> io::Result<bool> {
        self.clear_redrive_timer(agent_id);
        let obligation = self.store.get(agent_id);
        let cleared = self.store.clear(agent_id)?;
        if cleared {
            if let Some(obligation) = obligation.as_ref() {
                self.report_lost(obligation, "agent_deleted", wall_clock_ms());
            }
        }
        let mut reservations = self
            .reservations
            .lock()
            .map_err(|_| io::Error::other("ack reservation registry poisoned"))?;
        let before = reservations.len();
        reservations.retain(|_, reservation| reservation.agent_id != agent_id);
        Ok(cleared || reservations.len() != before)
    }


    fn token_matches_agent(&self, agent_id: &str, ack_token: &str) -> io::Result<bool> {
        Ok(self
            .reservations
            .lock()
            .map_err(|_| io::Error::other("ack reservation registry poisoned"))?
            .get(ack_token)
            .is_some_and(|reservation| reservation.agent_id == agent_id))
    }
}

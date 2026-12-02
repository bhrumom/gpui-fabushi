//! Core `OzoneService` coordinating moderation events, signed labels, team RBAC, and AutoMod.

use std::sync::Arc;

use chrono::{Duration, Utc};
use tokio::sync::broadcast;

use atproto_core::cid::CidV1;
use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::com_atproto::label::{Label, QueryLabelsOutput};
use atproto_core::lexicon::com_atproto::moderation::{
    CreateReportInput, CreateReportOutput, ReportSubject,
};
use atproto_core::lexicon::com_atproto::sync::{JetstreamEvent, JetstreamEventKind};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventEscalate, ModEventLabel, ModEventReport, ModEventTag,
    ModEventTakedown, ModEventView, ModEventViewDetail, ModTool, OzoneSubject, QueryEventsOutput,
    QueryStatusesOutput,
};
use atproto_core::lexicon::tools_ozone::server::{
    GetCapabilitiesOutput, ServiceConfig, ViewerConfig,
};
use atproto_core::lexicon::tools_ozone::team::{
    AddMemberInput, DeleteMemberInput, ListMembersOutput, TeamMember, TeamRole, UpdateMemberInput,
};
use atproto_core::syntax::{AtUri, Datetime, Did, DidDocument, Handle};

use crate::auth::{
    BearerAuthHook, OzoneAuthRegistry, OzoneCaller, SessionValidator, VerifyingKeyResolver,
    check_event_permission, require_admin, require_team_member,
};
use crate::automod::{
    AUTOMOD_TOOL_NAME, AutoModAction, AutoModConfig, AutoModDecision, AutoModEngine, AutoModInput,
};
use crate::config::{OzoneConfig, OzoneMetadata};
use crate::error::{OzoneError, OzoneResult};
use crate::labels::{
    resolve_active_labels, sign_label, validate_label_value, validate_report_reason_type,
};
use crate::sequencer::{LabelOutbox, LabelSequencer, SequencedLabelBatch};
use crate::store::OzoneStore;
use crate::types::{
    ModerationDetail, QueryEventsFilter, QueryStatusesFilter, RecordSnapshot, RecordViewDetail,
    RepoSnapshot, RepoView, RepoViewDetail, SearchReposOutput, subject_cid, subject_did,
    subject_key,
};

struct OzoneInner {
    config: OzoneConfig,
    store: OzoneStore,
    sequencer: LabelSequencer,
    auth: OzoneAuthRegistry,
    automod: AutoModEngine,
}

/// Cloneable Ozone moderation & signed labeler service handle.
#[derive(Clone)]
pub struct OzoneService {
    inner: Arc<OzoneInner>,
}

impl OzoneService {
    /// Initializes a new `OzoneService` backed by SQLite WAL and default AutoMod policies.
    pub fn new(config: OzoneConfig) -> OzoneResult<Self> {
        Self::new_with_automod(config, AutoModConfig::default())
    }

    /// Initializes a new `OzoneService` with a custom [`AutoModConfig`].
    pub fn new_with_automod(config: OzoneConfig, automod_config: AutoModConfig) -> OzoneResult<Self> {
        let store = if config.db_path.as_os_str().is_empty()
            || config.db_path.to_str() == Some(":memory:")
        {
            OzoneStore::open_in_memory()?
        } else {
            OzoneStore::open(&config.db_path)?
        };
        store.ensure_admin_member(&config.admin_did)?;
        let sequencer = LabelSequencer::new(
            store.clone(),
            config.outbox_buffer_size,
            config.backfill_window_seq,
        );
        let auth = OzoneAuthRegistry::new(config.jwt_secret.clone());
        auth.register_did_document(config.did_document());
        let automod = AutoModEngine::new(automod_config);

        Ok(Self {
            inner: Arc::new(OzoneInner {
                config,
                store,
                sequencer,
                auth,
                automod,
            }),
        })
    }

    /// Builds the Axum 0.8 HTTP + WebSocket router for this Ozone service.
    pub fn router(&self) -> axum::Router {
        crate::http::build_router(self.clone())
    }

    pub fn config(&self) -> &OzoneConfig {
        &self.inner.config
    }

    pub fn store(&self) -> &OzoneStore {
        &self.inner.store
    }

    pub fn automod(&self) -> &AutoModEngine {
        &self.inner.automod
    }

    pub fn did_document(&self) -> DidDocument {
        self.inner.config.did_document()
    }

    pub fn metadata(&self) -> OzoneMetadata {
        self.inner.config.metadata()
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.inner.auth.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.inner.auth.register_verifying_key(did, key);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.inner.auth.set_jwt_secret(secret);
    }

    pub fn set_auth_resolver(&self, resolver: VerifyingKeyResolver) {
        self.inner.auth.set_auth_resolver(resolver);
    }

    pub fn set_bearer_hook(&self, hook: BearerAuthHook) {
        self.inner.auth.set_bearer_hook(hook);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.inner.auth.set_session_validator(validator);
    }

    /// Authenticates an HTTP `Authorization` header (Basic Admin, Service Auth JWT, or HS256 JWT).
    pub fn authenticate_header(
        &self,
        auth_header: Option<&str>,
        expected_lxm: Option<&str>,
    ) -> OzoneResult<OzoneCaller> {
        self.inner.auth.authenticate(
            auth_header,
            &self.inner.config,
            &self.inner.store,
            expected_lxm,
        )
    }

    /// Subscribes to live sequenced signed label batches.
    pub fn subscribe_labels(&self) -> broadcast::Receiver<SequencedLabelBatch> {
        self.inner.sequencer.subscribe()
    }

    /// Opens a 3-phase `com.atproto.label.subscribeLabels` outbox stream.
    pub fn open_label_outbox(&self, cursor: Option<i64>) -> OzoneResult<LabelOutbox> {
        self.inner.sequencer.open_outbox(cursor)
    }

    /// Queries signed labels matching `uri_patterns` and optional `sources` (`com.atproto.label.queryLabels`).
    pub fn query_labels(
        &self,
        uri_patterns: &[String],
        sources: &[Did],
        limit: usize,
        cursor: Option<&str>,
    ) -> OzoneResult<QueryLabelsOutput> {
        if uri_patterns.is_empty() {
            return Err(OzoneError::InvalidRequest(
                "uriPatterns must contain at least one pattern".to_owned(),
            ));
        }
        if limit == 0 || limit > 250 {
            return Err(OzoneError::InvalidRequest(format!(
                "limit {limit} must be between 1 and 250"
            )));
        }
        let cursor_seq = match cursor {
            Some(raw) if !raw.trim().is_empty() => Some(raw.trim().parse::<i64>().map_err(|_| {
                OzoneError::InvalidRequest(format!("invalid label cursor '{raw}'"))
            })?),
            _ => None,
        };
        let (labels, next_cursor) =
            self.inner
                .store
                .query_labels(uri_patterns, sources, limit, cursor_seq)?;
        Ok(QueryLabelsOutput {
            cursor: next_cursor,
            labels,
        })
    }

    /// Resolves currently active (non-negated, non-expired) signed labels for `uris`.
    ///
    /// Designed for zero-hop AppView hydration (`bsky_appview` M3B).
    pub fn query_active_labels(
        &self,
        uris: &[String],
        sources: &[Did],
    ) -> OzoneResult<Vec<Label>> {
        let all = self.inner.store.load_labels_for_uris(uris, sources)?;
        Ok(resolve_active_labels(all, &Utc::now()))
    }

    /// Handles `com.atproto.moderation.createReport` with strict `reasonType` allowlist & grapheme validation.
    pub fn create_report(
        &self,
        reporter: &Did,
        input: &CreateReportInput,
    ) -> OzoneResult<CreateReportOutput> {
        validate_report_reason_type(&input.reason_type)?;
        input.validate()?;

        let ozone_subject = match &input.subject {
            ReportSubject::RepoRef { did } => OzoneSubject::RepoRef { did: did.clone() },
            ReportSubject::StrongRef(sr) => OzoneSubject::StrongRef(sr.clone()),
        };

        let mod_event = ModEvent::Report(ModEventReport {
            comment: input.reason.clone(),
            is_reporter_muted: None,
            report_type: input.reason_type.clone(),
        });
        let creator_handle = self.inner.store.lookup_handle_for_did(reporter)?;
        let subject_handle = subject_did(&ozone_subject)
            .and_then(|d| self.inner.store.lookup_handle_for_did(&d).ok().flatten());
        let mod_tool = input
            .mod_tool
            .as_ref()
            .and_then(|v| serde_json::from_value::<ModTool>(v.clone()).ok());

        let event_view = self.inner.store.record_mod_event(
            &mod_event,
            &ozone_subject,
            &[],
            reporter,
            creator_handle,
            subject_handle,
            mod_tool.as_ref(),
            None,
        )?;
        let report_id = self.inner.store.insert_report_row(
            &input.reason_type,
            input.reason.as_deref(),
            &input.subject,
            reporter,
            &event_view.created_at,
            event_view.id,
        )?;

        Ok(CreateReportOutput {
            id: report_id,
            reason_type: input.reason_type.clone(),
            reason: input.reason.clone(),
            subject: input.subject.clone(),
            reported_by: reporter.clone(),
            created_at: event_view.created_at,
        })
    }

    /// Emits a moderation event (`tools.ozone.moderation.emitEvent`), enforcing 4-tier RBAC,
    /// validating all label values BEFORE signing, persisting, and broadcasting signed labels.
    pub fn emit_event(
        &self,
        caller: &OzoneCaller,
        input: &EmitEventInput,
    ) -> OzoneResult<ModEventView> {
        let role = require_team_member(caller)?;
        if !caller.is_basic_admin && input.created_by != caller.did {
            return Err(OzoneError::Forbidden(format!(
                "emitEvent createdBy '{}' must match authenticated caller '{}'",
                input.created_by, caller.did
            )));
        }
        check_event_permission(role, &input.event)?;
        input.validate()?;

        // Validate and prepare signed labels BEFORE touching the database!
        let now = Datetime::now();
        let now_utc = now.to_utc_chrono();
        let subj_uri = subject_key(&input.subject);
        let subj_cid = subject_cid(&input.subject);
        let mut pending_signed_labels = Vec::new();

        match &input.event {
            ModEvent::Label(lbl) => {
                for val in &lbl.create_label_vals {
                    validate_label_value(val)?;
                }
                for val in &lbl.negate_label_vals {
                    validate_label_value(val)?;
                }
                let exp = lbl
                    .duration_in_hours
                    .map(|hrs| Datetime::from_utc(now_utc + Duration::hours(hrs as i64)));
                for val in &lbl.create_label_vals {
                    pending_signed_labels.push(sign_label(
                        &self.inner.config.label_signing_key,
                        &self.inner.config.service_did,
                        &subj_uri,
                        subj_cid,
                        val,
                        false,
                        now.clone(),
                        exp.clone(),
                    )?);
                }
                for val in &lbl.negate_label_vals {
                    pending_signed_labels.push(sign_label(
                        &self.inner.config.label_signing_key,
                        &self.inner.config.service_did,
                        &subj_uri,
                        subj_cid,
                        val,
                        true,
                        now.clone(),
                        None,
                    )?);
                }
            }
            ModEvent::Takedown(td) => {
                let is_repo_suspend =
                    matches!(input.subject, OzoneSubject::RepoRef { .. }) && td.duration_in_hours.is_some();
                let label_val = if is_repo_suspend { "!suspend" } else { "!takedown" };
                let exp = td
                    .duration_in_hours
                    .map(|hrs| Datetime::from_utc(now_utc + Duration::hours(hrs as i64)));
                pending_signed_labels.push(sign_label(
                    &self.inner.config.label_signing_key,
                    &self.inner.config.service_did,
                    &subj_uri,
                    subj_cid,
                    label_val,
                    false,
                    now.clone(),
                    exp.clone(),
                )?);
                if let Some(ref cids) = input.subject_blob_cids {
                    let subj_did = subject_did(&input.subject);
                    for raw_cid in cids {
                        let cid_trimmed = raw_cid.trim();
                        if cid_trimmed.is_empty() {
                            continue;
                        }
                        let parsed_cid = cid_trimmed.parse::<atproto_core::cid::CidV1>().ok();
                        let blob_uri = match &subj_did {
                            Some(did) => format!("{did}/{cid_trimmed}"),
                            None => cid_trimmed.to_owned(),
                        };
                        pending_signed_labels.push(sign_label(
                            &self.inner.config.label_signing_key,
                            &self.inner.config.service_did,
                            &blob_uri,
                            parsed_cid,
                            "!takedown",
                            false,
                            now.clone(),
                            exp.clone(),
                        )?);
                    }
                }
            }
            ModEvent::ReverseTakedown(_) => {
                let active = self.query_active_labels(std::slice::from_ref(&subj_uri), &[])?;
                let mut negated_any = false;
                for val in ["!takedown", "!suspend"] {
                    if active.iter().any(|l| l.val == val) {
                        pending_signed_labels.push(sign_label(
                            &self.inner.config.label_signing_key,
                            &self.inner.config.service_did,
                            &subj_uri,
                            subj_cid,
                            val,
                            true,
                            now.clone(),
                            None,
                        )?);
                        negated_any = true;
                    }
                }
                if !negated_any {
                    pending_signed_labels.push(sign_label(
                        &self.inner.config.label_signing_key,
                        &self.inner.config.service_did,
                        &subj_uri,
                        subj_cid,
                        "!takedown",
                        true,
                        now.clone(),
                        None,
                    )?);
                }
                if let Some(ref cids) = input.subject_blob_cids {
                    let subj_did = subject_did(&input.subject);
                    for raw_cid in cids {
                        let cid_trimmed = raw_cid.trim();
                        if cid_trimmed.is_empty() {
                            continue;
                        }
                        let parsed_cid = cid_trimmed.parse::<atproto_core::cid::CidV1>().ok();
                        let blob_uri = match &subj_did {
                            Some(did) => format!("{did}/{cid_trimmed}"),
                            None => cid_trimmed.to_owned(),
                        };
                        pending_signed_labels.push(sign_label(
                            &self.inner.config.label_signing_key,
                            &self.inner.config.service_did,
                            &blob_uri,
                            parsed_cid,
                            "!takedown",
                            true,
                            now.clone(),
                            None,
                        )?);
                    }
                }
            }
            _ => {}
        }

        let blob_cids = input.subject_blob_cids.as_deref().unwrap_or(&[]);
        let creator_handle = self.inner.store.lookup_handle_for_did(&input.created_by)?;
        let subject_handle = subject_did(&input.subject)
            .and_then(|d| self.inner.store.lookup_handle_for_did(&d).ok().flatten());

        let event_view = self.inner.store.record_mod_event(
            &input.event,
            &input.subject,
            blob_cids,
            &input.created_by,
            creator_handle,
            subject_handle,
            input.mod_tool.as_ref(),
            input.external_id.as_deref(),
        )?;

        if !pending_signed_labels.is_empty() {
            self.inner
                .sequencer
                .publish_signed_labels(&pending_signed_labels)?;
        }

        Ok(event_view)
    }

    /// Emits an auditable moderation event attributed to `fabushi.automod.bot`.
    pub fn emit_bot_automod_event(
        &self,
        bot_did: &Did,
        subject: OzoneSubject,
        event: ModEvent,
        meta: serde_json::Value,
    ) -> OzoneResult<ModEventView> {
        let caller = OzoneCaller::admin(bot_did.clone());
        let input = EmitEventInput {
            event,
            subject,
            subject_blob_cids: None,
            created_by: bot_did.clone(),
            mod_tool: Some(ModTool {
                name: AUTOMOD_TOOL_NAME.to_owned(),
                meta: Some(meta),
            }),
            external_id: None,
        };
        self.emit_event(&caller, &input)
    }

    /// Evaluates content with [`AutoModEngine`] and automatically emits signed labels or queue escalations.
    pub fn evaluate_and_label_automod(
        &self,
        input: &AutoModInput,
    ) -> OzoneResult<AutoModDecision> {
        let mut decision = self.inner.automod.evaluate(input);
        let bot_did = self
            .inner
            .automod
            .config()
            .bot_did
            .clone()
            .unwrap_or_else(|| self.inner.config.service_did.clone());
        let meta = serde_json::json!({
            "rule": decision.rule,
            "confidence": decision.confidence,
            "reasons": decision.reasons,
            "collection": input.collection,
        });

        match &decision.action {
            AutoModAction::Allow => {}
            AutoModAction::Label {
                label_vals,
                comment,
            } => {
                let evt = ModEvent::Label(ModEventLabel {
                    comment: Some(comment.clone()),
                    create_label_vals: label_vals.clone(),
                    negate_label_vals: Vec::new(),
                    duration_in_hours: None,
                });
                let view =
                    self.emit_bot_automod_event(&bot_did, input.subject.clone(), evt, meta)?;
                decision.emitted_event = Some(view);
            }
            AutoModAction::Escalate { tags, comment } => {
                if !tags.is_empty() {
                    let tag_evt = ModEvent::Tag(ModEventTag {
                        add: tags.clone(),
                        remove: Vec::new(),
                        comment: Some(comment.clone()),
                    });
                    let _ = self.emit_bot_automod_event(
                        &bot_did,
                        input.subject.clone(),
                        tag_evt,
                        meta.clone(),
                    )?;
                }
                let esc_evt = ModEvent::Escalate(ModEventEscalate {
                    comment: Some(comment.clone()),
                });
                let view =
                    self.emit_bot_automod_event(&bot_did, input.subject.clone(), esc_evt, meta)?;
                decision.emitted_event = Some(view);
            }
            AutoModAction::Takedown { comment } => {
                let td_evt = ModEvent::Takedown(ModEventTakedown {
                    comment: Some(comment.clone()),
                    ..Default::default()
                });
                let view =
                    self.emit_bot_automod_event(&bot_did, input.subject.clone(), td_evt, meta)?;
                decision.emitted_event = Some(view);
            }
        }
        Ok(decision)
    }

    pub fn query_events(&self, filter: &QueryEventsFilter) -> OzoneResult<QueryEventsOutput> {
        let (events, cursor) = self.inner.store.query_events(filter)?;
        Ok(QueryEventsOutput { cursor, events })
    }

    pub fn query_statuses(&self, filter: &QueryStatusesFilter) -> OzoneResult<QueryStatusesOutput> {
        let (subject_statuses, cursor) = self.inner.store.query_statuses(filter)?;
        Ok(QueryStatusesOutput {
            cursor,
            subject_statuses,
        })
    }

    pub fn get_event(&self, id: i64) -> OzoneResult<ModEventViewDetail> {
        self.inner
            .store
            .get_event(id)?
            .ok_or_else(|| OzoneError::NotFound(format!("moderation event {id} not found")))
    }

    pub fn upsert_repo_snapshot(&self, snap: &RepoSnapshot) -> OzoneResult<()> {
        self.inner.store.upsert_repo_snapshot(snap)
    }

    pub fn upsert_record_snapshot(&self, snap: &RecordSnapshot) -> OzoneResult<()> {
        self.inner.store.upsert_record_snapshot(snap)
    }

    /// Updates local Ozone repo/record snapshots from a Jetstream firehose event.
    pub fn ingest_jetstream_event(&self, event: &JetstreamEvent) -> OzoneResult<()> {
        let now = Datetime::now();
        match event.kind {
            JetstreamEventKind::Identity => {
                if let Some(ident) = &event.identity {
                    let handle = ident.handle.clone().unwrap_or_else(Handle::invalid);
                    let existing = self.inner.store.get_repo_snapshot(&ident.did)?;
                    let snap = RepoSnapshot {
                        did: ident.did.clone(),
                        handle,
                        email: existing.as_ref().and_then(|e| e.email.clone()),
                        indexed_at: ident.time.clone(),
                        related_records: existing.map(|e| e.related_records).unwrap_or_default(),
                    };
                    self.inner.store.upsert_repo_snapshot(&snap)?;
                }
            }
            JetstreamEventKind::Commit => {
                if let Some(commit) = &event.commit {
                    let uri_str = format!(
                        "at://{}/{}/{}",
                        event.did.as_str(),
                        commit.collection.as_str(),
                        commit.rkey.as_str()
                    );
                    if commit.operation == "delete" {
                        self.inner.store.delete_record_snapshot(&uri_str)?;
                    } else if let (Some(record), Some(cid)) = (&commit.record, commit.cid) {
                        let uri = AtUri::parse(&uri_str)?;
                        self.inner.store.upsert_record_snapshot(&RecordSnapshot {
                            uri,
                            cid,
                            did: event.did.clone(),
                            collection: commit.collection.as_str().to_owned(),
                            rkey: commit.rkey.as_str().to_owned(),
                            record: record.clone(),
                            indexed_at: now.clone(),
                        })?;
                        if self.inner.store.get_repo_snapshot(&event.did)?.is_none() {
                            self.inner.store.upsert_repo_snapshot(&RepoSnapshot {
                                did: event.did.clone(),
                                handle: Handle::invalid(),
                                email: None,
                                indexed_at: now,
                                related_records: Vec::new(),
                            })?;
                        }
                    }
                }
            }
            JetstreamEventKind::Account => {}
        }
        Ok(())
    }

    pub fn get_repo(&self, did: &Did) -> OzoneResult<RepoViewDetail> {
        let snap = self
            .inner
            .store
            .get_repo_snapshot(did)?
            .ok_or_else(|| OzoneError::RepoNotFound(format!("repo '{did}' not found")))?;
        let status = self.inner.store.get_subject_status(did.as_str())?;
        let labels = self.query_active_labels(&[did.as_str().to_owned()], &[])?;
        Ok(RepoViewDetail {
            did: snap.did,
            handle: snap.handle,
            email: snap.email,
            related_records: snap.related_records,
            indexed_at: snap.indexed_at,
            moderation: ModerationDetail {
                subject_status: status,
            },
            labels: Some(labels),
            invites_disabled: Some(false),
            invite_note: None,
            email_confirmed_at: None,
            deactivated_at: None,
        })
    }

    pub fn get_record(&self, uri: &AtUri, cid: Option<CidV1>) -> OzoneResult<RecordViewDetail> {
        let snap = self
            .inner
            .store
            .get_record_snapshot(uri, cid)?
            .ok_or_else(|| OzoneError::RecordNotFound(format!("record '{uri}' not found")))?;
        let repo_snap = self
            .inner
            .store
            .get_repo_snapshot(&snap.did)?
            .unwrap_or(RepoSnapshot {
                did: snap.did.clone(),
                handle: Handle::invalid(),
                email: None,
                indexed_at: snap.indexed_at.clone(),
                related_records: Vec::new(),
            });
        let repo_status = self.inner.store.get_subject_status(snap.did.as_str())?;
        let rec_status = self.inner.store.get_subject_status(uri.as_str())?;
        let labels = self.query_active_labels(&[uri.as_str().to_owned()], &[])?;

        Ok(RecordViewDetail {
            uri: snap.uri,
            cid: snap.cid,
            value: snap.record,
            blobs: Vec::new(),
            labels: Some(labels),
            indexed_at: snap.indexed_at,
            moderation: ModerationDetail {
                subject_status: rec_status,
            },
            repo: RepoView {
                did: repo_snap.did,
                handle: repo_snap.handle,
                email: repo_snap.email,
                related_records: repo_snap.related_records,
                indexed_at: repo_snap.indexed_at,
                moderation: ModerationDetail {
                    subject_status: repo_status,
                },
                invites_disabled: Some(false),
                invite_note: None,
                deactivated_at: None,
            },
        })
    }

    pub fn search_repos(
        &self,
        q: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> OzoneResult<SearchReposOutput> {
        let clamped = limit.clamp(1, 100);
        let (snaps, next_cursor) = self
            .inner
            .store
            .search_repo_snapshots(q, clamped, cursor)?;
        let mut repos = Vec::with_capacity(snaps.len());
        for snap in snaps {
            let status = self.inner.store.get_subject_status(snap.did.as_str())?;
            repos.push(RepoView {
                did: snap.did,
                handle: snap.handle,
                email: snap.email,
                related_records: snap.related_records,
                indexed_at: snap.indexed_at,
                moderation: ModerationDetail {
                    subject_status: status,
                },
                invites_disabled: Some(false),
                invite_note: None,
                deactivated_at: None,
            });
        }
        Ok(SearchReposOutput {
            cursor: next_cursor,
            repos,
        })
    }

    pub fn add_member(
        &self,
        caller: &OzoneCaller,
        input: &AddMemberInput,
    ) -> OzoneResult<TeamMember> {
        require_admin(caller)?;
        self.inner
            .store
            .add_member(&input.did, input.role, &caller.did)
    }

    pub fn update_member(
        &self,
        caller: &OzoneCaller,
        input: &UpdateMemberInput,
    ) -> OzoneResult<TeamMember> {
        require_admin(caller)?;
        let is_self_or_bootstrap =
            input.did == caller.did || input.did == self.inner.config.admin_did;
        if is_self_or_bootstrap
            && (input.disabled == Some(true)
                || input.role.is_some_and(|r| r != TeamRole::RoleAdmin))
        {
            return Err(OzoneError::CannotDeleteSelf(
                "cannot disable or demote self or bootstrap server admin".to_owned(),
            ));
        }
        self.inner
            .store
            .update_member(&input.did, input.role, input.disabled, &caller.did)
    }

    pub fn delete_member(
        &self,
        caller: &OzoneCaller,
        input: &DeleteMemberInput,
    ) -> OzoneResult<()> {
        require_admin(caller)?;
        if input.did == caller.did || input.did == self.inner.config.admin_did {
            return Err(OzoneError::CannotDeleteSelf(
                "cannot delete self or bootstrap server admin from Ozone team".to_owned(),
            ));
        }
        let deleted = self.inner.store.delete_member(&input.did)?;
        if !deleted {
            return Err(OzoneError::MemberNotFound(format!(
                "member '{}' not found",
                input.did
            )));
        }
        Ok(())
    }

    pub fn list_members(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> OzoneResult<ListMembersOutput> {
        let clamped = limit.clamp(1, 100);
        let (members, next_cursor) = self.inner.store.list_members(clamped, cursor)?;
        Ok(ListMembersOutput {
            cursor: next_cursor,
            members,
        })
    }

    pub fn get_capabilities(&self, caller: Option<&OzoneCaller>) -> GetCapabilitiesOutput {
        let cfg = &self.inner.config;
        GetCapabilitiesOutput {
            appview: cfg.appview_url.as_ref().map(|u| ServiceConfig {
                url: Some(u.clone()),
            }),
            pds: cfg.pds_url.as_ref().map(|u| ServiceConfig {
                url: Some(u.clone()),
            }),
            blob_divert: None,
            chat: None,
            viewer: caller.map(|c| ViewerConfig { role: c.role }),
            verifier_did: cfg.verifier_did.clone(),
        }
    }
}

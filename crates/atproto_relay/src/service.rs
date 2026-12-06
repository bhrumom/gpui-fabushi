//! Core [`RelayService`] orchestrating Sync 1.1 commit verification, multi-PDS slurping,
//! global sequencing, Jetstream fanout, and public/admin XRPC operations.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use atproto_core::lexicon::com_atproto::server::AccountStatus;
use atproto_core::lexicon::com_atproto::sync::{
    AccountEvent, CommitEvent, GetLatestCommitOutput, GetRepoStatusOutput, HostInfo, HostStatus,
    IdentityEvent, JetstreamAccount, JetstreamCommit, JetstreamEvent, JetstreamEventKind,
    JetstreamIdentity, ListHostsOutput, ListReposOutput, SubscribeReposMessage, SyncEvent,
};
use atproto_core::syntax::{Datetime, Did, DidDocument, Tid};

use crate::config::{HostRateLimits, RelayConfig};
use crate::error::{RelayError, RelayResult};
use crate::metrics::{ConsumerView, RelayMetrics};
use crate::rate_limit::SlidingWindowLimiter;
use crate::resolver::DidResolver;
use crate::security::{is_domain_banned, validate_outbound_url_with_dns, validate_pds_host};
use crate::sequencer::{RelaySequencer, SequencedRelayEvent};
use crate::slurper::Slurper;
use crate::store::{DomainBanRecord, RelayStore};
use crate::verify::{verify_repo_commit, verify_sync_event};

/// Default maximum number of tracked upstream PDS hosts accepted via public `requestCrawl`.
pub const DEFAULT_MAX_TRACKED_HOSTS: usize = 32;
/// Default maximum new host `requestCrawl` registrations permitted per 60-second window.
pub const DEFAULT_CRAWL_NEW_HOSTS_PER_MIN: usize = 8;

/// Enriched upstream PDS host record returned by `GET /admin/pds/list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminHostView {
    pub hostname: String,
    pub status: HostStatus,
    pub trusted: bool,
    pub last_seq: i64,
    pub per_sec_limit: u64,
    pub per_hour_limit: u64,
    pub per_day_limit: u64,
    pub account_count: u64,
    pub connected: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Complete AT Protocol Relay + Jetstream service (embeddable or standalone).
#[derive(Clone)]
pub struct RelayService {
    config: RelayConfig,
    store: RelayStore,
    resolver: DidResolver,
    limiter: SlidingWindowLimiter,
    metrics: RelayMetrics,
    sequencer: RelaySequencer,
    slurper: Slurper,
    in_process_pds_hosts: Arc<RwLock<HashSet<String>>>,
    max_tracked_hosts: Arc<AtomicUsize>,
    public_crawl_window: Arc<Mutex<VecDeque<Instant>>>,
}

impl RelayService {
    /// Initializes a new [`RelayService`] backed by SQLite WAL at `config.db_path`.
    pub fn new(config: RelayConfig) -> RelayResult<Self> {
        let store = RelayStore::open(&config.db_path)?;
        let resolver = DidResolver::new(store.clone(), config.plc_url.clone(), config.dev_mode)?;
        let limiter = SlidingWindowLimiter::new();
        let metrics = RelayMetrics::new();
        let sequencer = RelaySequencer::new(
            store.clone(),
            metrics.clone(),
            config.outbox_max_buffer_size,
            config.jetstream_max_buffer_size,
        );
        let slurper = Slurper::new();
        let max_hosts = std::env::var("RELAY_MAX_TRACKED_HOSTS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(DEFAULT_MAX_TRACKED_HOSTS);

        Ok(Self {
            config,
            store,
            resolver,
            limiter,
            metrics,
            sequencer,
            slurper,
            in_process_pds_hosts: Arc::new(RwLock::new(HashSet::new())),
            max_tracked_hosts: Arc::new(AtomicUsize::new(max_hosts)),
            public_crawl_window: Arc::new(Mutex::new(VecDeque::new())),
        })
    }

    pub fn config(&self) -> &RelayConfig {
        &self.config
    }

    pub fn store(&self) -> &RelayStore {
        &self.store
    }

    pub fn resolver(&self) -> &DidResolver {
        &self.resolver
    }

    pub fn limiter(&self) -> &SlidingWindowLimiter {
        &self.limiter
    }

    pub fn metrics(&self) -> &RelayMetrics {
        &self.metrics
    }

    pub fn sequencer(&self) -> &RelaySequencer {
        &self.sequencer
    }

    pub fn slurper(&self) -> &Slurper {
        &self.slurper
    }

    /// Builds the Axum [`axum::Router`] exposing all public XRPC, WebSocket firehose,
    /// Jetstream `/subscribe`, health, Prometheus `/metrics`, and Basic-auth `/admin/*` endpoints.
    pub fn router(&self) -> axum::Router {
        crate::http::build_router(self.clone())
    }

    /// Registers a local/co-located [`DidDocument`] in the resolver cache.
    pub fn register_did_document(&self, doc: DidDocument) {
        self.resolver.register_did_document(doc);
    }

    /// Marks `hostname` as an in-process co-located PDS whose firehose events are ingested
    /// directly via `ingest_local_event` so `requestCrawl` registers it as `Active` without
    /// spawning an outbound WebSocket self-slurper loop.
    pub fn register_in_process_pds_host(&self, hostname: &str) {
        let trimmed = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
        if !trimmed.is_empty() {
            self.in_process_pds_hosts
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(trimmed);
        }
    }

    fn is_in_process_pds_host(&self, normalized_host: &str) -> bool {
        self.in_process_pds_hosts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(normalized_host)
    }

    /// Subscribes programmatically to verified live [`JetstreamEvent`]s (zero-hop for M3/M4).
    pub fn subscribe_jetstream(&self) -> broadcast::Receiver<JetstreamEvent> {
        self.sequencer.subscribe_jetstream_public()
    }

    /// Subscribes programmatically to verified live global [`SequencedRelayEvent`]s.
    pub fn subscribe_firehose(&self) -> broadcast::Receiver<SequencedRelayEvent> {
        self.sequencer.subscribe_firehose()
    }

    /// Stops all active upstream PDS WebSocket tasks.
    pub fn shutdown(&self) {
        self.slurper.stop_all();
    }

    /// Zero-hop in-process ingestion of a single [`CommitEvent`] through the full Sync 1.1
    /// `VerifyRepoCommit` pipeline, sequencing into both global firehose and Jetstream.
    pub async fn ingest_local_commit(
        &self,
        host: &str,
        commit: &CommitEvent,
        did_doc_override: Option<&DidDocument>,
    ) -> Result<SequencedRelayEvent, RelayError> {
        let normalized_host = validate_pds_host(host, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized_host)?;
        self.ensure_host_registered(&normalized_host)?;

        let prev_repo = self.store.get_repo(&commit.repo)?;
        let verified = match verify_repo_commit(
            commit,
            &normalized_host,
            prev_repo.as_ref(),
            &self.resolver,
            did_doc_override,
            self.config.enforce_pds_host_match,
            self.config.dev_mode,
            None,
        )
        .await
        {
            Ok(v) => {
                self.metrics.inc_commits_verified();
                v
            }
            Err(err) => {
                self.metrics.inc_commits_rejected();
                return Err(err);
            }
        };

        let did_doc_json = serde_json::to_string(&verified.did_doc).ok();
        let claimed_handle = verified.did_doc.claimed_handle();
        self.store.upsert_repo_commit(
            &verified.commit.did,
            &normalized_host,
            claimed_handle.as_ref(),
            &verified.commit.rev,
            verified.commit_cid,
            verified.commit.data,
            did_doc_json.as_deref(),
        )?;

        let commit_template = commit.clone();
        let verified_ops = verified.ops;
        let did = verified.commit.did.clone();
        let rev = verified.commit.rev.clone();
        let event_time = commit.time.clone();

        self.sequencer.emit(
            did.clone(),
            normalized_host,
            Some(rev.clone()),
            event_time,
            |global_seq, next_ts| {
                let mut resequenced = commit_template;
                resequenced.seq = global_seq;

                let mut js_events = Vec::with_capacity(verified_ops.len());
                for op in verified_ops {
                    js_events.push(JetstreamEvent {
                        did: did.clone(),
                        time_us: next_ts(),
                        kind: JetstreamEventKind::Commit,
                        commit: Some(JetstreamCommit {
                            rev: rev.clone(),
                            operation: op.action,
                            collection: op.collection,
                            rkey: op.rkey,
                            record: op.record_json,
                            cid: op.cid,
                        }),
                        identity: None,
                        account: None,
                    });
                }

                Ok((SubscribeReposMessage::Commit(resequenced), js_events))
            },
        )
    }
}

impl RelayService {
    /// Zero-hop in-process ingestion of any [`SubscribeReposMessage`] (`#commit`, `#sync`, `#identity`, `#account`).
    pub async fn ingest_local_event(
        &self,
        host: &str,
        msg: &SubscribeReposMessage,
        did_doc_override: Option<&DidDocument>,
    ) -> Result<Option<SequencedRelayEvent>, RelayError> {
        match msg {
            SubscribeReposMessage::Commit(c) => {
                self.ingest_local_commit(host, c, did_doc_override).await.map(Some)
            }
            SubscribeReposMessage::Sync(s) => {
                self.ingest_local_sync(host, s, did_doc_override).await.map(Some)
            }
            SubscribeReposMessage::Identity(i) => {
                self.ingest_local_identity(host, i, did_doc_override).map(Some)
            }
            SubscribeReposMessage::Account(a) => self.ingest_local_account(host, a).map(Some),
            SubscribeReposMessage::Info(_) => Ok(None),
        }
    }

    async fn ingest_local_sync(
        &self,
        host: &str,
        sync_evt: &SyncEvent,
        did_doc_override: Option<&DidDocument>,
    ) -> RelayResult<SequencedRelayEvent> {
        let normalized_host = validate_pds_host(host, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized_host)?;
        self.ensure_host_registered(&normalized_host)?;

        let verified = match verify_sync_event(
            sync_evt,
            &normalized_host,
            &self.resolver,
            did_doc_override,
            self.config.enforce_pds_host_match,
            self.config.dev_mode,
            None,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                self.metrics.inc_commits_rejected();
                return Err(err);
            }
        };

        let did_doc_json = serde_json::to_string(&verified.did_doc).ok();
        let claimed_handle = verified.did_doc.claimed_handle();
        self.store.upsert_repo_commit(
            &verified.commit.did,
            &normalized_host,
            claimed_handle.as_ref(),
            &verified.commit.rev,
            verified.commit_cid,
            verified.commit.data,
            did_doc_json.as_deref(),
        )?;

        let sync_template = sync_evt.clone();
        self.sequencer.emit(
            verified.commit.did.clone(),
            normalized_host,
            Some(verified.commit.rev.clone()),
            sync_evt.time.clone(),
            |global_seq, _next_ts| {
                let mut resequenced = sync_template;
                resequenced.seq = global_seq;
                Ok((SubscribeReposMessage::Sync(resequenced), Vec::new()))
            },
        )
    }

    fn ingest_local_identity(
        &self,
        host: &str,
        identity: &IdentityEvent,
        did_doc_override: Option<&DidDocument>,
    ) -> RelayResult<SequencedRelayEvent> {
        let normalized_host = validate_pds_host(host, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized_host)?;
        self.ensure_host_registered(&normalized_host)?;

        let did_doc_json = did_doc_override.and_then(|d| serde_json::to_string(d).ok());
        if let Some(doc) = did_doc_override {
            self.resolver.register_did_document(doc.clone());
        } else {
            self.resolver.invalidate(&identity.did);
        }

        self.store.upsert_repo_identity(
            &identity.did,
            &normalized_host,
            identity.handle.as_ref(),
            did_doc_json.as_deref(),
        )?;

        let id_template = identity.clone();
        self.sequencer.emit(
            identity.did.clone(),
            normalized_host,
            None,
            identity.time.clone(),
            |global_seq, next_ts| {
                let mut resequenced = id_template;
                resequenced.seq = global_seq;
                let js_event = JetstreamEvent {
                    did: resequenced.did.clone(),
                    time_us: next_ts(),
                    kind: JetstreamEventKind::Identity,
                    commit: None,
                    identity: Some(JetstreamIdentity {
                        did: resequenced.did.clone(),
                        handle: resequenced.handle.clone(),
                        seq: global_seq,
                        time: resequenced.time.clone(),
                    }),
                    account: None,
                };
                Ok((SubscribeReposMessage::Identity(resequenced), vec![js_event]))
            },
        )
    }

    fn ingest_local_account(
        &self,
        host: &str,
        account: &AccountEvent,
    ) -> RelayResult<SequencedRelayEvent> {
        let normalized_host = validate_pds_host(host, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized_host)?;
        self.ensure_host_registered(&normalized_host)?;

        self.store.upsert_repo_account(
            &account.did,
            &normalized_host,
            account.active,
            account.status,
        )?;

        let acct_template = account.clone();
        self.sequencer.emit(
            account.did.clone(),
            normalized_host,
            None,
            account.time.clone(),
            |global_seq, next_ts| {
                let mut resequenced = acct_template;
                resequenced.seq = global_seq;
                let js_event = JetstreamEvent {
                    did: resequenced.did.clone(),
                    time_us: next_ts(),
                    kind: JetstreamEventKind::Account,
                    commit: None,
                    identity: None,
                    account: Some(JetstreamAccount {
                        active: resequenced.active,
                        did: resequenced.did.clone(),
                        seq: global_seq,
                        time: resequenced.time.clone(),
                        status: resequenced.status,
                    }),
                };
                Ok((SubscribeReposMessage::Account(resequenced), vec![js_event]))
            },
        )
    }

    fn ensure_host_allowed(&self, normalized_host: &str) -> RelayResult<()> {
        let bans = self.store.banned_domain_names()?;
        if is_domain_banned(normalized_host, &bans) {
            return Err(RelayError::HostBanned(format!(
                "host '{normalized_host}' matches a banned domain"
            )));
        }
        if let Some(existing) = self.store.get_host(normalized_host)?
            && existing.status == HostStatus::Banned
        {
            return Err(RelayError::HostBanned(format!(
                "host '{normalized_host}' is banned"
            )));
        }
        Ok(())
    }

    fn ensure_host_registered(&self, normalized_host: &str) -> RelayResult<()> {
        if self.store.get_host(normalized_host)?.is_none() {
            let _ = self.store.upsert_host(
                normalized_host,
                HostStatus::Active,
                false,
                self.config.baseline_limits,
            )?;
        }
        Ok(())
    }
}

impl RelayService {
    /// Configures the maximum number of tracked upstream PDS hosts accepted via public `requestCrawl`.
    pub fn set_max_tracked_hosts(&self, max: usize) {
        self.max_tracked_hosts.store(max.max(1), Ordering::Relaxed);
    }

    /// Registers an upstream PDS host via public `requestCrawl`, enforcing bounded tracked-host
    /// caps and sliding-window burst rate limiting BEFORE DNS-SSRF resolution (when `!dev_mode`).
    pub async fn request_crawl_public(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized)?;
        self.check_and_record_public_crawl_quota(&normalized)?;
        if !self.config.dev_mode && !self.is_in_process_pds_host(&normalized) {
            let probe_url = format!("wss://{normalized}/xrpc/com.atproto.sync.subscribeRepos");
            validate_outbound_url_with_dns(&probe_url, false).await?;
        }
        self.register_and_start_crawl(&normalized)
    }

    /// Registers an upstream PDS host via authenticated admin `/admin/pds/requestCrawl`.
    pub fn request_crawl_admin(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized)?;
        self.register_and_start_crawl(&normalized)
    }

    /// Registers an upstream PDS host (rejecting banned/SSRF/rate-limited hosts) and starts live WS slurping.
    pub fn request_crawl(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)?;
        self.ensure_host_allowed(&normalized)?;
        self.check_and_record_public_crawl_quota(&normalized)?;
        self.register_and_start_crawl(&normalized)
    }

    fn check_and_record_public_crawl_quota(&self, normalized: &str) -> RelayResult<()> {
        let already_tracked = self.store.get_host(normalized)?.is_some();
        if !already_tracked && !self.is_in_process_pds_host(normalized) {
            let tracked = self.store.count_hosts()? as usize;
            let cap = self.max_tracked_hosts.load(Ordering::Relaxed);
            if tracked >= cap {
                return Err(RelayError::RateLimitExceeded(format!(
                    "relay tracked host capacity ({cap}) reached"
                )));
            }
            let now = Instant::now();
            let window = Duration::from_secs(60);
            let mut guard = self
                .public_crawl_window
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while let Some(&front) = guard.front() {
                if now.saturating_duration_since(front) >= window {
                    guard.pop_front();
                } else {
                    break;
                }
            }
            if guard.len() >= DEFAULT_CRAWL_NEW_HOSTS_PER_MIN {
                return Err(RelayError::RateLimitExceeded(
                    "public requestCrawl rate limit exceeded; retry later".to_owned(),
                ));
            }
            guard.push_back(now);
        }
        Ok(())
    }

    fn register_and_start_crawl(&self, normalized: &str) -> RelayResult<HostInfo> {
        let record = self.store.upsert_host(
            normalized,
            HostStatus::Active,
            false,
            self.config.baseline_limits,
        )?;
        if !self.is_in_process_pds_host(normalized) {
            self.slurper
                .ensure_host_task(self.clone(), normalized.to_owned());
        }
        Ok(record.to_host_info())
    }

    /// Lists registered upstream PDS hosts (`com.atproto.sync.listHosts`).
    pub fn list_hosts(
        &self,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> RelayResult<ListHostsOutput> {
        let (rows, next_cursor) = self.store.list_hosts(limit.unwrap_or(100), cursor)?;
        Ok(ListHostsOutput {
            cursor: next_cursor,
            hosts: rows.into_iter().map(|h| h.to_host_info()).collect(),
        })
    }

    /// Returns status for a single upstream PDS host (`com.atproto.sync.getHostStatus`).
    pub fn get_host_status(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)
            .unwrap_or_else(|_| hostname.trim().to_ascii_lowercase());
        let rec = self
            .store
            .get_host(&normalized)?
            .ok_or_else(|| RelayError::HostNotFound(format!("unknown host '{normalized}'")))?;
        Ok(rec.to_host_info())
    }

    /// Lists tracked repositories (`com.atproto.sync.listRepos`).
    pub fn list_repos(
        &self,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> RelayResult<ListReposOutput> {
        let (rows, next_cursor) = self.store.list_repos(limit.unwrap_or(500), cursor)?;
        let repos = rows.into_iter().filter_map(|r| r.to_repo_ref()).collect();
        Ok(ListReposOutput {
            cursor: next_cursor,
            repos,
        })
    }

    /// Computes the upstream PDS `302 Found` redirect target for `com.atproto.sync.getRepo`.
    pub fn get_repo_redirect_url(&self, did: &Did, since: Option<&Tid>) -> RelayResult<String> {
        let repo = self
            .store
            .get_repo(did)?
            .ok_or_else(|| RelayError::RepoNotFound(format!("unknown repository '{did}'")))?;
        if repo.status == Some(AccountStatus::Takendown) {
            return Err(RelayError::RepoTakendown(format!(
                "repository '{did}' has been taken down"
            )));
        }
        let scheme = if self.config.dev_mode { "http" } else { "https" };
        let mut url = format!(
            "{scheme}://{}/xrpc/com.atproto.sync.getRepo?did={}",
            repo.host,
            did.as_str()
        );
        if let Some(since_rev) = since {
            url.push_str("&since=");
            url.push_str(since_rev.as_str());
        }
        Ok(url)
    }

    /// Returns tracked repository activation/status (`com.atproto.sync.getRepoStatus`).
    pub fn get_repo_status(&self, did: &Did) -> RelayResult<GetRepoStatusOutput> {
        let repo = self
            .store
            .get_repo(did)?
            .ok_or_else(|| RelayError::RepoNotFound(format!("unknown repository '{did}'")))?;
        Ok(GetRepoStatusOutput {
            did: repo.did,
            active: repo.active,
            status: repo.status,
            rev: repo.rev,
        })
    }

    /// Returns latest verified commit CID and revision (`com.atproto.sync.getLatestCommit`).
    pub fn get_latest_commit(&self, did: &Did) -> RelayResult<GetLatestCommitOutput> {
        let repo = self
            .store
            .get_repo(did)?
            .ok_or_else(|| RelayError::RepoNotFound(format!("unknown repository '{did}'")))?;
        if repo.status == Some(AccountStatus::Takendown) {
            return Err(RelayError::RepoTakendown(format!(
                "repository '{did}' has been taken down"
            )));
        }
        let (Some(cid), Some(rev)) = (repo.commit_cid, repo.rev) else {
            return Err(RelayError::RepoNotFound(format!(
                "repository '{did}' has no committed head yet"
            )));
        };
        Ok(GetLatestCommitOutput { cid, rev })
    }

    /// Admin: lists all registered upstream PDS hosts with limits and connection state.
    pub fn admin_list_pds(&self) -> RelayResult<Vec<AdminHostView>> {
        let (rows, _) = self.store.list_hosts(1000, None)?;
        let active: HashSet<String> = self.slurper.active_upstreams().into_iter().collect();
        Ok(rows
            .into_iter()
            .map(|h| AdminHostView {
                connected: active.contains(&h.hostname),
                hostname: h.hostname,
                status: h.status,
                trusted: h.trusted,
                last_seq: h.last_seq,
                per_sec_limit: h.per_sec_limit,
                per_hour_limit: h.per_hour_limit,
                per_day_limit: h.per_day_limit,
                account_count: h.account_count,
                created_at: h.created_at,
                updated_at: h.updated_at,
            })
            .collect())
    }

    /// Admin: marks an upstream PDS host `banned` and immediately terminates its slurper connection.
    pub fn admin_block_pds(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)
            .unwrap_or_else(|_| hostname.trim().to_ascii_lowercase());
        self.slurper.stop_host(&normalized);
        if self.store.get_host(&normalized)?.is_none() {
            let _ = self.store.upsert_host(
                &normalized,
                HostStatus::Banned,
                false,
                self.config.baseline_limits,
            )?;
        } else {
            let _ = self
                .store
                .update_host_status(&normalized, HostStatus::Banned)?;
        }
        let rec = self
            .store
            .get_host(&normalized)?
            .ok_or_else(|| RelayError::HostNotFound(normalized))?;
        Ok(rec.to_host_info())
    }

    /// Admin: unblocks a previously banned PDS host and marks it `active`.
    pub fn admin_unblock_pds(&self, hostname: &str) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)
            .unwrap_or_else(|_| hostname.trim().to_ascii_lowercase());
        let updated = self
            .store
            .update_host_status(&normalized, HostStatus::Active)?;
        if !updated {
            return Err(RelayError::HostNotFound(format!(
                "unknown host '{normalized}'"
            )));
        }
        let rec = self
            .store
            .get_host(&normalized)?
            .ok_or_else(|| RelayError::HostNotFound(normalized.clone()))?;
        let bans = self.store.banned_domain_names()?;
        if !is_domain_banned(&normalized, &bans) {
            self.slurper.ensure_host_task(self.clone(), normalized);
        }
        Ok(rec.to_host_info())
    }

    /// Admin: updates whether a host uses trusted or baseline sliding-window limits.
    pub fn admin_set_host_trusted(
        &self,
        hostname: &str,
        trusted: bool,
        custom_limits: Option<HostRateLimits>,
    ) -> RelayResult<HostInfo> {
        let normalized = validate_pds_host(hostname, self.config.dev_mode)
            .unwrap_or_else(|_| hostname.trim().to_ascii_lowercase());
        let limits = custom_limits.unwrap_or(if trusted {
            self.config.trusted_limits
        } else {
            self.config.baseline_limits
        });
        if !self.store.update_host_limits(&normalized, trusted, limits)? {
            return Err(RelayError::HostNotFound(format!(
                "unknown host '{normalized}'"
            )));
        }
        let rec = self
            .store
            .get_host(&normalized)?
            .ok_or_else(|| RelayError::HostNotFound(normalized))?;
        Ok(rec.to_host_info())
    }

    /// Admin: marks a repository taken down (`active=false, status=takendown`) and emits a global `#account` event.
    pub fn admin_takedown_repo(&self, did: &Did) -> RelayResult<GetRepoStatusOutput> {
        let existing = self.store.get_repo(did)?;
        let host = existing
            .as_ref()
            .map(|r| r.host.clone())
            .unwrap_or_else(|| self.config.hostname.clone());
        self.store
            .upsert_repo_account(did, &host, false, Some(AccountStatus::Takendown))?;
        self.emit_admin_account_event(did, &host, false, Some(AccountStatus::Takendown))?;
        self.get_repo_status(did)
    }

    /// Admin: reverses a repository takedown (`active=true, status=None`) and emits a global `#account` event.
    pub fn admin_reverse_takedown_repo(&self, did: &Did) -> RelayResult<GetRepoStatusOutput> {
        let existing = self
            .store
            .get_repo(did)?
            .ok_or_else(|| RelayError::RepoNotFound(format!("unknown repository '{did}'")))?;
        self.store
            .upsert_repo_account(did, &existing.host, true, None)?;
        self.emit_admin_account_event(did, &existing.host, true, None)?;
        self.get_repo_status(did)
    }

    fn emit_admin_account_event(
        &self,
        did: &Did,
        host: &str,
        active: bool,
        status: Option<AccountStatus>,
    ) -> RelayResult<()> {
        let now = Datetime::now();
        let did_owned = did.clone();
        let _ = self.sequencer.emit(
            did.clone(),
            host.to_owned(),
            None,
            now.clone(),
            |global_seq, next_ts| {
                let acct = AccountEvent {
                    seq: global_seq,
                    did: did_owned.clone(),
                    time: now.clone(),
                    active,
                    status,
                };
                let js = JetstreamEvent {
                    did: did_owned.clone(),
                    time_us: next_ts(),
                    kind: JetstreamEventKind::Account,
                    commit: None,
                    identity: None,
                    account: Some(JetstreamAccount {
                        active,
                        did: did_owned,
                        seq: global_seq,
                        time: now,
                        status,
                    }),
                };
                Ok((SubscribeReposMessage::Account(acct), vec![js]))
            },
        )?;
        Ok(())
    }

    /// Admin: lists all domain bans.
    pub fn admin_list_domain_bans(&self) -> RelayResult<Vec<DomainBanRecord>> {
        self.store.list_domain_bans()
    }

    /// Admin: bans a domain (and stops/bans any currently registered hosts matching that domain).
    pub fn admin_ban_domain(
        &self,
        domain: &str,
        reason: Option<&str>,
    ) -> RelayResult<DomainBanRecord> {
        let record = self.store.add_domain_ban(domain, reason)?;
        let (hosts, _) = self.store.list_hosts(1000, None)?;
        let bans = vec![record.domain.clone()];
        for h in hosts {
            if is_domain_banned(&h.hostname, &bans) {
                self.slurper.stop_host(&h.hostname);
                let _ = self
                    .store
                    .update_host_status(&h.hostname, HostStatus::Banned);
            }
        }
        Ok(record)
    }

    /// Admin: removes a domain ban.
    pub fn admin_unban_domain(&self, domain: &str) -> RelayResult<bool> {
        self.store.remove_domain_ban(domain)
    }

    /// Admin: returns active downstream firehose and Jetstream WebSocket consumers.
    pub fn admin_list_consumers(&self) -> Vec<ConsumerView> {
        self.metrics.list_consumers()
    }
}

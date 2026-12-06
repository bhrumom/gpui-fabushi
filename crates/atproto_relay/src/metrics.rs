//! Atomic Prometheus metrics counters and active firehose/Jetstream consumer registry.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use atproto_core::syntax::Datetime;

/// Stream type for an active downstream Relay subscriber.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsumerKind {
    Firehose,
    Jetstream,
}

/// Serializable snapshot of an active subscriber returned by `GET /admin/consumers/list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsumerView {
    pub id: u64,
    pub kind: ConsumerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<i64>,
    pub connected_at: Datetime,
    pub events_sent: u64,
}

struct ConsumerEntry {
    id: u64,
    kind: ConsumerKind,
    remote_addr: Option<String>,
    cursor: Option<i64>,
    connected_at: Datetime,
    events_sent: Arc<AtomicU64>,
}

struct RelayMetricsInner {
    commits_verified_total: AtomicU64,
    commits_rejected_total: AtomicU64,
    events_sequenced_total: AtomicU64,
    next_consumer_id: AtomicU64,
    consumers: RwLock<HashMap<u64, ConsumerEntry>>,
}

/// Thread-safe Relay metrics and active subscriber registry.
#[derive(Clone)]
pub struct RelayMetrics {
    inner: Arc<RelayMetricsInner>,
}

impl Default for RelayMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayMetrics {
    /// Creates a new zero-initialized metrics and consumer registry.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RelayMetricsInner {
                commits_verified_total: AtomicU64::new(0),
                commits_rejected_total: AtomicU64::new(0),
                events_sequenced_total: AtomicU64::new(0),
                next_consumer_id: AtomicU64::new(1),
                consumers: RwLock::new(HashMap::new()),
            }),
        }
    }

    pub fn inc_commits_verified(&self) {
        self.inner
            .commits_verified_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_commits_rejected(&self) {
        self.inner
            .commits_rejected_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_events_sequenced(&self) {
        self.inner
            .events_sequenced_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn commits_verified_total(&self) -> u64 {
        self.inner.commits_verified_total.load(Ordering::Relaxed)
    }

    pub fn commits_rejected_total(&self) -> u64 {
        self.inner.commits_rejected_total.load(Ordering::Relaxed)
    }

    pub fn events_sequenced_total(&self) -> u64 {
        self.inner.events_sequenced_total.load(Ordering::Relaxed)
    }

    /// Registers a live downstream WebSocket consumer and returns an RAII guard that
    /// automatically removes the consumer when the WebSocket terminates.
    pub fn register_consumer(
        &self,
        kind: ConsumerKind,
        remote_addr: Option<String>,
        cursor: Option<i64>,
    ) -> ConsumerGuard {
        let id = self.inner.next_consumer_id.fetch_add(1, Ordering::Relaxed);
        let events_sent = Arc::new(AtomicU64::new(0));
        self.inner
            .consumers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                ConsumerEntry {
                    id,
                    kind,
                    remote_addr,
                    cursor,
                    connected_at: Datetime::now(),
                    events_sent: Arc::clone(&events_sent),
                },
            );
        ConsumerGuard {
            inner: Arc::clone(&self.inner),
            id,
            events_sent,
        }
    }

    /// Returns a snapshot of all currently connected firehose and Jetstream consumers.
    pub fn list_consumers(&self) -> Vec<ConsumerView> {
        let guard = self
            .inner
            .consumers
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<ConsumerView> = guard
            .values()
            .map(|c| ConsumerView {
                id: c.id,
                kind: c.kind,
                remote_addr: c.remote_addr.clone(),
                cursor: c.cursor,
                connected_at: c.connected_at.clone(),
                events_sent: c.events_sent.load(Ordering::Relaxed),
            })
            .collect();
        out.sort_by_key(|c| c.id);
        out
    }

    /// Returns `(active_firehose_consumers, active_jetstream_consumers)`.
    pub fn active_consumer_counts(&self) -> (u64, u64) {
        let guard = self
            .inner
            .consumers
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut firehose = 0u64;
        let mut jetstream = 0u64;
        for c in guard.values() {
            match c.kind {
                ConsumerKind::Firehose => firehose += 1,
                ConsumerKind::Jetstream => jetstream += 1,
            }
        }
        (firehose, jetstream)
    }

    /// Renders Prometheus text exposition format metrics for `GET /metrics`.
    pub fn render_prometheus(&self, hosts_total: u64, repos_total: u64) -> String {
        let (firehose, jetstream) = self.active_consumer_counts();
        let sequenced = self.events_sequenced_total();
        let verified = self.commits_verified_total();
        let rejected = self.commits_rejected_total();

        format!(
            concat!(
                "# HELP relay_hosts_total Total registered upstream PDS hosts.\n",
                "# TYPE relay_hosts_total gauge\n",
                "relay_hosts_total {hosts}\n",
                "# HELP relay_repos_total Total tracked AT Protocol repositories.\n",
                "# TYPE relay_repos_total gauge\n",
                "relay_repos_total {repos}\n",
                "# HELP relay_events_sequenced_total Total global firehose events sequenced.\n",
                "# TYPE relay_events_sequenced_total counter\n",
                "relay_events_sequenced_total {sequenced}\n",
                "# HELP relay_commits_verified_total Total Sync 1.1 commits verified and accepted.\n",
                "# TYPE relay_commits_verified_total counter\n",
                "relay_commits_verified_total {verified}\n",
                "# HELP relay_commits_rejected_total Total Sync 1.1 commits rejected during verification.\n",
                "# TYPE relay_commits_rejected_total counter\n",
                "relay_commits_rejected_total {rejected}\n",
                "# HELP relay_active_firehose_consumers Active downstream subscribeRepos consumers.\n",
                "# TYPE relay_active_firehose_consumers gauge\n",
                "relay_active_firehose_consumers {firehose}\n",
                "# HELP relay_active_jetstream_consumers Active downstream Jetstream consumers.\n",
                "# TYPE relay_active_jetstream_consumers gauge\n",
                "relay_active_jetstream_consumers {jetstream}\n",
            ),
            hosts = hosts_total,
            repos = repos_total,
            sequenced = sequenced,
            verified = verified,
            rejected = rejected,
            firehose = firehose,
            jetstream = jetstream,
        )
    }
}

/// RAII handle for an active WebSocket consumer; unregisters on drop.
pub struct ConsumerGuard {
    inner: Arc<RelayMetricsInner>,
    id: u64,
    events_sent: Arc<AtomicU64>,
}

impl ConsumerGuard {
    /// Increments the delivered event counter for this subscriber.
    pub fn record_event_sent(&self) {
        self.events_sent.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for ConsumerGuard {
    fn drop(&mut self) {
        self.inner
            .consumers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

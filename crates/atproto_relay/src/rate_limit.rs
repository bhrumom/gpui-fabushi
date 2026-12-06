//! Pure-Rust per-host sliding-window rate limiter enforcing per-second, per-hour, and per-day quotas.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::Utc;

use crate::config::HostRateLimits;

const MS_PER_SEC: u64 = 1_000;
const MS_PER_MIN: u64 = 60_000;
const SECS_PER_HOUR: u64 = 3_600;
const MINS_PER_DAY: u64 = 1_440;

/// Identifies which quota window rejected an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitWindow {
    PerSecond,
    PerHour,
    PerDay,
}

impl std::fmt::Display for RateLimitWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PerSecond => f.write_str("per-second"),
            Self::PerHour => f.write_str("per-hour"),
            Self::PerDay => f.write_str("per-day"),
        }
    }
}

#[derive(Default)]
struct HostWindowState {
    /// Exact millisecond timestamps within the trailing 1,000 ms window.
    sec_hits_ms: VecDeque<u64>,
    /// 1-second buckets `(epoch_sec, count)` covering the trailing 3,600 seconds.
    hour_buckets: VecDeque<(u64, u64)>,
    hour_total: u64,
    /// 1-minute buckets `(epoch_min, count)` covering the trailing 1,440 minutes (24h).
    day_buckets: VecDeque<(u64, u64)>,
    day_total: u64,
}

impl HostWindowState {
    fn prune(&mut self, now_ms: u64) {
        let sec_cutoff = now_ms.saturating_sub(MS_PER_SEC);
        while let Some(&ts) = self.sec_hits_ms.front() {
            if ts <= sec_cutoff {
                self.sec_hits_ms.pop_front();
            } else {
                break;
            }
        }

        let now_sec = now_ms / MS_PER_SEC;
        let hour_cutoff_sec = now_sec.saturating_sub(SECS_PER_HOUR - 1);
        while let Some(&(bucket_sec, count)) = self.hour_buckets.front() {
            if bucket_sec < hour_cutoff_sec {
                self.hour_buckets.pop_front();
                self.hour_total = self.hour_total.saturating_sub(count);
            } else {
                break;
            }
        }

        let now_min = now_ms / MS_PER_MIN;
        let day_cutoff_min = now_min.saturating_sub(MINS_PER_DAY - 1);
        while let Some(&(bucket_min, count)) = self.day_buckets.front() {
            if bucket_min < day_cutoff_min {
                self.day_buckets.pop_front();
                self.day_total = self.day_total.saturating_sub(count);
            } else {
                break;
            }
        }
    }

    fn record(&mut self, now_ms: u64) {
        self.sec_hits_ms.push_back(now_ms);

        let now_sec = now_ms / MS_PER_SEC;
        match self.hour_buckets.back_mut() {
            Some((sec, count)) if *sec == now_sec => *count += 1,
            _ => self.hour_buckets.push_back((now_sec, 1)),
        }
        self.hour_total += 1;

        let now_min = now_ms / MS_PER_MIN;
        match self.day_buckets.back_mut() {
            Some((min, count)) if *min == now_min => *count += 1,
            _ => self.day_buckets.push_back((now_min, 1)),
        }
        self.day_total += 1;
    }
}

/// Thread-safe per-host sliding-window rate limiter enforcing per-second, per-hour, and per-day limits.
#[derive(Clone, Default)]
pub struct SlidingWindowLimiter {
    hosts: Arc<Mutex<HashMap<String, HostWindowState>>>,
}

impl SlidingWindowLimiter {
    /// Creates an empty rate limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks and records one event for `host` at the current wall-clock UTC millisecond timestamp.
    pub fn check_and_record(
        &self,
        host: &str,
        limits: HostRateLimits,
    ) -> Result<(), RateLimitWindow> {
        let now_ms = Utc::now().timestamp_millis().max(0) as u64;
        self.check_and_record_at(host, limits, now_ms)
    }

    /// Checks and records one event for `host` at an explicit millisecond timestamp `now_ms`.
    pub fn check_and_record_at(
        &self,
        host: &str,
        limits: HostRateLimits,
        now_ms: u64,
    ) -> Result<(), RateLimitWindow> {
        let mut map = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.entry(host.to_ascii_lowercase()).or_default();
        state.prune(now_ms);

        if state.sec_hits_ms.len() as u64 >= limits.per_sec {
            return Err(RateLimitWindow::PerSecond);
        }
        if state.hour_total >= limits.per_hour {
            return Err(RateLimitWindow::PerHour);
        }
        if state.day_total >= limits.per_day {
            return Err(RateLimitWindow::PerDay);
        }

        state.record(now_ms);
        Ok(())
    }

    /// Returns `(per_sec_count, per_hour_count, per_day_count)` for `host` at `now_ms`.
    pub fn current_counts_at(&self, host: &str, now_ms: u64) -> (u64, u64, u64) {
        let mut map = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = map.get_mut(&host.to_ascii_lowercase()) else {
            return (0, 0, 0);
        };
        state.prune(now_ms);
        (
            state.sec_hits_ms.len() as u64,
            state.hour_total,
            state.day_total,
        )
    }

    /// Clears recorded sliding-window counters for `host`.
    pub fn reset_host(&self, host: &str) {
        self.hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&host.to_ascii_lowercase());
    }
}

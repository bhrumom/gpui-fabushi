use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

#[derive(Debug)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub retry_after_secs: u64,
}

const MAX_RATE_LIMIT_BUCKETS: usize = 10_000;
const STALE_BUCKET_TTL: Duration = Duration::from_secs(120);
const SWEEP_MIN_INTERVAL: Duration = Duration::from_secs(5);

struct RateLimitState {
    buckets: HashMap<String, TokenBucket>,
    last_sweep: Instant,
}

/// Memory-bounded per-IP token-bucket HTTP rate limiter with amortized O(1) eviction.
#[derive(Debug)]
pub struct IpRateLimiter {
    rps: f64,
    burst: f64,
    state: Mutex<RateLimitState>,
}

impl std::fmt::Debug for RateLimitState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimitState")
            .field("bucket_count", &self.buckets.len())
            .finish()
    }
}

impl IpRateLimiter {
    pub fn new(rps: u32, burst: u32) -> Self {
        Self {
            rps: rps as f64,
            burst: burst as f64,
            state: Mutex::new(RateLimitState {
                buckets: HashMap::new(),
                last_sweep: Instant::now(),
            }),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.rps > 0.0 && self.burst > 0.0
    }

    pub fn check(&self, key: &str) -> RateLimitDecision {
        if !self.is_enabled() {
            return RateLimitDecision {
                allowed: true,
                retry_after_secs: 0,
            };
        }

        let now = Instant::now();
        let mut st = self.state.lock();

        // Amortized periodic sweep: never run O(N) retain on every request under flood.
        if st.buckets.len() >= MAX_RATE_LIMIT_BUCKETS
            && now.saturating_duration_since(st.last_sweep) >= SWEEP_MIN_INTERVAL
        {
            st.buckets.retain(|_, b| {
                now.saturating_duration_since(b.last_sweep_refill()) < STALE_BUCKET_TTL
            });
            st.last_sweep = now;
        }

        // Hard memory cap: if all 10k buckets are hot within the TTL window and key is brand-new,
        // shed new keys cleanly with 429 instead of growing memory unboundedly or scanning O(N).
        if st.buckets.len() >= MAX_RATE_LIMIT_BUCKETS && !st.buckets.contains_key(key) {
            return RateLimitDecision {
                allowed: false,
                retry_after_secs: 1,
            };
        }

        let bucket = st
            .buckets
            .entry(key.to_string())
            .or_insert_with(|| TokenBucket {
                tokens: self.burst,
                last_refill: now,
            });

        let elapsed = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            bucket.tokens = (bucket.tokens + elapsed * self.rps).min(self.burst);
            bucket.last_refill = now;
        }

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            RateLimitDecision {
                allowed: true,
                retry_after_secs: 0,
            }
        } else {
            let deficit = (1.0 - bucket.tokens).max(0.0);
            let wait_secs = (deficit / self.rps).ceil().max(1.0) as u64;
            RateLimitDecision {
                allowed: false,
                retry_after_secs: wait_secs,
            }
        }
    }
}

impl TokenBucket {
    #[inline]
    fn last_sweep_refill(&self) -> Instant {
        self.last_refill
    }
}

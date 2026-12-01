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

/// Memory-bounded per-IP token-bucket HTTP rate limiter.
#[derive(Debug)]
pub struct IpRateLimiter {
    rps: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, TokenBucket>>,
}

impl IpRateLimiter {
    pub fn new(rps: u32, burst: u32) -> Self {
        Self {
            rps: rps as f64,
            burst: burst as f64,
            buckets: Mutex::new(HashMap::new()),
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
        let mut map = self.buckets.lock();

        // Bound memory against spoofed-IP floods by pruning stale buckets
        if map.len() > 10_000 {
            let cutoff = Duration::from_secs(120);
            map.retain(|_, b| now.saturating_duration_since(b.last_refill) < cutoff);
        }

        let bucket = map.entry(key.to_string()).or_insert_with(|| TokenBucket {
            tokens: self.burst,
            last_refill: now,
        });

        let elapsed = now.saturating_duration_since(bucket.last_refill).as_secs_f64();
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

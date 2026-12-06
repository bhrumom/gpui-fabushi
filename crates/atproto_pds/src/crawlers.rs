//! Throttled federation crawl notification (`com.atproto.sync.requestCrawl`, 20-minute window).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atproto_core::lexicon::com_atproto::sync::RequestCrawlInput;

use crate::proxy::validate_outbound_url;

/// Minimum interval between `requestCrawl` notifications per relay URL (`20 minutes`, matching upstream PDS).
pub const CRAWL_NOTIFY_INTERVAL: Duration = Duration::from_secs(20 * 60);

/// Non-blocking throttled relay crawl notifier triggered on repository writes.
#[derive(Clone, Debug)]
pub struct CrawlNotifier {
    hostname: String,
    crawlers: Vec<String>,
    dev_mode: bool,
    client: reqwest::Client,
    last_notified: Arc<Mutex<HashMap<String, Instant>>>,
}

impl CrawlNotifier {
    /// Creates a new crawler notifier for `hostname` targeting `crawlers`.
    pub fn new(
        hostname: String,
        crawlers: Vec<String>,
        dev_mode: bool,
        client: reqwest::Client,
    ) -> Self {
        Self {
            hostname,
            crawlers,
            dev_mode,
            client,
            last_notified: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `true` and records `now` if `crawler` has not been notified within [`CRAWL_NOTIFY_INTERVAL`].
    pub fn should_notify_at(&self, crawler: &str, now: Instant) -> bool {
        let mut guard = self
            .last_notified
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.get(crawler)
            && now.saturating_duration_since(*prev) < CRAWL_NOTIFY_INTERVAL
        {
            return false;
        }
        guard.insert(crawler.to_owned(), now);
        true
    }

    /// Returns the configured relay crawler base URLs.
    pub fn crawlers(&self) -> &[String] {
        &self.crawlers
    }

    /// Schedules throttled non-blocking `POST /xrpc/com.atproto.sync.requestCrawl` calls for all crawlers.
    pub fn notify_of_update(&self) {
        if self.crawlers.is_empty() {
            return;
        }
        let now = Instant::now();
        for crawler in &self.crawlers {
            if !self.should_notify_at(crawler, now) {
                continue;
            }
            let endpoint = format!(
                "{}/xrpc/com.atproto.sync.requestCrawl",
                crawler.trim_end_matches('/')
            );
            let Ok(validated_url) = validate_outbound_url(&endpoint, self.dev_mode) else {
                tracing::warn!(crawler = %crawler, "skipping crawl notification due to SSRF policy");
                continue;
            };
            let client = self.client.clone();
            let payload = RequestCrawlInput {
                hostname: self.hostname.clone(),
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Err(err) = client
                        .post(validated_url.clone())
                        .json(&payload)
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await
                    {
                        tracing::debug!(url = %validated_url, error = %err, "crawl notification failed");
                    }
                });
            }
        }
    }
}

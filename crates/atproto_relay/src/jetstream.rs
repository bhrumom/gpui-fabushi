//! Jetstream JSON/zstd WebSocket engine (`WS /subscribe`): query validation, collection prefix globs,
//! microsecond cursor backfill, zstd compression, `requireHello`, and dynamic `options_update`.

use std::collections::{HashSet, VecDeque};

use axum::extract::ws::{Message, WebSocket};
use axum::http::HeaderMap;
use chrono::Utc;
use tokio::sync::broadcast;

use atproto_core::lexicon::com_atproto::sync::{
    JetstreamEvent, JetstreamEventKind, JetstreamOptionsUpdate, MAX_JETSTREAM_WANTED_COLLECTIONS,
    MAX_JETSTREAM_WANTED_DIDS,
};
use atproto_core::syntax::{Did, NsidPattern};

use crate::error::{RelayError, RelayResult};
use crate::metrics::ConsumerGuard;
use crate::sequencer::StoredJetstreamEvent;
use crate::store::RelayStore;

/// Maximum incoming client `options_update` frame size (`10 MiB` = `10,485,760` bytes).
pub const MAX_OPTIONS_UPDATE_BYTES: usize = 10_485_760;

/// Page size used during SQLite microsecond cursor backfill for Jetstream.
const JETSTREAM_BACKFILL_PAGE_SIZE: usize = 500;

/// Active filter state for a Jetstream subscriber (replaceable dynamically via `options_update`).
#[derive(Clone, Debug, Default)]
pub struct JetstreamSubscriberFilter {
    pub wanted_collections: Vec<NsidPattern>,
    pub wanted_dids: HashSet<Did>,
    pub max_message_size_bytes: Option<u64>,
}

impl JetstreamSubscriberFilter {
    /// Applies Jetstream filtering semantics:
    /// - Enforces `maxMessageSizeBytes` (if `Some(> 0)`).
    /// - Filters by `wantedDids` when non-empty.
    /// - `#account` and `#identity` events are ALWAYS delivered regardless of `wantedCollections`.
    /// - `#commit` events match when `wantedCollections` is empty OR any pattern matches `commit.collection`.
    pub fn matches(&self, event: &JetstreamEvent, payload_len: usize) -> bool {
        if let Some(limit) = self.max_message_size_bytes
            && limit > 0
            && (payload_len as u64) > limit
        {
            return false;
        }
        if !self.wanted_dids.is_empty() && !self.wanted_dids.contains(&event.did) {
            return false;
        }
        match event.kind {
            JetstreamEventKind::Account | JetstreamEventKind::Identity => true,
            JetstreamEventKind::Commit => {
                if self.wanted_collections.is_empty() {
                    return true;
                }
                event.commit.as_ref().is_some_and(|c| {
                    self.wanted_collections
                        .iter()
                        .any(|pat| pat.matches(&c.collection))
                })
            }
        }
    }

    /// Applies a validated client [`JetstreamOptionsUpdate`] atomically replacing filter criteria.
    pub fn apply_options_update(&mut self, update: JetstreamOptionsUpdate) -> RelayResult<()> {
        update
            .validate()
            .map_err(|e| RelayError::InvalidRequest(format!("invalid options_update: {e}")))?;
        self.wanted_collections = update.payload.wanted_collections;
        self.wanted_dids = update.payload.wanted_dids.into_iter().collect();
        self.max_message_size_bytes = update.payload.max_message_size_bytes;
        Ok(())
    }
}

/// Parsed and validated query parameters + headers for `WS /subscribe`.
#[derive(Clone, Debug)]
pub struct JetstreamQueryParams {
    pub filter: JetstreamSubscriberFilter,
    pub cursor: Option<i64>,
    pub compress: bool,
    pub require_hello: bool,
}

/// Parses raw query string and request headers for Jetstream `WS /subscribe`.
pub fn parse_jetstream_query(
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> RelayResult<JetstreamQueryParams> {
    let mut wanted_collections = Vec::new();
    let mut wanted_dids = HashSet::new();
    let mut cursor: Option<i64> = None;
    let mut compress = false;
    let mut max_message_size_bytes: Option<u64> = None;
    let mut require_hello = false;

    if let Some(enc) = headers.get("socket-encoding").and_then(|v| v.to_str().ok())
        && enc.trim().eq_ignore_ascii_case("zstd")
    {
        compress = true;
    }

    if let Some(q) = raw_query {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            let val = v.trim();
            match k.as_ref() {
                "wantedCollections" => {
                    if val.is_empty() {
                        continue;
                    }
                    let pat = NsidPattern::parse(val).map_err(|e| {
                        RelayError::InvalidRequest(format!(
                            "invalid wantedCollections pattern '{val}': {e}"
                        ))
                    })?;
                    wanted_collections.push(pat);
                    if wanted_collections.len() > MAX_JETSTREAM_WANTED_COLLECTIONS {
                        return Err(RelayError::InvalidRequest(format!(
                            "wantedCollections exceeds maximum {MAX_JETSTREAM_WANTED_COLLECTIONS}"
                        )));
                    }
                }
                "wantedDids" => {
                    if val.is_empty() {
                        continue;
                    }
                    let did = Did::parse(val).map_err(|e| {
                        RelayError::InvalidRequest(format!("invalid wantedDids entry '{val}': {e}"))
                    })?;
                    wanted_dids.insert(did);
                    if wanted_dids.len() > MAX_JETSTREAM_WANTED_DIDS {
                        return Err(RelayError::InvalidRequest(format!(
                            "wantedDids exceeds maximum {MAX_JETSTREAM_WANTED_DIDS}"
                        )));
                    }
                }
                "cursor" => {
                    if !val.is_empty() {
                        let parsed = val.parse::<i64>().map_err(|_| {
                            RelayError::InvalidRequest(format!(
                                "invalid Jetstream cursor '{val}': expected integer microseconds"
                            ))
                        })?;
                        cursor = Some(parsed);
                    }
                }
                "compress" => {
                    compress = compress || is_truthy_param(val);
                }
                "maxMessageSizeBytes" => {
                    if !val.is_empty() {
                        let parsed = val.parse::<u64>().map_err(|_| {
                            RelayError::InvalidRequest(format!(
                                "invalid maxMessageSizeBytes '{val}': expected unsigned integer"
                            ))
                        })?;
                        max_message_size_bytes = Some(parsed);
                    }
                }
                "requireHello" => {
                    require_hello = is_truthy_param(val);
                }
                _ => {}
            }
        }
    }

    Ok(JetstreamQueryParams {
        filter: JetstreamSubscriberFilter {
            wanted_collections,
            wanted_dids,
            max_message_size_bytes,
        },
        cursor,
        compress,
        require_hello,
    })
}

fn is_truthy_param(val: &str) -> bool {
    val.eq_ignore_ascii_case("true") || val == "1"
}

/// Compresses a Jetstream JSON payload using zstd (with optional shared dictionary).
pub fn compress_jetstream_payload(
    json_bytes: &[u8],
    dictionary: Option<&[u8]>,
) -> RelayResult<Vec<u8>> {
    if let Some(dict) = dictionary {
        let mut comp = zstd::bulk::Compressor::with_dictionary(3, dict)
            .map_err(|e| RelayError::Internal(format!("zstd dict compressor init failed: {e}")))?;
        comp.compress(json_bytes)
            .map_err(|e| RelayError::Internal(format!("zstd dict compress failed: {e}")))
    } else {
        zstd::stream::encode_all(json_bytes, 3)
            .map_err(|e| RelayError::Internal(format!("zstd compress failed: {e}")))
    }
}

/// Maximum decompressed Jetstream payload size (16 MiB) guarding against zstd zip-bombs.
pub const MAX_JETSTREAM_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Decompresses a zstd-encoded Jetstream binary WebSocket payload (with optional shared dictionary).
pub fn decompress_jetstream_payload(
    compressed: &[u8],
    dictionary: Option<&[u8]>,
) -> RelayResult<Vec<u8>> {
    if let Some(dict) = dictionary {
        let mut decomp = zstd::bulk::Decompressor::with_dictionary(dict).map_err(|e| {
            RelayError::Internal(format!("zstd dict decompressor init failed: {e}"))
        })?;
        decomp
            .decompress(compressed, MAX_JETSTREAM_DECOMPRESSED_BYTES)
            .map_err(|e| RelayError::InvalidRequest(format!("zstd dict decompress failed: {e}")))
    } else {
        use std::io::Read;
        let decoder = zstd::stream::read::Decoder::new(compressed)
            .map_err(|e| RelayError::InvalidRequest(format!("zstd decoder init failed: {e}")))?;
        let cap = (MAX_JETSTREAM_DECOMPRESSED_BYTES + 1) as u64;
        let mut out = Vec::new();
        decoder
            .take(cap)
            .read_to_end(&mut out)
            .map_err(|e| RelayError::InvalidRequest(format!("zstd decompress failed: {e}")))?;
        if out.len() > MAX_JETSTREAM_DECOMPRESSED_BYTES {
            return Err(RelayError::InvalidRequest(format!(
                "zstd decompressed payload exceeds {} byte limit",
                MAX_JETSTREAM_DECOMPRESSED_BYTES
            )));
        }
        Ok(out)
    }
}

/// Drives a Jetstream `WS /subscribe` WebSocket session with optional `requireHello`,
/// microsecond cursor backfill, live broadcast cutover, zstd compression, and dynamic `options_update`.
pub async fn drive_jetstream_socket(
    mut socket: WebSocket,
    store: RelayStore,
    sequencer: crate::sequencer::RelaySequencer,
    mut live_rx: tokio::sync::broadcast::Receiver<StoredJetstreamEvent>,
    mut initial_last_id: i64,
    mut params: JetstreamQueryParams,
    zstd_dictionary: Option<Vec<u8>>,
    consumer_guard: ConsumerGuard,
) {
    // If requireHello=true, pause all delivery until the first valid options_update arrives,
    // then start live-tailing from the post-hello watermark.
    if params.require_hello {
        loop {
            match socket.recv().await {
                Some(Ok(Message::Text(text))) => {
                    if apply_client_options_frame(text.as_str(), &mut params.filter).is_err() {
                        let _ = socket.send(Message::Close(None)).await;
                        return;
                    }
                    break;
                }
                Some(Ok(Message::Ping(payload))) => {
                    if socket.send(Message::Pong(payload)).await.is_err() {
                        return;
                    }
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Binary(_))) | Some(Ok(Message::Close(_))) | Some(Err(_))
                | None => {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
            }
        }
        live_rx = sequencer.subscribe_jetstream_internal();
        initial_last_id = store.latest_jetstream_id().unwrap_or(0);
    }

    let now_us = Utc::now().timestamp_micros();

    // Future cursor (> now_us) or omitted cursor silently live-tails without error.
    let mut backfill_cursor_us = params.cursor.filter(|&c| c <= now_us);
    let mut last_sent_id: i64 = if backfill_cursor_us.is_some() {
        0
    } else {
        initial_last_id
    };
    let mut backfill_queue: VecDeque<StoredJetstreamEvent> = VecDeque::new();

    // Phase 1: Microsecond cursor SQLite backfill.
    while backfill_cursor_us.is_some() || !backfill_queue.is_empty() {
        if backfill_queue.is_empty()
            && let Some(cur_us) = backfill_cursor_us
        {
            match store.load_jetstream_events_from(cur_us, last_sent_id, JETSTREAM_BACKFILL_PAGE_SIZE)
            {
                Ok(rows) if rows.is_empty() => {
                    backfill_cursor_us = None;
                }
                Ok(rows) => {
                    let page_len = rows.len();
                    for row in rows {
                        if let Ok(event) = serde_json::from_str::<JetstreamEvent>(&row.payload_json)
                        {
                            backfill_queue.push_back(StoredJetstreamEvent {
                                id: row.id,
                                seq: row.seq,
                                event,
                                payload_json: row.payload_json,
                            });
                        } else {
                            last_sent_id = last_sent_id.max(row.id);
                        }
                    }
                    if page_len < JETSTREAM_BACKFILL_PAGE_SIZE {
                        backfill_cursor_us = None;
                    }
                }
                Err(_) => {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
            }
        }

        if let Some(item) = backfill_queue.pop_front() {
            last_sent_id = last_sent_id.max(item.id);
            if params.filter.matches(&item.event, item.payload_json.len())
                && send_jetstream_event(
                    &mut socket,
                    &item.payload_json,
                    params.compress,
                    zstd_dictionary.as_deref(),
                    &consumer_guard,
                )
                .await
                .is_err()
            {
                return;
            }
        }
    }

    // Phase 2 & 3: Cutover dedup (`id > last_sent_id`) -> live broadcast with dynamic options_update.
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if apply_client_options_frame(text.as_str(), &mut params.filter).is_err() {
                            let _ = socket.send(Message::Close(None)).await;
                            return;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {
                        let _ = socket.send(Message::Close(None)).await;
                        return;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                }
            }
            live = live_rx.recv() => {
                match live {
                    Ok(item) => {
                        if item.id <= last_sent_id {
                            continue;
                        }
                        last_sent_id = item.id;
                        if params.filter.matches(&item.event, item.payload_json.len())
                            && send_jetstream_event(
                                &mut socket,
                                &item.payload_json,
                                params.compress,
                                zstd_dictionary.as_deref(),
                                &consumer_guard,
                            )
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_))
                    | Err(broadcast::error::RecvError::Closed) => {
                        let _ = socket.send(Message::Close(None)).await;
                        return;
                    }
                }
            }
        }
    }
}

fn apply_client_options_frame(
    text: &str,
    filter: &mut JetstreamSubscriberFilter,
) -> RelayResult<()> {
    if text.len() > MAX_OPTIONS_UPDATE_BYTES {
        return Err(RelayError::InvalidRequest(format!(
            "options_update frame {} bytes exceeds max {MAX_OPTIONS_UPDATE_BYTES}",
            text.len()
        )));
    }
    let update: JetstreamOptionsUpdate = serde_json::from_str(text).map_err(|e| {
        RelayError::InvalidRequest(format!("invalid Jetstream options_update JSON: {e}"))
    })?;
    filter.apply_options_update(update)
}

async fn send_jetstream_event(
    socket: &mut WebSocket,
    payload_json: &str,
    compress: bool,
    dictionary: Option<&[u8]>,
    consumer_guard: &ConsumerGuard,
) -> Result<(), ()> {
    let msg = if compress {
        let compressed =
            compress_jetstream_payload(payload_json.as_bytes(), dictionary).map_err(|_| ())?;
        Message::Binary(compressed.into())
    } else {
        Message::Text(payload_json.to_owned().into())
    };
    socket.send(msg).await.map_err(|_| ())?;
    consumer_guard.record_event_sent();
    Ok(())
}

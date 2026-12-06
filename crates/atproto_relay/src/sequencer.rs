//! Global monotonic Relay sequencer, Jetstream event publisher, and 3-phase `RelayFirehoseOutbox`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use tokio::sync::broadcast;

use atproto_core::lexicon::com_atproto::sync::{
    InfoEvent, JetstreamEvent, SubscribeReposErrorFrame, SubscribeReposMessage,
    encode_firehose_error, encode_firehose_frame,
};
use atproto_core::syntax::{Datetime, Did, Tid};

use crate::error::{RelayError, RelayResult};
use crate::metrics::RelayMetrics;
use crate::store::{NewJetstreamEventRow, RelayStore};

/// Backfill SQLite page size for `RelayFirehoseOutbox`.
pub const BACKFILL_PAGE_SIZE: usize = 500;

/// Sequenced global Relay event published to `com.atproto.sync.subscribeRepos` subscribers.
#[derive(Clone, Debug)]
pub struct SequencedRelayEvent {
    pub seq: i64,
    pub event_type: String,
    pub did: Did,
    pub host: String,
    pub rev: Option<Tid>,
    pub message: SubscribeReposMessage,
    pub frame_bytes: Vec<u8>,
    pub time_us: i64,
    pub created_at: Datetime,
}

/// Persisted Jetstream event broadcasted to live `/subscribe` WebSocket tasks.
#[derive(Clone, Debug)]
pub struct StoredJetstreamEvent {
    pub id: i64,
    pub seq: i64,
    pub event: JetstreamEvent,
    pub payload_json: String,
}

/// Coordinates atomic global sequencing, SQLite persistence, and live firehose + Jetstream fanout.
#[derive(Clone)]
pub struct RelaySequencer {
    store: RelayStore,
    metrics: RelayMetrics,
    firehose_tx: broadcast::Sender<SequencedRelayEvent>,
    jetstream_internal_tx: broadcast::Sender<StoredJetstreamEvent>,
    jetstream_public_tx: broadcast::Sender<JetstreamEvent>,
    emit_lock: Arc<Mutex<()>>,
    last_time_us: Arc<AtomicI64>,
    outbox_max_buffer_size: usize,
    jetstream_max_buffer_size: usize,
}

impl RelaySequencer {
    /// Creates a new global sequencer backed by `store` with bounded live channel capacities.
    pub fn new(
        store: RelayStore,
        metrics: RelayMetrics,
        outbox_max_buffer_size: usize,
        jetstream_max_buffer_size: usize,
    ) -> Self {
        let fh_cap = outbox_max_buffer_size.max(1);
        let js_cap = jetstream_max_buffer_size.max(1);
        let (firehose_tx, _) = broadcast::channel(fh_cap);
        let (jetstream_internal_tx, _) = broadcast::channel(js_cap);
        let (jetstream_public_tx, _) = broadcast::channel(js_cap);
        Self {
            store,
            metrics,
            firehose_tx,
            jetstream_internal_tx,
            jetstream_public_tx,
            emit_lock: Arc::new(Mutex::new(())),
            last_time_us: Arc::new(AtomicI64::new(0)),
            outbox_max_buffer_size: fh_cap,
            jetstream_max_buffer_size: js_cap,
        }
    }

    pub fn outbox_max_buffer_size(&self) -> usize {
        self.outbox_max_buffer_size
    }

    pub fn jetstream_max_buffer_size(&self) -> usize {
        self.jetstream_max_buffer_size
    }

    pub fn subscribe_firehose(&self) -> broadcast::Receiver<SequencedRelayEvent> {
        self.firehose_tx.subscribe()
    }

    pub fn subscribe_jetstream_public(&self) -> broadcast::Receiver<JetstreamEvent> {
        self.jetstream_public_tx.subscribe()
    }

    pub(crate) fn subscribe_jetstream_internal(&self) -> broadcast::Receiver<StoredJetstreamEvent> {
        self.jetstream_internal_tx.subscribe()
    }

    /// Generates a strictly monotonic UNIX microsecond timestamp.
    pub fn next_time_us(&self) -> i64 {
        let now = Utc::now().timestamp_micros();
        loop {
            let prev = self.last_time_us.load(Ordering::Relaxed);
            let next = if now > prev { now } else { prev + 1 };
            if self
                .last_time_us
                .compare_exchange(prev, next, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return next;
            }
        }
    }

    /// Atomically sequences a global firehose event and its derived Jetstream JSON events,
    /// persists both to SQLite, and broadcasts to live subscribers in strict order.
    pub fn emit<F>(
        &self,
        did: Did,
        host: String,
        rev: Option<Tid>,
        created_at: Datetime,
        build: F,
    ) -> RelayResult<SequencedRelayEvent>
    where
        F: FnOnce(i64, &mut dyn FnMut() -> i64) -> RelayResult<(SubscribeReposMessage, Vec<JetstreamEvent>)>,
    {
        let _guard = self.emit_lock.lock().unwrap_or_else(|e| e.into_inner());
        let event_time_us = self.next_time_us();
        let mut built_message: Option<SubscribeReposMessage> = None;
        let mut built_jetstream: Vec<(JetstreamEvent, String)> = Vec::new();

        let (seq, event_type, frame_bytes, js_ids) = self.store.append_sequenced_with_jetstream(
            &did,
            &host,
            rev.as_ref(),
            event_time_us,
            &created_at,
            |seq| {
                let mut next_ts = || self.next_time_us();
                let (msg, js_events) = build(seq, &mut next_ts)?;
                let frame_type = msg.frame_type().to_owned();
                let encoded = encode_firehose_frame(&msg)?;

                let mut rows = Vec::with_capacity(js_events.len());
                for evt in js_events {
                    let payload_json = serde_json::to_string(&evt).map_err(|e| {
                        RelayError::Internal(format!("failed serializing JetstreamEvent: {e}"))
                    })?;
                    let collection = evt
                        .commit
                        .as_ref()
                        .map(|c| c.collection.as_str().to_owned());
                    rows.push(NewJetstreamEventRow {
                        time_us: evt.time_us,
                        did: evt.did.clone(),
                        kind: evt.kind,
                        collection,
                        payload_json: payload_json.clone(),
                    });
                    built_jetstream.push((evt, payload_json));
                }

                built_message = Some(msg);
                Ok((frame_type, encoded, rows))
            },
        )?;

        let message = built_message.ok_or_else(|| {
            RelayError::Internal("relay sequencer builder did not produce message".to_owned())
        })?;
        self.metrics.inc_events_sequenced();

        let event = SequencedRelayEvent {
            seq,
            event_type,
            did,
            host,
            rev,
            message,
            frame_bytes,
            time_us: event_time_us,
            created_at,
        };
        let _ = self.firehose_tx.send(event.clone());

        for ((js_evt, payload_json), id) in built_jetstream.into_iter().zip(js_ids.into_iter()) {
            let _ = self.jetstream_public_tx.send(js_evt.clone());
            let _ = self.jetstream_internal_tx.send(StoredJetstreamEvent {
                id,
                seq,
                event: js_evt,
                payload_json,
            });
        }

        Ok(event)
    }

    /// Opens a 3-phase `RelayFirehoseOutbox` (live subscribe BEFORE SQLite backfill -> cutover -> live).
    pub fn open_outbox(&self, cursor: Option<i64>) -> RelayResult<RelayFirehoseOutbox> {
        let live_rx = self.firehose_tx.subscribe();
        let (min_seq, max_seq) = self.store.sequencer_bounds()?;

        let mut immediate_frames = VecDeque::new();
        let mut close_after_immediate = false;
        let mut backfill_cursor: Option<i64> = None;
        let mut last_sent_seq: i64 = 0;

        if let Some(c) = cursor {
            let latest = max_seq.unwrap_or(0);
            if c < 0 {
                let err = SubscribeReposErrorFrame {
                    error: "InvalidCursor".to_owned(),
                    message: Some("cursor must be non-negative".to_owned()),
                };
                immediate_frames.push_back(encode_firehose_error(&err)?);
                close_after_immediate = true;
            } else if c > latest {
                let err = SubscribeReposErrorFrame {
                    error: "FutureCursor".to_owned(),
                    message: Some(format!("cursor {c} is ahead of latest sequence {latest}")),
                };
                immediate_frames.push_back(encode_firehose_error(&err)?);
                close_after_immediate = true;
            } else if c > 0
                && let Some(oldest) = min_seq
                && c < oldest
            {
                let info = SubscribeReposMessage::Info(InfoEvent {
                    name: "OutdatedCursor".to_owned(),
                    message: Some(format!(
                        "requested cursor {c} predates oldest retained seq {oldest}"
                    )),
                });
                immediate_frames.push_back(encode_firehose_frame(&info)?);
                backfill_cursor = Some(oldest - 1);
                last_sent_seq = oldest - 1;
            } else {
                backfill_cursor = Some(c);
                last_sent_seq = c;
            }
        } else {
            last_sent_seq = max_seq.unwrap_or(0);
        }

        Ok(RelayFirehoseOutbox {
            store: self.store.clone(),
            live_rx,
            immediate_frames,
            close_after_immediate,
            backfill_cursor,
            backfill_buffer: VecDeque::new(),
            last_sent_seq,
            closed: false,
        })
    }
}

/// Output frame produced by [`RelayFirehoseOutbox::next_frame`].
#[derive(Clone, Debug)]
pub enum OutboxFrame {
    Data(Vec<u8>),
    TerminalError(Vec<u8>),
}

/// 3-phase `com.atproto.sync.subscribeRepos` stream state machine.
pub struct RelayFirehoseOutbox {
    store: RelayStore,
    live_rx: broadcast::Receiver<SequencedRelayEvent>,
    immediate_frames: VecDeque<Vec<u8>>,
    close_after_immediate: bool,
    backfill_cursor: Option<i64>,
    backfill_buffer: VecDeque<(i64, Vec<u8>)>,
    last_sent_seq: i64,
    closed: bool,
}

impl RelayFirehoseOutbox {
    /// Produces the next binary DRISL-CBOR frame, or `None` once cleanly terminated.
    pub async fn next_frame(&mut self) -> RelayResult<Option<OutboxFrame>> {
        if self.closed {
            return Ok(None);
        }
        if let Some(frame) = self.immediate_frames.pop_front() {
            if self.close_after_immediate && self.immediate_frames.is_empty() {
                self.closed = true;
                return Ok(Some(OutboxFrame::TerminalError(frame)));
            }
            return Ok(Some(OutboxFrame::Data(frame)));
        }
        if let Some((seq, bytes)) = self.backfill_buffer.pop_front() {
            self.last_sent_seq = seq;
            return Ok(Some(OutboxFrame::Data(bytes)));
        }
        if let Some(cur) = self.backfill_cursor {
            let page = self
                .store
                .load_sequenced_events_after(cur, BACKFILL_PAGE_SIZE)?;
            if page.is_empty() {
                self.backfill_cursor = None;
            } else {
                let page_len = page.len();
                let last = page.last().map(|r| r.seq).unwrap_or(cur);
                for row in page {
                    self.backfill_buffer.push_back((row.seq, row.cbor_frame));
                }
                self.backfill_cursor = if page_len < BACKFILL_PAGE_SIZE {
                    None
                } else {
                    Some(last)
                };
                if let Some((seq, bytes)) = self.backfill_buffer.pop_front() {
                    self.last_sent_seq = seq;
                    return Ok(Some(OutboxFrame::Data(bytes)));
                }
            }
        }
        loop {
            match self.live_rx.recv().await {
                Ok(evt) => {
                    if evt.seq <= self.last_sent_seq {
                        continue;
                    }
                    self.last_sent_seq = evt.seq;
                    return Ok(Some(OutboxFrame::Data(evt.frame_bytes)));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    self.closed = true;
                    let err = SubscribeReposErrorFrame {
                        error: "ConsumerTooSlow".to_owned(),
                        message: Some(format!(
                            "subscriber lagged behind relay stream by {skipped} events"
                        )),
                    };
                    return Ok(Some(OutboxFrame::TerminalError(encode_firehose_error(
                        &err,
                    )?)));
                }
                Err(broadcast::error::RecvError::Closed) => {
                    self.closed = true;
                    return Ok(None);
                }
            }
        }
    }
}

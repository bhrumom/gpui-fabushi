//! Persistent firehose sequencer and 3-phase `Outbox` stream (`com.atproto.sync.subscribeRepos`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use atproto_core::lexicon::com_atproto::sync::{
    InfoEvent, SubscribeReposErrorFrame, SubscribeReposMessage, encode_firehose_error,
    encode_firehose_frame,
};
use atproto_core::syntax::{Datetime, Did, DidDocument, Tid};

use crate::error::{PdsError, PdsResult};
use crate::store::PdsStore;

/// Page size used during Phase 1 SQLite backfill of `subscribeRepos`.
pub const BACKFILL_PAGE_SIZE: usize = 500;

/// Sequenced event published by the PDS sequencer and fanned out to subscribers (`atproto_relay`, M3, M4).
#[derive(Clone, Debug)]
pub struct SequencedPdsEvent {
    pub seq: i64,
    pub event_type: String,
    pub did: Did,
    pub rev: Option<Tid>,
    pub message: SubscribeReposMessage,
    pub frame_bytes: Vec<u8>,
    pub did_doc: Option<DidDocument>,
    pub created_at: Datetime,
}

/// Coordinates atomic SQLite persistence and in-order live broadcast of firehose events.
#[derive(Clone)]
pub struct PdsSequencer {
    store: PdsStore,
    tx: broadcast::Sender<SequencedPdsEvent>,
    emit_lock: Arc<Mutex<()>>,
    max_buffer_size: usize,
}

impl PdsSequencer {
    /// Creates a new sequencer backed by `store` with bounded live channel capacity `max_buffer_size`.
    pub fn new(store: PdsStore, max_buffer_size: usize) -> Self {
        let cap = max_buffer_size.max(1);
        let (tx, _) = broadcast::channel(cap);
        Self {
            store,
            tx,
            emit_lock: Arc::new(Mutex::new(())),
            max_buffer_size: cap,
        }
    }

    /// Subscribes directly to the live sequenced event broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<SequencedPdsEvent> {
        self.tx.subscribe()
    }

    /// Returns the configured live outbox buffer capacity.
    pub fn max_buffer_size(&self) -> usize {
        self.max_buffer_size
    }

    /// Persists and broadcasts a newly sequenced firehose event in strict monotonic `seq` order.
    pub fn emit<F>(
        &self,
        did: Did,
        rev: Option<Tid>,
        did_doc: Option<DidDocument>,
        created_at: Datetime,
        build_message: F,
    ) -> PdsResult<SequencedPdsEvent>
    where
        F: FnOnce(i64) -> SubscribeReposMessage,
    {
        let _guard = self.emit_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut built_message: Option<SubscribeReposMessage> = None;
        let (seq, event_type, frame_bytes) = self.store.append_sequencer_event(
            &did,
            rev.as_ref(),
            &created_at,
            |seq| {
                let msg = build_message(seq);
                let frame_type = msg.frame_type().to_owned();
                let encoded = encode_firehose_frame(&msg)?;
                built_message = Some(msg);
                Ok((frame_type, encoded))
            },
        )?;
        let message = built_message
            .ok_or_else(|| PdsError::Internal("sequencer message builder did not run".to_owned()))?;

        let event = SequencedPdsEvent {
            seq,
            event_type,
            did,
            rev,
            message,
            frame_bytes,
            did_doc,
            created_at,
        };
        let _ = self.tx.send(event.clone());
        Ok(event)
    }

    /// Opens a 3-phase `Outbox` stream (live subscribe BEFORE backfill -> cutover dedup -> live tail).
    pub fn open_outbox(&self, cursor: Option<i64>) -> PdsResult<FirehoseOutbox> {
        // Subscribe to live channel BEFORE reading DB bounds so zero events can be missed across cutover.
        let live_rx = self.tx.subscribe();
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
                    message: Some(format!(
                        "cursor {c} is ahead of latest sequence {latest}"
                    )),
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

        Ok(FirehoseOutbox {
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

/// Output frame produced by [`FirehoseOutbox::next_frame`].
#[derive(Clone, Debug)]
pub enum OutboxFrame {
    /// Regular binary DRISL-CBOR frame (`op: 1`).
    Data(Vec<u8>),
    /// Terminal binary DRISL-CBOR error frame (`op: -1`); caller MUST send and immediately close WebSocket.
    TerminalError(Vec<u8>),
}

/// 3-phase `com.atproto.sync.subscribeRepos` stream state machine (Backfill -> Cutover Dedup -> Live).
pub struct FirehoseOutbox {
    store: PdsStore,
    live_rx: broadcast::Receiver<SequencedPdsEvent>,
    immediate_frames: VecDeque<Vec<u8>>,
    close_after_immediate: bool,
    backfill_cursor: Option<i64>,
    backfill_buffer: VecDeque<(i64, Vec<u8>)>,
    last_sent_seq: i64,
    closed: bool,
}

impl FirehoseOutbox {
    /// Produces the next binary DRISL-CBOR frame, or `None` once cleanly closed after a terminal error.
    pub async fn next_frame(&mut self) -> PdsResult<Option<OutboxFrame>> {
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

        // Phase 1: DB backfill in 500-event pages.
        if let Some(cur) = self.backfill_cursor {
            let page = self
                .store
                .load_sequencer_events_after(cur, BACKFILL_PAGE_SIZE)?;
            if page.is_empty() {
                self.backfill_cursor = None;
            } else {
                let page_len = page.len();
                let last = page.last().map(|r| r.seq).unwrap_or(cur);
                for row in page {
                    self.backfill_buffer.push_back((row.seq, row.payload_cbor));
                }
                if page_len < BACKFILL_PAGE_SIZE {
                    self.backfill_cursor = None;
                } else {
                    self.backfill_cursor = Some(last);
                }
                if let Some((seq, bytes)) = self.backfill_buffer.pop_front() {
                    self.last_sent_seq = seq;
                    return Ok(Some(OutboxFrame::Data(bytes)));
                }
            }
        }

        // Phase 2 & 3: Cutover dedup (`seq > last_sent_seq`) -> live broadcast stream.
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
                            "subscriber lagged behind live stream by {skipped} events"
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

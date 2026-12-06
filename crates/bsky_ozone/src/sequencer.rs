//! Persistent label sequencer and 3-phase `Outbox` stream (`com.atproto.label.subscribeLabels`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use atproto_core::label::SignedLabel;
use atproto_core::lexicon::com_atproto::label::{
    Label, LabelInfoEvent, LabelsEvent, SubscribeLabelsMessage, encode_labels_error,
    encode_labels_frame,
};
use atproto_core::lexicon::com_atproto::sync::SubscribeReposErrorFrame;

use crate::error::OzoneResult;
use crate::store::OzoneStore;

/// Page size used during SQLite backfill of `com.atproto.label.subscribeLabels`.
pub const LABEL_BACKFILL_PAGE_SIZE: usize = 250;

/// Sequenced batch of signed labels published to live subscribers.
#[derive(Clone, Debug)]
pub struct SequencedLabelBatch {
    pub seq: i64,
    pub labels: Vec<Label>,
    pub frame_bytes: Vec<u8>,
}

/// Coordinates atomic SQLite label sequencing and monotonic live broadcast.
#[derive(Clone)]
pub struct LabelSequencer {
    store: OzoneStore,
    tx: broadcast::Sender<SequencedLabelBatch>,
    emit_lock: Arc<Mutex<()>>,
    backfill_window_seq: i64,
}

impl LabelSequencer {
    /// Creates a new label sequencer backed by `store`.
    pub fn new(store: OzoneStore, outbox_buffer_size: usize, backfill_window_seq: i64) -> Self {
        let cap = outbox_buffer_size.max(1);
        let (tx, _) = broadcast::channel(cap);
        Self {
            store,
            tx,
            emit_lock: Arc::new(Mutex::new(())),
            backfill_window_seq: backfill_window_seq.max(1),
        }
    }

    /// Subscribes directly to the live sequenced label broadcast channel.
    pub fn subscribe(&self) -> broadcast::Receiver<SequencedLabelBatch> {
        self.tx.subscribe()
    }

    /// Persists signed labels atomically in SQLite, encodes the 2-item DRISL-CBOR `#labels` frame,
    /// and broadcasts the batch to all connected subscribers.
    pub fn publish_signed_labels(&self, signed: &[SignedLabel]) -> OzoneResult<SequencedLabelBatch> {
        let _guard = self.emit_lock.lock().unwrap_or_else(|e| e.into_inner());
        let inserted = self.store.insert_signed_labels(signed)?;
        let seq = inserted.last().map(|(s, _)| *s).unwrap_or(0);
        let labels: Vec<Label> = inserted.into_iter().map(|(_, lbl)| lbl).collect();
        let msg = SubscribeLabelsMessage::Labels(LabelsEvent {
            seq,
            labels: labels.clone(),
        });
        let frame_bytes = encode_labels_frame(&msg)?;
        let batch = SequencedLabelBatch {
            seq,
            labels,
            frame_bytes,
        };
        let _ = self.tx.send(batch.clone());
        Ok(batch)
    }

    /// Opens a 3-phase `LabelOutbox` stream subscribing to live events BEFORE reading SQLite bounds.
    pub fn open_outbox(&self, cursor: Option<i64>) -> OzoneResult<LabelOutbox> {
        // Subscribe BEFORE querying SQLite bounds so zero labels are lost across backfill cutover.
        let live_rx = self.tx.subscribe();
        let (min_seq, max_seq) = self.store.label_seq_bounds()?;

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
                immediate_frames.push_back(encode_labels_error(&err)?);
                close_after_immediate = true;
            } else if c > latest {
                let err = SubscribeReposErrorFrame {
                    error: "FutureCursor".to_owned(),
                    message: Some(format!("cursor {c} is ahead of latest sequence {latest}")),
                };
                immediate_frames.push_back(encode_labels_error(&err)?);
                close_after_immediate = true;
            } else {
                let effective_oldest = min_seq.map(|m| {
                    let window_floor = latest.saturating_sub(self.backfill_window_seq) + 1;
                    m.max(window_floor)
                });
                if c > 0
                    && let Some(oldest) = effective_oldest
                    && c < oldest
                {
                    let info = SubscribeLabelsMessage::Info(LabelInfoEvent {
                        name: "OutdatedCursor".to_owned(),
                        message: Some(format!(
                            "requested cursor {c} predates oldest retained seq {oldest}"
                        )),
                    });
                    immediate_frames.push_back(encode_labels_frame(&info)?);
                    backfill_cursor = Some(oldest - 1);
                    last_sent_seq = oldest - 1;
                } else {
                    backfill_cursor = Some(c);
                    last_sent_seq = c;
                }
            }
        } else {
            last_sent_seq = max_seq.unwrap_or(0);
        }

        Ok(LabelOutbox {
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

/// Output frame produced by [`LabelOutbox::next_frame`].
#[derive(Clone, Debug)]
pub enum LabelOutboxFrame {
    /// Regular binary 2-item DRISL-CBOR frame (`op: 1`, `#labels` or `#info`).
    Data(Vec<u8>),
    /// Terminal binary 2-item DRISL-CBOR error frame (`op: -1`); send then close socket.
    TerminalError(Vec<u8>),
}

/// 3-phase `com.atproto.label.subscribeLabels` stream state machine (Backfill -> Dedup -> Live).
pub struct LabelOutbox {
    store: OzoneStore,
    live_rx: broadcast::Receiver<SequencedLabelBatch>,
    immediate_frames: VecDeque<Vec<u8>>,
    close_after_immediate: bool,
    backfill_cursor: Option<i64>,
    backfill_buffer: VecDeque<(i64, Vec<u8>)>,
    last_sent_seq: i64,
    closed: bool,
}

impl LabelOutbox {
    /// Produces the next binary DRISL-CBOR frame, or `None` once cleanly closed.
    pub async fn next_frame(&mut self) -> OzoneResult<Option<LabelOutboxFrame>> {
        if self.closed {
            return Ok(None);
        }

        if let Some(frame) = self.immediate_frames.pop_front() {
            if self.close_after_immediate && self.immediate_frames.is_empty() {
                self.closed = true;
                return Ok(Some(LabelOutboxFrame::TerminalError(frame)));
            }
            return Ok(Some(LabelOutboxFrame::Data(frame)));
        }

        if let Some((seq, bytes)) = self.backfill_buffer.pop_front() {
            self.last_sent_seq = seq;
            return Ok(Some(LabelOutboxFrame::Data(bytes)));
        }

        // Phase 1: DB backfill in bounded pages.
        if let Some(cur) = self.backfill_cursor {
            let page = self
                .store
                .load_labels_after_seq(cur, LABEL_BACKFILL_PAGE_SIZE)?;
            if page.is_empty() {
                self.backfill_cursor = None;
            } else {
                let page_len = page.len();
                let last = page.last().map(|(s, _)| *s).unwrap_or(cur);
                for (seq, label) in page {
                    let msg = SubscribeLabelsMessage::Labels(LabelsEvent {
                        seq,
                        labels: vec![label],
                    });
                    let frame = encode_labels_frame(&msg)?;
                    self.backfill_buffer.push_back((seq, frame));
                }
                if page_len < LABEL_BACKFILL_PAGE_SIZE {
                    self.backfill_cursor = None;
                } else {
                    self.backfill_cursor = Some(last);
                }
                if let Some((seq, bytes)) = self.backfill_buffer.pop_front() {
                    self.last_sent_seq = seq;
                    return Ok(Some(LabelOutboxFrame::Data(bytes)));
                }
            }
        }

        // Phase 2 & 3: Cutover dedup (`seq > last_sent_seq`) -> live broadcast stream.
        loop {
            match self.live_rx.recv().await {
                Ok(batch) => {
                    if batch.seq <= self.last_sent_seq {
                        continue;
                    }
                    self.last_sent_seq = batch.seq;
                    return Ok(Some(LabelOutboxFrame::Data(batch.frame_bytes)));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    self.closed = true;
                    let err = SubscribeReposErrorFrame {
                        error: "ConsumerTooSlow".to_owned(),
                        message: Some(format!(
                            "subscriber lagged behind live label stream by {skipped} batches"
                        )),
                    };
                    return Ok(Some(LabelOutboxFrame::TerminalError(encode_labels_error(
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

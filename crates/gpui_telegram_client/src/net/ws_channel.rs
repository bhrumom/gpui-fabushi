use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};
use parking_lot::RwLock;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

pub const WS_CHANNEL_BROADCAST_CAPACITY: usize = 2048;
pub const WEBMCP_PENDING_RESULT_MAX: usize = 16;
pub const WEBMCP_PENDING_RESULT_TTL: Duration = Duration::from_secs(25);

#[derive(Clone)]
pub struct WsChannel {
    outbound_tx: Arc<RwLock<Option<mpsc::UnboundedSender<WsClientFrame>>>>,
    inbound_rx: Arc<RwLock<Option<mpsc::UnboundedReceiver<WsServerFrame>>>>,
    broadcast_tx: broadcast::Sender<WsServerFrame>,
    pending_webmcp_results: Arc<RwLock<VecDeque<(Instant, WsClientFrame)>>>,
}

impl WsChannel {
    pub fn new() -> Self {
        let (broadcast_tx, _) = broadcast::channel(WS_CHANNEL_BROADCAST_CAPACITY);
        Self {
            outbound_tx: Arc::new(RwLock::new(None)),
            inbound_rx: Arc::new(RwLock::new(None)),
            broadcast_tx,
            pending_webmcp_results: Arc::new(RwLock::new(VecDeque::new())),
        }
    }

    fn prune_expired_locked(queue: &mut VecDeque<(Instant, WsClientFrame)>, now: Instant) {
        while let Some((ts, _)) = queue.front() {
            if now.saturating_duration_since(*ts) > WEBMCP_PENDING_RESULT_TTL {
                queue.pop_front();
            } else {
                break;
            }
        }
    }

    fn enqueue_webmcp_result_locked(
        queue: &mut VecDeque<(Instant, WsClientFrame)>,
        frame: WsClientFrame,
        enqueued_at: Instant,
    ) {
        let now = Instant::now();
        Self::prune_expired_locked(queue, now);
        if let WsClientFrame::MiniAppWebMcpResult(ref incoming) = frame {
            queue.retain(|(_, existing)| {
                !matches!(
                    existing,
                    WsClientFrame::MiniAppWebMcpResult(r) if r.request_id == incoming.request_id
                )
            });
        }
        while queue.len() >= WEBMCP_PENDING_RESULT_MAX {
            queue.pop_front();
        }
        queue.push_back((enqueued_at, frame));
    }

    fn send_webmcp_result_frame(&self, mut frame: WsClientFrame) -> bool {
        // Lock ordering: always acquire `outbound_tx` before `pending_webmcp_results`
        // (matching `attach_channels`) so a result can never strand across reconnect.
        let out_guard = self.outbound_tx.read();
        if let Some(tx) = out_guard.as_ref() {
            match tx.send(frame) {
                Ok(()) => return true,
                Err(mpsc::error::SendError(unsent)) => {
                    frame = unsent;
                }
            }
        }
        let mut pending = self.pending_webmcp_results.write();
        Self::enqueue_webmcp_result_locked(&mut pending, frame, Instant::now());
        true
    }

    pub fn send(&self, frame: WsClientFrame) -> bool {
        match frame {
            WsClientFrame::MiniAppWebMcpResult(_) => self.send_webmcp_result_frame(frame),
            other => {
                if let Some(tx) = self.outbound_tx.read().as_ref() {
                    tx.send(other).is_ok()
                } else {
                    false
                }
            }
        }
    }

    /// Re-queues an unsent `MiniAppWebMcpResult` when a socket breaks mid-write so it flushes
    /// immediately once the transport reconnects (subject to `WEBMCP_PENDING_RESULT_TTL`).
    pub fn requeue_webmcp_result(&self, frame: WsClientFrame) {
        if !matches!(frame, WsClientFrame::MiniAppWebMcpResult(_)) {
            return;
        }
        let mut pending = self.pending_webmcp_results.write();
        Self::enqueue_webmcp_result_locked(&mut pending, frame, Instant::now());
    }

    /// Detaches the active outbound sender during a transient disconnect while preserving any
    /// buffered `MiniAppWebMcpResult` frames for immediate flush upon reconnect.
    pub fn detach_outbound(&self) {
        *self.outbound_tx.write() = None;
    }

    /// Number of unexpired `MiniAppWebMcpResult` frames currently buffered awaiting reconnect.
    pub fn pending_webmcp_result_count(&self) -> usize {
        let mut pending = self.pending_webmcp_results.write();
        Self::prune_expired_locked(&mut pending, Instant::now());
        pending.len()
    }

    pub fn try_recv(&self) -> Option<WsServerFrame> {
        let mut rx_guard = self.inbound_rx.write();
        if let Some(rx) = rx_guard.as_mut() {
            rx.try_recv().ok()
        } else {
            None
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WsServerFrame> {
        self.broadcast_tx.subscribe()
    }

    pub fn dispatch_inbound(&self, frame: WsServerFrame) {
        let _ = self.broadcast_tx.send(frame);
    }

    pub fn attach_channels(
        &self,
        outbound: mpsc::UnboundedSender<WsClientFrame>,
        inbound: mpsc::UnboundedReceiver<WsServerFrame>,
    ) {
        {
            let mut out_guard = self.outbound_tx.write();
            *out_guard = Some(outbound.clone());
            let mut pending = self.pending_webmcp_results.write();
            let now = Instant::now();
            Self::prune_expired_locked(&mut pending, now);
            while let Some((ts, frame)) = pending.pop_front() {
                if now.saturating_duration_since(ts) <= WEBMCP_PENDING_RESULT_TTL {
                    let _ = outbound.send(frame);
                }
            }
        }
        *self.inbound_rx.write() = Some(inbound);
    }

    /// Detaches active channels and drains any buffered inbound frames and pending WebMCP results
    /// so stale events from a previous account can never be delivered to a subsequent account.
    pub fn reset(&self) {
        *self.outbound_tx.write() = None;
        self.pending_webmcp_results.write().clear();
        if let Some(mut rx) = self.inbound_rx.write().take() {
            while rx.try_recv().is_ok() {}
        }
    }
}

impl Default for WsChannel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpResponse;

    fn sample_webmcp_frame(req_id: &str, ok: bool) -> WsClientFrame {
        WsClientFrame::MiniAppWebMcpResult(MiniAppWebMcpResponse {
            request_id: req_id.to_string(),
            ok,
            ..Default::default()
        })
    }

    #[test]
    fn ws_channel_buffers_webmcp_results_across_disconnect_and_flushes_on_reconnect() {
        let ch = WsChannel::new();

        // Non-WebMCP frame still returns false when disconnected.
        assert!(!ch.send(WsClientFrame::Ping { nonce: 1 }));

        // WebMCP results sent while disconnected are buffered and return true.
        assert!(ch.send(sample_webmcp_frame("wmcp_buf_1", true)));
        assert!(ch.send(sample_webmcp_frame("wmcp_buf_2", false)));
        // Deduplicate by request_id (newer overwrites older).
        assert!(ch.send(sample_webmcp_frame("wmcp_buf_2", true)));
        assert_eq!(ch.pending_webmcp_result_count(), 2);

        // On reconnect (attach_channels), buffered results flush in order.
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (_in_tx, in_rx) = mpsc::unbounded_channel();
        ch.attach_channels(out_tx, in_rx);
        assert_eq!(ch.pending_webmcp_result_count(), 0);

        let f1 = out_rx.try_recv().expect("first buffered result flushed");
        let f2 = out_rx.try_recv().expect("second buffered result flushed");
        assert!(matches!(
            f1,
            WsClientFrame::MiniAppWebMcpResult(r) if r.request_id == "wmcp_buf_1" && r.ok
        ));
        assert!(matches!(
            f2,
            WsClientFrame::MiniAppWebMcpResult(r) if r.request_id == "wmcp_buf_2" && r.ok
        ));

        // If the outbound receiver drops before detach_outbound, send still buffers cleanly.
        drop(out_rx);
        assert!(ch.send(sample_webmcp_frame("wmcp_dropped_rx", true)));
        assert_eq!(ch.pending_webmcp_result_count(), 1);

        // reset() clears pending results so a previous account never leaks to the next.
        ch.reset();
        assert_eq!(ch.pending_webmcp_result_count(), 0);
    }

    #[test]
    fn ws_channel_enforces_webmcp_buffer_cap_and_ttl() {
        let ch = WsChannel::new();

        // Inject an expired entry directly to verify TTL pruning on attach.
        if let Some(expired_at) = Instant::now().checked_sub(WEBMCP_PENDING_RESULT_TTL + Duration::from_secs(5)) {
            ch.pending_webmcp_results
                .write()
                .push_back((expired_at, sample_webmcp_frame("wmcp_expired", true)));
        }

        for i in 0..(WEBMCP_PENDING_RESULT_MAX + 4) {
            assert!(ch.send(sample_webmcp_frame(&format!("wmcp_cap_{i}"), true)));
        }
        assert_eq!(ch.pending_webmcp_result_count(), WEBMCP_PENDING_RESULT_MAX);

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (_in_tx, in_rx) = mpsc::unbounded_channel();
        ch.attach_channels(out_tx, in_rx);

        let mut drained_ids = Vec::new();
        while let Ok(WsClientFrame::MiniAppWebMcpResult(r)) = out_rx.try_recv() {
            drained_ids.push(r.request_id);
        }
        assert_eq!(drained_ids.len(), WEBMCP_PENDING_RESULT_MAX);
        assert!(!drained_ids.iter().any(|id| id == "wmcp_expired"));
        assert_eq!(drained_ids.first().map(String::as_str), Some("wmcp_cap_4"));
        assert_eq!(
            drained_ids.last().map(String::as_str),
            Some("wmcp_cap_19")
        );
    }
}

use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};

pub const WS_CHANNEL_BROADCAST_CAPACITY: usize = 2048;

#[derive(Clone)]
pub struct WsChannel {
    outbound_tx: Arc<RwLock<Option<mpsc::UnboundedSender<WsClientFrame>>>>,
    inbound_rx: Arc<RwLock<Option<mpsc::UnboundedReceiver<WsServerFrame>>>>,
    broadcast_tx: broadcast::Sender<WsServerFrame>,
}

impl WsChannel {
    pub fn new() -> Self {
        let (broadcast_tx, _) = broadcast::channel(WS_CHANNEL_BROADCAST_CAPACITY);
        Self {
            outbound_tx: Arc::new(RwLock::new(None)),
            inbound_rx: Arc::new(RwLock::new(None)),
            broadcast_tx,
        }
    }

    pub fn send(&self, frame: WsClientFrame) -> bool {
        if let Some(tx) = self.outbound_tx.read().as_ref() {
            tx.send(frame).is_ok()
        } else {
            false
        }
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
        *self.outbound_tx.write() = Some(outbound);
        *self.inbound_rx.write() = Some(inbound);
    }

    /// Detaches active channels and drains any buffered inbound frames so stale events from a
    /// previous account can never be delivered to a subsequent account.
    pub fn reset(&self) {
        *self.outbound_tx.write() = None;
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

use chrono::Utc;
use gpui_telegram_core::types::{
    ChatId, MessageFlags, MessageId, MsgId, PeerId, TopicId, UserId, UserStatus,
};
use gpui_telegram_proto::contracts::CallSignalRequest;
use gpui_telegram_proto::message::{
    DeleteTombstone, MessageContent, MessageItem, ReactionCount, ReplyHeader,
};
use gpui_telegram_proto::sync::{
    PtsUpdate, ReactionEvent, ReadHistoryEvent, SyncGetDifferenceResponse, UpdateEvent,
};
use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};
use gpui_telegram_webrtc::signaling::SignalingFrame;
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

pub type WsMessageSentHandler = Arc<
    dyn Fn(ChatId, UserId, MsgId, String, Option<MsgId>, Option<TopicId>, i64, bool) + Send + Sync,
>;

const WS_CLIENT_OUTBOUND_QUEUE_CAP: usize = 256;
const BUS_OUTBOUND_QUEUE_CAP: usize = 1024;

#[derive(Clone)]
enum ClientFrameSender {
    Bounded(mpsc::Sender<WsServerFrame>),
    Unbounded(mpsc::UnboundedSender<WsServerFrame>),
}

impl ClientFrameSender {
    fn send(&self, frame: WsServerFrame) -> std::result::Result<(), ()> {
        match self {
            Self::Bounded(tx) => tx.try_send(frame).map_err(|_| ()),
            Self::Unbounded(tx) => tx.send(frame).map_err(|_| ()),
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Bounded(tx) => tx.is_closed(),
            Self::Unbounded(tx) => tx.is_closed(),
        }
    }

    fn same_channel(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bounded(a), Self::Bounded(b)) => a.same_channel(b),
            (Self::Unbounded(a), Self::Unbounded(b)) => a.same_channel(b),
            _ => false,
        }
    }
}

#[derive(Clone)]
struct WsSubscriberEntry {
    session_id: Option<String>,
    device_id: Option<String>,
    sender: ClientFrameSender,
    evict_tx: Option<Arc<tokio::sync::watch::Sender<bool>>>,
    webmcp_capable: Arc<AtomicBool>,
}

impl WsSubscriberEntry {
    fn is_live(&self) -> bool {
        !self.sender.is_closed() && !self.evict_tx.as_ref().is_some_and(|tx| *tx.borrow())
    }

    fn signal_evicted(&self) {
        if let Some(ref tx) = self.evict_tx {
            let _ = tx.send(true);
        }
    }
}

struct BusTaskGuard {
    tasks: Arc<RwLock<Vec<tokio::task::AbortHandle>>>,
}

impl Drop for BusTaskGuard {
    fn drop(&mut self) {
        let drained: Vec<_> = self.tasks.write().drain(..).collect();
        for handle in drained {
            handle.abort();
        }
    }
}

struct WsTaskGuard {
    tasks: Arc<RwLock<HashMap<u64, Vec<tokio::task::AbortHandle>>>>,
    shutdown_tx: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Drop for WsTaskGuard {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        let drained: Vec<_> = self.tasks.write().drain().collect();
        for (_conn_id, handles) in drained {
            for handle in handles {
                handle.abort();
            }
        }
    }
}

/// GatewayHub manages real-time WebSocket connections across multiple devices per user,
/// chat event fan-out, and bidirectional frame handling.
#[derive(Clone)]
pub struct GatewayHub {
    /// Multi-device socket registry: UserId -> list of active socket entries
    subscribers: Arc<RwLock<HashMap<UserId, Vec<WsSubscriberEntry>>>>,
    /// Chat subscriptions: ChatId -> Set of subscribed UserIds
    chat_subscribers: Arc<RwLock<HashMap<i64, HashSet<UserId>>>>,
    /// Next allocated sequential message ID
    next_msg_id: Arc<AtomicI64>,
    /// Server presentation sequence counter (PTS)
    next_pts: Arc<AtomicU64>,
    /// Optional attached message pipeline for real persistence and deduplication
    pipeline: Arc<RwLock<Option<Arc<crate::messaging::pipeline::MessagePipeline>>>>,
    /// Optional attached server database for membership queries
    db: Arc<RwLock<Option<Arc<crate::db::ServerDatabase>>>>,
    /// Optional Tantivy search indexer for real-time WS message indexing
    search_indexer: Arc<RwLock<Option<Arc<crate::search::tantivy_indexer::TantivyIndexer>>>>,
    /// Optional WebRTC signaling hub for call session state & relay
    signaling_hub: Arc<RwLock<Option<Arc<crate::webrtc::signaling_hub::SignalingHub>>>>,
    /// Optional WebMCP Mini App broker for RPC response & human takeover routing
    webmcp_broker: Arc<RwLock<Option<Arc<crate::miniapp_webmcp::MiniAppWebMcpBroker>>>>,
    /// Optional Coding Agent broker for single-device local host dispatch & streaming
    coding_agent_broker: Arc<RwLock<Option<Arc<crate::coding_agent_broker::CodingAgentBroker>>>>,
    /// Optional CrossNodeEventBus for cluster-wide stateless event fan-out
    event_bus: Arc<RwLock<Option<Arc<dyn crate::bus::CrossNodeEventBus>>>>,
    /// Ordered bounded outbound bus publisher channel
    outbound_bus_tx: Arc<RwLock<Option<mpsc::Sender<(String, crate::bus::ServerEvent)>>>>,
    /// Background task abort handles for active event bus tasks
    bus_tasks: Arc<RwLock<Vec<tokio::task::AbortHandle>>>,
    /// Guard that aborts background event bus tasks when all GatewayHub handles drop
    bus_guard: Arc<BusTaskGuard>,
    /// Active WebSocket helper task abort handles keyed by connection id
    ws_tasks: Arc<RwLock<HashMap<u64, Vec<tokio::task::AbortHandle>>>>,
    /// Monotonic WebSocket connection id allocator
    next_ws_conn_id: Arc<AtomicU64>,
    /// Shutdown signal broadcast to active WebSocket connections
    shutdown_tx: Arc<tokio::sync::watch::Sender<bool>>,
    /// Guard that signals and aborts active WebSocket tasks when all GatewayHub handles drop
    ws_guard: Arc<WsTaskGuard>,
    /// Optional callback invoked when a remote SessionRevoked event arrives
    session_revoked_handler: Arc<RwLock<Option<Arc<dyn Fn(u64, &str) + Send + Sync>>>>,
    /// Optional callback invoked after a plaintext WsClientFrame::SendMessage commits new PTS
    message_sent_handler: Arc<RwLock<Option<WsMessageSentHandler>>>,
    /// Optional callback invoked when a user establishes an active WS connection (for send_when_online)
    on_user_online_handler: Arc<RwLock<Option<Arc<dyn Fn(UserId) + Send + Sync>>>>,
    /// Shared liveness token for clean background task shutdown
    liveness: Arc<()>,
}

struct WeakGatewayHub {
    subscribers: std::sync::Weak<RwLock<HashMap<UserId, Vec<WsSubscriberEntry>>>>,
    chat_subscribers: std::sync::Weak<RwLock<HashMap<i64, HashSet<UserId>>>>,
    next_msg_id: std::sync::Weak<AtomicI64>,
    next_pts: std::sync::Weak<AtomicU64>,
    pipeline: std::sync::Weak<RwLock<Option<Arc<crate::messaging::pipeline::MessagePipeline>>>>,
    db: std::sync::Weak<RwLock<Option<Arc<crate::db::ServerDatabase>>>>,
    search_indexer:
        std::sync::Weak<RwLock<Option<Arc<crate::search::tantivy_indexer::TantivyIndexer>>>>,
    signaling_hub: std::sync::Weak<RwLock<Option<Arc<crate::webrtc::signaling_hub::SignalingHub>>>>,
    webmcp_broker: std::sync::Weak<RwLock<Option<Arc<crate::miniapp_webmcp::MiniAppWebMcpBroker>>>>,
    coding_agent_broker:
        std::sync::Weak<RwLock<Option<Arc<crate::coding_agent_broker::CodingAgentBroker>>>>,
    event_bus: std::sync::Weak<RwLock<Option<Arc<dyn crate::bus::CrossNodeEventBus>>>>,
    outbound_bus_tx:
        std::sync::Weak<RwLock<Option<mpsc::Sender<(String, crate::bus::ServerEvent)>>>>,
    bus_tasks: std::sync::Weak<RwLock<Vec<tokio::task::AbortHandle>>>,
    bus_guard: std::sync::Weak<BusTaskGuard>,
    ws_tasks: std::sync::Weak<RwLock<HashMap<u64, Vec<tokio::task::AbortHandle>>>>,
    next_ws_conn_id: std::sync::Weak<AtomicU64>,
    shutdown_tx: std::sync::Weak<tokio::sync::watch::Sender<bool>>,
    ws_guard: std::sync::Weak<WsTaskGuard>,
    session_revoked_handler: std::sync::Weak<RwLock<Option<Arc<dyn Fn(u64, &str) + Send + Sync>>>>,
    message_sent_handler: std::sync::Weak<RwLock<Option<WsMessageSentHandler>>>,
    on_user_online_handler: std::sync::Weak<RwLock<Option<Arc<dyn Fn(UserId) + Send + Sync>>>>,
    liveness: std::sync::Weak<()>,
}

impl WeakGatewayHub {
    fn upgrade(&self) -> Option<GatewayHub> {
        Some(GatewayHub {
            subscribers: self.subscribers.upgrade()?,
            chat_subscribers: self.chat_subscribers.upgrade()?,
            next_msg_id: self.next_msg_id.upgrade()?,
            next_pts: self.next_pts.upgrade()?,
            pipeline: self.pipeline.upgrade()?,
            db: self.db.upgrade()?,
            search_indexer: self.search_indexer.upgrade()?,
            signaling_hub: self.signaling_hub.upgrade()?,
            webmcp_broker: self.webmcp_broker.upgrade()?,
            coding_agent_broker: self.coding_agent_broker.upgrade()?,
            event_bus: self.event_bus.upgrade()?,
            outbound_bus_tx: self.outbound_bus_tx.upgrade()?,
            bus_tasks: self.bus_tasks.upgrade()?,
            bus_guard: self.bus_guard.upgrade()?,
            ws_tasks: self.ws_tasks.upgrade()?,
            next_ws_conn_id: self.next_ws_conn_id.upgrade()?,
            shutdown_tx: self.shutdown_tx.upgrade()?,
            ws_guard: self.ws_guard.upgrade()?,
            session_revoked_handler: self.session_revoked_handler.upgrade()?,
            message_sent_handler: self.message_sent_handler.upgrade()?,
            on_user_online_handler: self.on_user_online_handler.upgrade()?,
            liveness: self.liveness.upgrade()?,
        })
    }
}

impl std::fmt::Debug for GatewayHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayHub")
            .field("subscribers_count", &self.subscribers.read().len())
            .field(
                "chat_subscribers_count",
                &self.chat_subscribers.read().len(),
            )
            .finish()
    }
}

impl Default for GatewayHub {
    fn default() -> Self {
        let bus_tasks = Arc::new(RwLock::new(Vec::new()));
        let bus_guard = Arc::new(BusTaskGuard {
            tasks: bus_tasks.clone(),
        });
        let ws_tasks = Arc::new(RwLock::new(HashMap::new()));
        let (shutdown_tx_raw, _shutdown_rx) = tokio::sync::watch::channel(false);
        let shutdown_tx = Arc::new(shutdown_tx_raw);
        let ws_guard = Arc::new(WsTaskGuard {
            tasks: ws_tasks.clone(),
            shutdown_tx: shutdown_tx.clone(),
        });
        Self {
            subscribers: Arc::new(RwLock::new(HashMap::new())),
            chat_subscribers: Arc::new(RwLock::new(HashMap::new())),
            next_msg_id: Arc::new(AtomicI64::new(1001)),
            next_pts: Arc::new(AtomicU64::new(1)),
            pipeline: Arc::new(RwLock::new(None)),
            db: Arc::new(RwLock::new(None)),
            search_indexer: Arc::new(RwLock::new(None)),
            signaling_hub: Arc::new(RwLock::new(None)),
            webmcp_broker: Arc::new(RwLock::new(None)),
            coding_agent_broker: Arc::new(RwLock::new(None)),
            event_bus: Arc::new(RwLock::new(None)),
            outbound_bus_tx: Arc::new(RwLock::new(None)),
            bus_tasks,
            bus_guard,
            ws_tasks,
            next_ws_conn_id: Arc::new(AtomicU64::new(0)),
            shutdown_tx,
            ws_guard,
            session_revoked_handler: Arc::new(RwLock::new(None)),
            message_sent_handler: Arc::new(RwLock::new(None)),
            on_user_online_handler: Arc::new(RwLock::new(None)),
            liveness: Arc::new(()),
        }
    }
}

impl GatewayHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pipeline(
        &self,
        pipeline: Arc<crate::messaging::pipeline::MessagePipeline>,
        db: Arc<crate::db::ServerDatabase>,
    ) {
        *self.pipeline.write() = Some(pipeline);
        *self.db.write() = Some(db);
    }

    pub fn set_search_indexer(&self, indexer: Arc<crate::search::tantivy_indexer::TantivyIndexer>) {
        *self.search_indexer.write() = Some(indexer);
    }

    pub fn set_signaling_hub(&self, sh: Arc<crate::webrtc::signaling_hub::SignalingHub>) {
        *self.signaling_hub.write() = Some(sh);
    }

    pub fn signaling_hub(&self) -> Option<Arc<crate::webrtc::signaling_hub::SignalingHub>> {
        self.signaling_hub.read().clone()
    }

    pub fn set_webmcp_broker(&self, broker: Arc<crate::miniapp_webmcp::MiniAppWebMcpBroker>) {
        *self.webmcp_broker.write() = Some(broker);
    }

    pub fn set_coding_agent_broker(
        &self,
        broker: Arc<crate::coding_agent_broker::CodingAgentBroker>,
    ) {
        *self.coding_agent_broker.write() = Some(broker);
    }

    pub fn has_connected_user(&self, user_id: UserId) -> bool {
        self.subscribers
            .read()
            .get(&user_id)
            .is_some_and(|entries| entries.iter().any(|e| e.is_live()))
    }

    pub fn set_session_revoked_handler(&self, handler: Arc<dyn Fn(u64, &str) + Send + Sync>) {
        *self.session_revoked_handler.write() = Some(handler);
    }

    pub fn set_message_sent_handler(&self, handler: WsMessageSentHandler) {
        *self.message_sent_handler.write() = Some(handler);
    }

    pub fn set_on_user_online_handler(&self, handler: Arc<dyn Fn(UserId) + Send + Sync>) {
        *self.on_user_online_handler.write() = Some(handler);
    }

    pub fn notify_user_online(&self, user_id: UserId) {
        if let Some(handler) = self.on_user_online_handler.read().clone() {
            handler(user_id);
        }
    }

    pub fn set_event_bus(&self, bus: Arc<dyn crate::bus::CrossNodeEventBus>) {
        {
            let mut tasks = self.bus_tasks.write();
            for handle in tasks.drain(..) {
                handle.abort();
            }
        }
        *self.outbound_bus_tx.write() = None;
        *self.event_bus.write() = Some(bus);
        self.ensure_bus_started();
    }

    /// Subscribe to the hub shutdown signal (`true` when shutting down).
    pub fn subscribe_shutdown(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Returns `true` if `shutdown()` has been initiated on this hub.
    pub fn is_shutdown(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    fn register_ws_tasks(&self, handles: Vec<tokio::task::AbortHandle>) -> u64 {
        let conn_id = self.next_ws_conn_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.ws_tasks.write().insert(conn_id, handles);
        if self.is_shutdown() {
            if let Some(removed) = self.ws_tasks.write().remove(&conn_id) {
                for handle in removed {
                    handle.abort();
                }
            }
        }
        conn_id
    }

    fn unregister_ws_tasks(&self, conn_id: u64) {
        self.ws_tasks.write().remove(&conn_id);
    }

    /// Signals all active WebSocket connections to close, aborts background bus & WS helper tasks,
    /// and clears strong references to `TantivyIndexer`, `ServerDatabase`, `MessagePipeline`,
    /// `SignalingHub`, and `CrossNodeEventBus`.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);

        let ws_drained: Vec<_> = self.ws_tasks.write().drain().collect();
        let mut forward_handles_for_reap = Vec::new();
        for (_conn_id, handles) in ws_drained {
            // Index 0 is forward_task (which sends Message::Close(None) on shutdown_tx);
            // abort helper tasks (like sig_task) immediately, and give forward_task a brief
            // bounded grace period to flush the WebSocket Close frame cleanly.
            for (idx, handle) in handles.into_iter().enumerate() {
                if idx == 0 {
                    forward_handles_for_reap.push(handle);
                } else {
                    handle.abort();
                }
            }
        }
        if !forward_handles_for_reap.is_empty() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    for handle in forward_handles_for_reap {
                        handle.abort();
                    }
                });
            }
        }

        let bus_drained: Vec<_> = self.bus_tasks.write().drain(..).collect();
        for handle in bus_drained {
            handle.abort();
        }

        let old_outbound = self.outbound_bus_tx.write().take();
        drop(old_outbound);

        let old_subs: Vec<_> = self.subscribers.write().drain().collect();
        drop(old_subs);

        let old_chat_subs: Vec<_> = self.chat_subscribers.write().drain().collect();
        drop(old_chat_subs);

        let old_search = self.search_indexer.write().take();
        drop(old_search);

        let old_pipeline = self.pipeline.write().take();
        drop(old_pipeline);

        let old_db = self.db.write().take();
        drop(old_db);

        let old_sh = self.signaling_hub.write().take();
        drop(old_sh);

        let old_webmcp = self.webmcp_broker.write().take();
        drop(old_webmcp);

        let old_coding = self.coding_agent_broker.write().take();
        drop(old_coding);

        let old_bus = self.event_bus.write().take();
        drop(old_bus);

        let old_revoked = self.session_revoked_handler.write().take();
        drop(old_revoked);

        let old_msg_sent = self.message_sent_handler.write().take();
        drop(old_msg_sent);

        let old_online = self.on_user_online_handler.write().take();
        drop(old_online);
    }

    fn downgrade(&self) -> WeakGatewayHub {
        WeakGatewayHub {
            subscribers: Arc::downgrade(&self.subscribers),
            chat_subscribers: Arc::downgrade(&self.chat_subscribers),
            next_msg_id: Arc::downgrade(&self.next_msg_id),
            next_pts: Arc::downgrade(&self.next_pts),
            pipeline: Arc::downgrade(&self.pipeline),
            db: Arc::downgrade(&self.db),
            search_indexer: Arc::downgrade(&self.search_indexer),
            signaling_hub: Arc::downgrade(&self.signaling_hub),
            webmcp_broker: Arc::downgrade(&self.webmcp_broker),
            coding_agent_broker: Arc::downgrade(&self.coding_agent_broker),
            event_bus: Arc::downgrade(&self.event_bus),
            outbound_bus_tx: Arc::downgrade(&self.outbound_bus_tx),
            bus_tasks: Arc::downgrade(&self.bus_tasks),
            bus_guard: Arc::downgrade(&self.bus_guard),
            ws_tasks: Arc::downgrade(&self.ws_tasks),
            next_ws_conn_id: Arc::downgrade(&self.next_ws_conn_id),
            shutdown_tx: Arc::downgrade(&self.shutdown_tx),
            ws_guard: Arc::downgrade(&self.ws_guard),
            session_revoked_handler: Arc::downgrade(&self.session_revoked_handler),
            message_sent_handler: Arc::downgrade(&self.message_sent_handler),
            on_user_online_handler: Arc::downgrade(&self.on_user_online_handler),
            liveness: Arc::downgrade(&self.liveness),
        }
    }

    pub fn ensure_bus_started(&self) {
        if self.is_shutdown() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(bus) = self.event_bus.read().clone() else {
            return;
        };

        let mut tasks = self.bus_tasks.write();
        if !tasks.is_empty() && self.outbound_bus_tx.read().is_some() {
            return;
        }
        for handle in tasks.drain(..) {
            handle.abort();
        }

        let (out_tx, mut out_rx) =
            mpsc::channel::<(String, crate::bus::ServerEvent)>(BUS_OUTBOUND_QUEUE_CAP);
        *self.outbound_bus_tx.write() = Some(out_tx);

        let bus_out = bus.clone();
        let liveness_out = Arc::downgrade(&self.liveness);
        let out_handle = rt.spawn(async move {
            while let Some((channel, event)) = out_rx.recv().await {
                if liveness_out.upgrade().is_none() {
                    break;
                }
                if let Err(e) = bus_out.publish(&channel, &event).await {
                    warn!("CrossNodeEventBus publish failed on {channel}: {e}");
                }
            }
        });
        tasks.push(out_handle.abort_handle());

        let hub_weak = self.downgrade();
        let liveness_in = Arc::downgrade(&self.liveness);
        let in_handle = rt.spawn(async move {
            let local_node_id = bus.node_id().to_string();
            let mut sub_user = match bus.subscribe("user:*").await {
                Ok(s) => s,
                Err(e) => {
                    warn!("GatewayHub failed to subscribe user:*: {e}");
                    return;
                }
            };
            let mut sub_chat = match bus.subscribe("chat:*").await {
                Ok(s) => s,
                Err(e) => {
                    warn!("GatewayHub failed to subscribe chat:*: {e}");
                    return;
                }
            };
            let mut sub_sys = match bus.subscribe("system:*").await {
                Ok(s) => s,
                Err(e) => {
                    warn!("GatewayHub failed to subscribe system:*: {e}");
                    return;
                }
            };

            loop {
                if liveness_in.upgrade().is_none() {
                    break;
                }

                let evt_res = tokio::select! {
                    r = sub_user.recv() => r,
                    r = sub_chat.recv() => r,
                    r = sub_sys.recv() => r,
                };

                match evt_res {
                    Ok(evt) => {
                        if evt.origin_node_id == local_node_id {
                            continue;
                        }
                        let Some(hub) = hub_weak.upgrade() else {
                            break;
                        };
                        hub.handle_remote_event(evt);
                    }
                    Err(crate::bus::EventBusError::ChannelLagged(n)) => {
                        warn!("GatewayHub cluster subscription lagged {n} events");
                        continue;
                    }
                    Err(crate::bus::EventBusError::ChannelClosed) => {
                        break;
                    }
                    Err(e) => {
                        warn!("GatewayHub cluster subscription error: {e}");
                        continue;
                    }
                }
            }
        });
        tasks.push(in_handle.abort_handle());
    }

    fn handle_remote_event(&self, evt: crate::bus::ServerEvent) {
        match evt.payload {
            crate::bus::EventPayload::RawJson { event_type, data }
                if event_type == "ws_server_frame" =>
            {
                let Ok(frame) = serde_json::from_value::<WsServerFrame>(data) else {
                    return;
                };
                if let Some(uid_str) = evt.channel.strip_prefix("user:") {
                    if let Ok(uid) = uid_str.parse::<u64>() {
                        self.broadcast_to_user_local(UserId(uid), frame);
                    }
                } else if let Some(cid_str) = evt.channel.strip_prefix("chat:") {
                    if let Ok(cid) = cid_str.parse::<i64>() {
                        let targets = self.filter_and_prune_chat_subscribers(cid);
                        for uid in targets {
                            self.broadcast_to_user_local(uid, frame.clone());
                        }
                    }
                } else if evt.channel.starts_with("system:") {
                    let targets: Vec<UserId> = self.subscribers.read().keys().copied().collect();
                    for uid in targets {
                        self.broadcast_to_user_local(uid, frame.clone());
                    }
                }
            }
            crate::bus::EventPayload::SessionRevoked {
                user_id,
                session_id,
                reason: _,
            } => {
                if let Some(handler) = self.session_revoked_handler.read().clone() {
                    handler(user_id, &session_id);
                }
                self.disconnect_session(UserId(user_id), &session_id);
            }
            _ => {}
        }
    }

    pub fn event_bus(&self) -> Option<Arc<dyn crate::bus::CrossNodeEventBus>> {
        self.event_bus.read().clone()
    }

    /// Register an active WebSocket connection sender for a user (legacy unbounded API for test harnesses)
    pub fn register(&self, user_id: UserId, sender: mpsc::UnboundedSender<WsServerFrame>) {
        self.register_session(user_id, None, sender);
    }

    /// Register an active WebSocket connection sender associated with an optional session_id
    pub fn register_session(
        &self,
        user_id: UserId,
        session_id: Option<String>,
        sender: mpsc::UnboundedSender<WsServerFrame>,
    ) {
        self.register_sender_inner(
            user_id,
            session_id,
            None,
            ClientFrameSender::Unbounded(sender),
            None,
        );
    }

    /// Register an active WebSocket connection sender associated with optional session_id and device_id.
    pub fn register_session_with_device(
        &self,
        user_id: UserId,
        session_id: Option<String>,
        device_id: Option<String>,
        sender: mpsc::UnboundedSender<WsServerFrame>,
    ) {
        self.register_sender_inner(
            user_id,
            session_id,
            device_id,
            ClientFrameSender::Unbounded(sender),
            None,
        );
    }

    /// Register a bounded WebSocket connection sender (`mpsc::channel(256)`) that evicts slow consumers
    /// instead of allowing unbounded RAM growth.
    pub fn register_bounded_session(
        &self,
        user_id: UserId,
        session_id: Option<String>,
        sender: mpsc::Sender<WsServerFrame>,
    ) {
        self.register_sender_inner(
            user_id,
            session_id,
            None,
            ClientFrameSender::Bounded(sender),
            None,
        );
    }

    /// Register a bounded WebSocket connection sender paired with an eviction signal and optional
    /// verified `device_id` so full-queue eviction actively closes stalled sockets and device-scoped
    /// commands can target the exact desktop host.
    fn register_bounded_session_with_evict(
        &self,
        user_id: UserId,
        session_id: Option<String>,
        device_id: Option<String>,
        sender: mpsc::Sender<WsServerFrame>,
        evict_tx: Arc<tokio::sync::watch::Sender<bool>>,
    ) {
        self.register_sender_inner(
            user_id,
            session_id,
            device_id,
            ClientFrameSender::Bounded(sender),
            Some(evict_tx),
        );
    }

    fn register_sender_inner(
        &self,
        user_id: UserId,
        session_id: Option<String>,
        device_id: Option<String>,
        sender: ClientFrameSender,
        evict_tx: Option<Arc<tokio::sync::watch::Sender<bool>>>,
    ) {
        if self.is_shutdown() {
            return;
        }
        self.ensure_bus_started();
        let normalized_device_id = device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut subs = self.subscribers.write();
        subs.entry(user_id).or_default().push(WsSubscriberEntry {
            session_id,
            device_id: normalized_device_id,
            sender,
            evict_tx,
            webmcp_capable: Arc::new(AtomicBool::new(false)),
        });
        info!("Registered new WebSocket connection for {}", user_id);
    }

    /// Pushes a real-time [`UpdateEvent`] to active WebSocket connection(s) belonging to
    /// `(user_id, target_device_id)`, falling back to desktop/active sockets of `user_id` if no
    /// socket recorded an explicit matching `device_id`, and returns `true` if at least one local
    /// subscriber accepted the frame.
    pub async fn send_to_user_device(
        &self,
        user_id: u64,
        target_device_id: &str,
        event: UpdateEvent,
    ) -> bool {
        let uid = UserId(user_id);
        let target_dev = target_device_id.trim();
        let frame = WsServerFrame::Update(event);
        let delivered = {
            let mut subs = self.subscribers.write();
            if let Some(entries) = subs.get_mut(&uid) {
                entries.retain(|e| e.is_live());
                let mut count = 0usize;

                // 1. Exact device_id match (or session_id match for test harnesses).
                if !target_dev.is_empty() {
                    let has_device_match = entries.iter().any(|e| {
                        e.device_id.as_deref() == Some(target_dev)
                            || e.session_id.as_deref() == Some(target_dev)
                    });
                    if has_device_match {
                        entries.retain(|e| {
                            let matches = e.device_id.as_deref() == Some(target_dev)
                                || e.session_id.as_deref() == Some(target_dev);
                            if !matches {
                                return true;
                            }
                            if e.sender.send(frame.clone()).is_ok() {
                                count += 1;
                                true
                            } else {
                                e.signal_evicted();
                                false
                            }
                        });
                    }
                }

                // 2. Fallback to untagged desktop (WebMCP-capable) subscribers when socket didn't carry device_id.
                //    Never deliver to sockets explicitly bound to a DIFFERENT device_id (preserves isolation & event_bus fanout).
                let allow_untagged = |e: &WsSubscriberEntry| {
                    target_dev.is_empty() || e.device_id.is_none()
                };
                if count == 0 && !entries.is_empty() {
                    let has_desktop = entries.iter().any(|e| {
                        allow_untagged(e) && e.webmcp_capable.load(Ordering::Relaxed)
                    });
                    if has_desktop {
                        entries.retain(|e| {
                            if !allow_untagged(e) || !e.webmcp_capable.load(Ordering::Relaxed) {
                                return true;
                            }
                            if e.sender.send(frame.clone()).is_ok() {
                                count += 1;
                                true
                            } else {
                                e.signal_evicted();
                                false
                            }
                        });
                    }
                }

                // 3. Final fallback: deliver only to untagged active subscribers of `user_id`
                //    (never to sockets explicitly tagged with a different device_id).
                if count == 0 && !entries.is_empty() {
                    entries.retain(|e| {
                        if !allow_untagged(e) {
                            return true;
                        }
                        if e.sender.send(frame.clone()).is_ok() {
                            count += 1;
                            true
                        } else {
                            e.signal_evicted();
                            false
                        }
                    });
                }

                if entries.is_empty() {
                    subs.remove(&uid);
                }
                count > 0
            } else {
                false
            }
        };
        if !delivered {
            self.publish_to_event_bus(format!("user:{user_id}"), &frame);
        }
        delivered
    }

    /// Unregister a specific bounded connection sender for a user
    pub fn unregister_bounded_sender(&self, user_id: UserId, sender: &mpsc::Sender<WsServerFrame>) {
        let target = ClientFrameSender::Bounded(sender.clone());
        self.unregister_sender_inner(user_id, &target);
    }

    fn unregister_sender_inner(&self, user_id: UserId, target: &ClientFrameSender) {
        let mut subs = self.subscribers.write();
        if let Some(entries) = subs.get_mut(&user_id) {
            entries.retain(|e| e.is_live() && !e.sender.same_channel(target));
            if entries.is_empty() {
                subs.remove(&user_id);
            }
        }
        info!("Unregistered WebSocket connection for {}", user_id);
    }

    /// Unregister all connections for a user
    pub fn unregister(&self, user_id: UserId) {
        self.subscribers.write().remove(&user_id);
    }

    /// Disconnect active sockets for a specific session
    pub fn disconnect_session(&self, user_id: UserId, session_id: &str) {
        let mut removed = Vec::new();
        {
            let mut subs = self.subscribers.write();
            if let Some(entries) = subs.get_mut(&user_id) {
                let mut i = 0;
                while i < entries.len() {
                    let matches = entries[i].session_id.as_deref() == Some(session_id);
                    if matches {
                        removed.push(entries.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
                if entries.is_empty() {
                    subs.remove(&user_id);
                }
            }
        }
        for entry in removed {
            if entry
                .sender
                .send(WsServerFrame::Error {
                    code: 401,
                    message: "Session has been revoked".into(),
                    details: None,
                })
                .is_err()
            {
                entry.signal_evicted();
            }
        }
    }

    /// Disconnect all active sockets for a user (called on logout/revocation)
    pub fn disconnect_user(&self, user_id: UserId) {
        let entries = self.subscribers.write().remove(&user_id);
        if let Some(list) = entries {
            for entry in list {
                if entry
                    .sender
                    .send(WsServerFrame::Error {
                        code: 401,
                        message: "Session has been revoked".into(),
                        details: None,
                    })
                    .is_err()
                {
                    entry.signal_evicted();
                }
            }
        }
    }

    /// Get active connection count for a specific user
    pub fn user_connection_count(&self, user_id: UserId) -> usize {
        self.subscribers
            .read()
            .get(&user_id)
            .map(|list| list.iter().filter(|e| e.is_live()).count())
            .unwrap_or(0)
    }

    /// Returns true if `user_id` currently has an open socket for `session_id`.
    pub fn has_user_session(&self, user_id: UserId, session_id: &str) -> bool {
        self.subscribers
            .read()
            .get(&user_id)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|e| e.is_live() && e.session_id.as_deref() == Some(session_id))
            })
    }

    /// Marks the subscriber matching `sender` as WebMCP-capable (e.g. a desktop client that sent
    /// `MiniAppCapabilitiesSync`, `MiniAppWebMcpResult`, or `MiniAppTakeoverState`).
    fn mark_sender_webmcp_capable(&self, user_id: UserId, sender: &ClientFrameSender) {
        if let Some(entries) = self.subscribers.read().get(&user_id) {
            for entry in entries {
                if entry.sender.same_channel(sender) {
                    entry.webmcp_capable.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// Marks active socket(s) belonging to `(user_id, session_id)` as WebMCP-capable so future
    /// WebMCP commands prefer them over non-desktop sockets.
    pub fn mark_user_session_webmcp_capable(&self, user_id: UserId, session_id: &str) {
        if let Some(entries) = self.subscribers.read().get(&user_id) {
            for entry in entries {
                if entry.is_live() && entry.session_id.as_deref() == Some(session_id) {
                    entry.webmcp_capable.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// Sends a frame strictly to a single active socket matching `session_id`.
    pub fn send_to_user_session(
        &self,
        user_id: UserId,
        session_id: &str,
        frame: WsServerFrame,
    ) -> bool {
        let mut subs = self.subscribers.write();
        let Some(entries) = subs.get_mut(&user_id) else {
            return false;
        };
        entries.retain(|e| e.is_live());
        if let Some(pos) = entries
            .iter()
            .rposition(|e| e.session_id.as_deref() == Some(session_id))
        {
            if entries[pos].sender.send(frame).is_ok() {
                return true;
            }
            entries[pos].signal_evicted();
            entries.remove(pos);
        }
        if entries.is_empty() {
            subs.remove(&user_id);
        }
        false
    }

    /// Sends a frame to at most ONE active WS connection of `user_id` (preferring `preferred_session_id`),
    /// returning `Some(delivered_session_id)` or `None` if offline. Never broadcasts to all devices.
    pub fn send_to_single_user_connection(
        &self,
        user_id: UserId,
        preferred_session_id: Option<&str>,
        frame: WsServerFrame,
    ) -> Option<Option<String>> {
        let mut subs = self.subscribers.write();
        let entries = subs.get_mut(&user_id)?;
        entries.retain(|e| e.is_live());
        if entries.is_empty() {
            subs.remove(&user_id);
            return None;
        }
        if let Some(pref) = preferred_session_id {
            if let Some(pos) = entries
                .iter()
                .rposition(|e| e.session_id.as_deref() == Some(pref))
            {
                let sid = entries[pos].session_id.clone();
                if entries[pos].sender.send(frame.clone()).is_ok() {
                    return Some(sid);
                }
                entries[pos].signal_evicted();
                entries.remove(pos);
            }
        }
        while let Some(last) = entries.pop() {
            let sid = last.session_id.clone();
            if last.sender.send(frame.clone()).is_ok() {
                entries.push(last);
                return Some(sid);
            }
            last.signal_evicted();
        }
        subs.remove(&user_id);
        None
    }

    /// Total count of all active WebSocket connections across all users
    pub fn total_connections(&self) -> usize {
        self.subscribers
            .read()
            .values()
            .map(|list| list.iter().filter(|e| e.is_live()).count())
            .sum()
    }

    /// Returns whether a cross-node event bus is attached to this hub.
    pub fn has_event_bus(&self) -> bool {
        self.event_bus.read().is_some()
    }

    /// Local-only broadcast frame to all active device sockets belonging to a user on this process,
    /// returning the number of live local sockets that accepted the frame.
    pub fn broadcast_to_user_local_counted(&self, user_id: UserId, frame: WsServerFrame) -> usize {
        let mut subs = self.subscribers.write();
        if let Some(entries) = subs.get_mut(&user_id) {
            let mut delivered = 0usize;
            entries.retain(|e| {
                if e.is_live() && e.sender.send(frame.clone()).is_ok() {
                    delivered += 1;
                    true
                } else {
                    e.signal_evicted();
                    false
                }
            });
            if entries.is_empty() {
                subs.remove(&user_id);
            }
            delivered
        } else {
            0
        }
    }

    /// Delivers a WebMCP command to `user_id`'s live local sockets, preferring sockets tagged as
    /// WebMCP-capable (e.g., Desktop hosts that have previously synced capabilities or answered
    /// WebMCP RPCs) and falling back to all live sockets if none are tagged or all tagged sockets
    /// failed delivery. Returns the number of live local sockets that accepted the frame.
    pub fn broadcast_webmcp_command_counted(&self, user_id: UserId, frame: WsServerFrame) -> usize {
        let delivered = {
            let mut subs = self.subscribers.write();
            if let Some(entries) = subs.get_mut(&user_id) {
                entries.retain(|e| e.is_live());
                let has_tagged = entries
                    .iter()
                    .any(|e| e.webmcp_capable.load(Ordering::Relaxed));
                let mut count = 0usize;
                if has_tagged {
                    entries.retain(|e| {
                        if !e.webmcp_capable.load(Ordering::Relaxed) {
                            return true;
                        }
                        if e.sender.send(frame.clone()).is_ok() {
                            count += 1;
                            true
                        } else {
                            e.signal_evicted();
                            false
                        }
                    });
                }
                if count == 0 && !entries.is_empty() {
                    entries.retain(|e| {
                        if e.sender.send(frame.clone()).is_ok() {
                            count += 1;
                            true
                        } else {
                            e.signal_evicted();
                            false
                        }
                    });
                }
                if entries.is_empty() {
                    subs.remove(&user_id);
                }
                count
            } else {
                0
            }
        };
        self.publish_to_event_bus(format!("user:{}", user_id.0), &frame);
        delivered
    }

    /// Local-only broadcast frame to all active device sockets belonging to a user on this process
    pub fn broadcast_to_user_local(&self, user_id: UserId, frame: WsServerFrame) {
        let _ = self.broadcast_to_user_local_counted(user_id, frame);
    }

    fn publish_to_event_bus(&self, channel: String, frame: &WsServerFrame) {
        self.ensure_bus_started();
        let Some(bus) = self.event_bus.read().clone() else {
            return;
        };
        let payload = crate::bus::EventPayload::RawJson {
            event_type: "ws_server_frame".to_string(),
            data: serde_json::to_value(frame).unwrap_or_default(),
        };
        let event = crate::bus::ServerEvent::new(&channel, bus.node_id(), payload);
        if let Some(tx) = self.outbound_bus_tx.read().clone() {
            let _ = tx.try_send((channel, event));
        } else if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = bus.publish(&channel, &event).await;
            });
        }
    }

    /// Broadcast frame to all active device sockets belonging to a user (local sockets + CrossNodeEventBus),
    /// returning the number of live local sockets that accepted the frame.
    pub fn broadcast_to_user_counted(&self, user_id: UserId, frame: WsServerFrame) -> usize {
        let delivered = self.broadcast_to_user_local_counted(user_id, frame.clone());
        self.publish_to_event_bus(format!("user:{}", user_id.0), &frame);
        delivered
    }

    /// Broadcast frame to all active device sockets belonging to a user (local sockets + CrossNodeEventBus)
    pub fn broadcast_to_user(&self, user_id: UserId, frame: WsServerFrame) {
        let _ = self.broadcast_to_user_counted(user_id, frame);
    }

    /// Broadcast frame to all connected authenticated users (local sockets + CrossNodeEventBus).
    pub fn broadcast_to_all(&self, frame: WsServerFrame) {
        let targets: Vec<UserId> = self.subscribers.read().keys().copied().collect();
        for uid in targets {
            self.broadcast_to_user_local(uid, frame.clone());
        }
        self.publish_to_event_bus("system:broadcast".to_string(), &frame);
    }

    /// Broadcast frame to all subscribers of a chat (local subscribers + CrossNodeEventBus)
    pub fn broadcast_to_chat(&self, chat_id: i64, frame: WsServerFrame) {
        let targets = self.filter_and_prune_chat_subscribers(chat_id);

        for target in targets {
            self.broadcast_to_user_local(target, frame.clone());
        }

        self.publish_to_event_bus(format!("chat:{}", chat_id), &frame);
    }

    /// Broadcast frame to all connected users on this process (non-blocking, auto-pruning dead
    /// sockets via `broadcast_to_user_local`) and publish to `CrossNodeEventBus` on `system:<topic>`.
    pub fn broadcast_all(&self, system_topic: &str, frame: WsServerFrame) {
        let targets: Vec<UserId> = self.subscribers.read().keys().copied().collect();
        for target in targets {
            self.broadcast_to_user_local(target, frame.clone());
        }
        self.publish_to_event_bus(format!("system:{system_topic}"), &frame);
    }

    /// Subscribe user to chat events
    pub fn subscribe_chat(&self, chat_id: i64, user_id: UserId) {
        self.ensure_bus_started();
        self.chat_subscribers
            .write()
            .entry(chat_id)
            .or_default()
            .insert(user_id);
    }

    /// Returns a set of user IDs that are subscribed to a chat
    pub fn get_chat_subscribers(&self, chat_id: i64) -> HashSet<UserId> {
        self.chat_subscribers
            .read()
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Unsubscribe user from chat events
    pub fn unsubscribe_chat(&self, chat_id: i64, user_id: UserId) {
        let mut chats = self.chat_subscribers.write();
        if let Some(subs) = chats.get_mut(&chat_id) {
            subs.remove(&user_id);
            if subs.is_empty() {
                chats.remove(&chat_id);
            }
        }
    }

    /// Current PTS sequence number
    pub fn current_pts(&self) -> u64 {
        self.next_pts.load(Ordering::Acquire)
    }

    /// Allocate the next PTS sequence number
    pub fn next_pts(&self) -> u64 {
        self.next_pts.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn filter_and_prune_chat_subscribers(&self, chat_id: i64) -> Vec<UserId> {
        let subs: Vec<UserId> = self
            .chat_subscribers
            .read()
            .get(&chat_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        if subs.is_empty() {
            return subs;
        }
        let db_opt = self.db.read().clone();
        let Some(db) = db_opt else {
            return subs;
        };
        let mut active = Vec::with_capacity(subs.len());
        let mut stale = Vec::new();
        for uid in subs {
            match Self::is_member_in_db(&db, ChatId(chat_id), uid) {
                Ok(_) => active.push(uid),
                Err(403) | Err(404) => stale.push(uid),
                Err(_) => {}
            }
        }
        for uid in stale {
            self.unsubscribe_chat(chat_id, uid);
        }
        active
    }

    /// Collect all DB members + explicit subscribers of a chat and push frame to each.
    pub fn broadcast_to_chat_and_members(
        &self,
        chat_id: ChatId,
        ensure_user: Option<UserId>,
        frame: WsServerFrame,
    ) {
        let db_opt = self.db.read().clone();
        let mut targets = HashSet::new();
        if let Some(uid) = ensure_user {
            if db_opt
                .as_ref()
                .map_or(true, |db| Self::is_member_in_db(db, chat_id, uid).is_ok())
            {
                targets.insert(uid);
            }
        }
        if let Some(ref db) = db_opt {
            if let Ok(members) = db.get_chat_members(chat_id) {
                for uid in members {
                    if Self::is_member_in_db(db, chat_id, uid).is_ok() {
                        targets.insert(uid);
                    }
                }
            }
        }
        targets.extend(self.filter_and_prune_chat_subscribers(chat_id.0));
        for uid in targets {
            self.broadcast_to_user(uid, frame.clone());
        }
    }

    fn resolve_db(
        &self,
        pipeline: Option<&Arc<crate::messaging::pipeline::MessagePipeline>>,
    ) -> Option<Arc<crate::db::ServerDatabase>> {
        self.db
            .read()
            .clone()
            .or_else(|| pipeline.map(|p| p.db().clone()))
    }

    fn is_member_in_db(
        db: &crate::db::ServerDatabase,
        chat_id: ChatId,
        user_id: UserId,
    ) -> Result<bool, u16> {
        match db.get_chat(chat_id) {
            Ok(Some(chat)) => {
                if chat.creator_id == user_id {
                    return Ok(true);
                }
                match db.get_chat_member(chat_id, user_id) {
                    Ok(Some(m)) => {
                        if crate::db::ServerDatabase::is_inactive_member_role(&m.role) {
                            Err(403)
                        } else {
                            Ok(true)
                        }
                    }
                    Ok(None) => Err(403),
                    Err(_) => Err(500),
                }
            }
            Ok(None) => Err(404),
            Err(_) => Err(500),
        }
    }

    fn check_send_permitted_in_db(
        db: &crate::db::ServerDatabase,
        chat_id: ChatId,
        user_id: UserId,
        topic_id: Option<gpui_telegram_core::types::TopicId>,
        content: &MessageContent,
        check_slowmode_flag: bool,
    ) -> Result<(), (u16, String, Option<String>)> {
        let chat = match db.get_chat(chat_id) {
            Ok(Some(chat)) => chat,
            Ok(None) => return Err((404, "Chat not found".into(), None)),
            Err(_) => return Err((500, "Database error".into(), None)),
        };

        let member_opt = match db.get_chat_member(chat_id, user_id) {
            Ok(m) => m,
            Err(_) => return Err((500, "Database error".into(), None)),
        };

        let is_creator = chat.creator_id == user_id;
        if !is_creator {
            match member_opt {
                Some(ref m) if !crate::db::ServerDatabase::is_inactive_member_role(&m.role) => {}
                _ => return Err((403, "Not a member of this chat".into(), None)),
            }
        }
        let is_admin = is_creator
            || member_opt
                .as_ref()
                .is_some_and(|m| crate::db::ServerDatabase::is_admin_member_role(&m.role));

        if db.get_secret_chat(chat_id).ok().flatten().is_some()
            && !matches!(content, MessageContent::Encrypted(_))
        {
            return Err((
                403,
                "Secret chats only accept E2EE Encrypted messages".into(),
                Some("e2ee_plaintext_forbidden".into()),
            ));
        }

        if let Err(msg) = crate::messaging::permissions::check_channel_post_allowed(
            &chat,
            user_id,
            member_opt.as_ref(),
            is_admin,
        ) {
            return Err((403, msg.into(), None));
        }
        if let Err(msg) = crate::messaging::permissions::check_forum_topic_post_allowed(
            db, chat_id, topic_id, is_admin,
        ) {
            return Err((403, msg.into(), Some("topic_closed".into())));
        }

        let now_ms = Utc::now().timestamp_millis();
        let restrictions = crate::messaging::permissions::effective_member_restrictions(
            db,
            &chat,
            member_opt.as_ref(),
            is_admin,
            now_ms,
        );
        if let Err(msg) =
            crate::messaging::permissions::check_content_restrictions(restrictions, content)
        {
            return Err((403, msg.into(), None));
        }

        if matches!(chat.chat_type, 0 | 4) {
            if let Ok(members) = db.get_chat_members(chat_id) {
                for peer_uid in members {
                    if peer_uid != user_id {
                        if db.is_user_blocked(peer_uid, user_id).unwrap_or(false)
                            || db.is_user_blocked(user_id, peer_uid).unwrap_or(false)
                        {
                            return Err((
                                403,
                                "Cannot send messages in a blocked direct chat".into(),
                                Some("user_is_blocked".into()),
                            ));
                        }
                        if chat.chat_type == 0
                            && !db
                                .get_user(peer_uid)
                                .ok()
                                .flatten()
                                .is_some_and(|u| u.is_bot)
                        {
                            if !crate::routes::privacy::evaluate_privacy_rule(
                                db,
                                peer_uid,
                                user_id,
                                crate::routes::privacy::PrivacyCategory::Messages,
                            ) {
                                return Err((
                                    403,
                                    "Recipient's privacy settings forbid direct messages".into(),
                                    Some("privacy_restricted".into()),
                                ));
                            }
                            if matches!(
                                content,
                                MessageContent::Voice(_) | MessageContent::VideoNote(_)
                            ) && !crate::routes::privacy::evaluate_privacy_rule(
                                db,
                                peer_uid,
                                user_id,
                                crate::routes::privacy::PrivacyCategory::VoiceMessages,
                            ) {
                                return Err((
                                    403,
                                    "Recipient's privacy settings forbid voice/video messages"
                                        .into(),
                                    Some("privacy_restricted".into()),
                                ));
                            }
                        }
                    }
                }
            }
        }

        if check_slowmode_flag {
            if let Err(retry_after) =
                crate::messaging::permissions::check_slowmode(db, &chat, user_id, is_admin, now_ms)
            {
                return Err((
                    429,
                    format!("Slow mode active; wait {retry_after}s"),
                    Some(format!("slowmode_wait:{retry_after}")),
                ));
            }
        }

        Ok(())
    }

    fn is_admin_in_db(db: &crate::db::ServerDatabase, chat_id: ChatId, user_id: UserId) -> bool {
        if let Ok(Some(chat)) = db.get_chat(chat_id) {
            if chat.creator_id == user_id {
                return true;
            }
        }
        if let Ok(Some(member)) = db.get_chat_member(chat_id, user_id) {
            return crate::db::ServerDatabase::is_admin_member_role(&member.role);
        }
        false
    }

    fn can_edit_other_message_in_db(
        db: &crate::db::ServerDatabase,
        chat_id: ChatId,
        user_id: UserId,
        msg_sender_id: UserId,
    ) -> bool {
        let Ok(Some(chat)) = db.get_chat(chat_id) else {
            return false;
        };
        if chat.creator_id == user_id {
            return true;
        }
        if msg_sender_id == chat.creator_id && chat.chat_type != 3 {
            return false;
        }
        if let Ok(Some(member)) = db.get_chat_member(chat_id, user_id) {
            return crate::db::ServerDatabase::is_admin_member_role(&member.role)
                && (member.admin_rights
                    & crate::messaging::permissions::ADMIN_RIGHTS_EDIT_MESSAGES)
                    != 0;
        }
        false
    }

    pub fn broadcast_user_status(&self, user_id: UserId, is_online: bool) {
        let Some(db) = self.db.read().clone() else {
            return;
        };
        let mut peers = HashSet::new();
        if let Ok(chats) = db.list_user_chats(user_id) {
            for chat in chats {
                if let Ok(members) = db.get_chat_members(chat.chat_id) {
                    for m in members {
                        if m != user_id {
                            peers.insert(m);
                        }
                    }
                }
            }
        }
        if peers.is_empty() {
            return;
        }
        let now = Utc::now();
        let exact_status = if is_online {
            UserStatus::Online {
                expires_at: now + chrono::Duration::minutes(5),
            }
        } else {
            UserStatus::Offline {
                was_online: Some(now),
            }
        };
        let exact_frame = WsServerFrame::Update(UpdateEvent::UserStatusChanged {
            user_id,
            status: exact_status,
        });
        let hidden_frame = WsServerFrame::Update(UpdateEvent::UserStatusChanged {
            user_id,
            status: UserStatus::Recently,
        });
        for peer in peers {
            let can_see = crate::routes::privacy::evaluate_privacy_rule(
                &db,
                user_id,
                peer,
                crate::routes::privacy::PrivacyCategory::LastSeen,
            );
            self.broadcast_to_user(
                peer,
                if can_see {
                    exact_frame.clone()
                } else {
                    hidden_frame.clone()
                },
            );
        }
    }

    fn index_ws_message(
        &self,
        chat_id: ChatId,
        msg_id: i64,
        sender_id: UserId,
        date_ms: i64,
        content: &MessageContent,
    ) {
        if matches!(content, MessageContent::Encrypted(_)) {
            return;
        }
        if let Some(ref indexer) = *self.search_indexer.read() {
            let text = crate::server::extract_message_content_text(content);
            let media_type =
                crate::messaging::permissions::content_media_type(content).map(str::to_string);
            if !text.is_empty() || media_type.is_some() {
                indexer.index_message_nonblocking(crate::search::schema::SearchDocument::new(
                    msg_id.to_string(),
                    chat_id.0.to_string(),
                    sender_id.0.to_string(),
                    date_ms,
                    text,
                    media_type,
                ));
                indexer.commit_nonblocking();
            }
        }
    }

    /// Handle incoming client WebSocket frame
    pub fn handle_client_frame(
        &self,
        user_id: UserId,
        frame: WsClientFrame,
        reply_tx: &mpsc::UnboundedSender<WsServerFrame>,
    ) {
        self.handle_client_frame_with_session(user_id, None, frame, reply_tx);
    }

    /// Handle incoming client WebSocket frame with the socket's session_id context
    pub fn handle_client_frame_with_session(
        &self,
        user_id: UserId,
        session_id: Option<&str>,
        frame: WsClientFrame,
        reply_tx: &mpsc::UnboundedSender<WsServerFrame>,
    ) {
        let sender = ClientFrameSender::Unbounded(reply_tx.clone());
        self.handle_client_frame_with_sender(user_id, session_id, frame, &sender);
    }

    fn handle_client_frame_with_sender(
        &self,
        user_id: UserId,
        session_id: Option<&str>,
        frame: WsClientFrame,
        reply_tx: &ClientFrameSender,
    ) {
        match frame {
            WsClientFrame::Ping { nonce } => {
                let _ = reply_tx.send(WsServerFrame::Pong { nonce });
            }
            WsClientFrame::Sync(req) => {
                let maybe_pipeline = self.pipeline.read().clone();
                let maybe_db = self.resolve_db(maybe_pipeline.as_ref());
                if let Some(ref db) = maybe_db {
                    if let Err(code) = Self::is_member_in_db(db, req.chat_id, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: match code {
                                404 => "Chat not found",
                                500 => "Database error",
                                _ => "Not authorized for chat",
                            }
                            .into(),
                            details: None,
                        });
                        return;
                    }
                }
                if let Some(ref db) = maybe_db {
                    let diff_svc = crate::sync::diff::SyncDifferenceService::new(db.clone());
                    match diff_svc.get_difference_for_user(&req, user_id) {
                        Ok(resp) => {
                            let _ = reply_tx.send(WsServerFrame::SyncDiff(resp));
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: format!("Sync error: {e}"),
                                details: None,
                            });
                        }
                    }
                } else {
                    let current_pts = self.current_pts();
                    let resp = SyncGetDifferenceResponse::new(
                        req.chat_id,
                        Vec::new(),
                        Vec::new(),
                        current_pts,
                        false,
                    );
                    let _ = reply_tx.send(WsServerFrame::SyncDiff(resp));
                }
            }
            WsClientFrame::SendMessage(mut req) => {
                if let MessageContent::Encrypted(ref env) = req.content {
                    if env.sender_user_id != user_id.0 {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 403,
                            message:
                                "EncryptedEnvelope sender_user_id must match authenticated user"
                                    .into(),
                            details: None,
                        });
                        return;
                    }
                }
                if let MessageContent::HtmlWidget(ref w) = req.content {
                    let clean_url: String =
                        w.widget_url.chars().filter(|c| !c.is_control()).collect();
                    let lower = clean_url.trim().to_ascii_lowercase();
                    if w.widget_id.trim().is_empty()
                        || lower.is_empty()
                        || lower.starts_with("javascript:")
                        || lower.starts_with("data:")
                        || lower.starts_with("file:")
                        || lower.starts_with("vbscript:")
                    {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 400,
                            message: "HtmlWidget requires valid widget_id and safe widget_url"
                                .into(),
                            details: None,
                        });
                        return;
                    }
                }
                if let MessageContent::Dice(ref mut d) = req.content {
                    if !crate::messaging::permissions::is_supported_dice_emoji(&d.emoji) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 400,
                            message: "Unsupported dice emoji".into(),
                            details: None,
                        });
                        return;
                    }
                    d.value = crate::messaging::permissions::roll_server_dice_value(&d.emoji);
                }

                let maybe_pipeline = self.pipeline.read().clone();
                let maybe_db = self.resolve_db(maybe_pipeline.as_ref());

                if let Some(ref db) = maybe_db {
                    if let Err((code, message, details)) = Self::check_send_permitted_in_db(
                        db,
                        req.chat_id,
                        user_id,
                        req.topic_id,
                        &req.content,
                        req.scheduled_at_ms.is_none(),
                    ) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message,
                            details,
                        });
                        return;
                    }
                    if let Some(gid) = req.grouped_id {
                        if db.count_messages_in_album(req.chat_id, gid).unwrap_or(0) >= 10 {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 400,
                                message: "Albums cannot exceed 10 media items".into(),
                                details: Some("album_limit_exceeded".into()),
                            });
                            return;
                        }
                    }
                    if let Some(sched_ts) = req.scheduled_at_ms {
                        let now_ms = Utc::now().timestamp_millis();
                        if sched_ts <= now_ms || sched_ts > now_ms + 365 * 86_400_000 {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 400,
                                message: "scheduled_at_ms must be in the future (<= 365 days)"
                                    .into(),
                                details: Some("invalid_schedule_time".into()),
                            });
                            return;
                        }
                        if db
                            .count_pending_scheduled_messages(req.chat_id)
                            .unwrap_or(0)
                            >= 100
                        {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 400,
                                message: "Maximum 100 pending scheduled messages per chat reached"
                                    .into(),
                                details: Some("schedule_limit_exceeded".into()),
                            });
                            return;
                        }
                        let new_sched = crate::db::im_parity_store::NewScheduledMessage {
                            chat_id: req.chat_id,
                            sender_id: user_id,
                            topic_id: req.topic_id.map(|t| t.0),
                            content_json: serde_json::to_string(&req.content)
                                .unwrap_or_else(|_| "{}".into()),
                            entities_json: "[]".into(),
                            reply_to_msg_id: req.reply_to.map(|m| m.0),
                            reply_to_chat_id: None,
                            quote_text: None,
                            quote_entities_json: None,
                            silent: req.silent,
                            reply_markup_json: req
                                .reply_markup
                                .as_ref()
                                .and_then(|rm| serde_json::to_string(rm).ok()),
                            inline_keyboard_json: req
                                .inline_keyboard
                                .as_ref()
                                .and_then(|k| serde_json::to_string(k).ok()),
                            grouped_id: req.grouped_id,
                            media_spoiler: req.media_spoiler,
                            invert_caption: req.invert_caption,
                            ttl_seconds: req.ttl_seconds,
                            scheduled_at_ms: sched_ts,
                            send_when_online: false,
                            schedule_repeat_period: None,
                        };
                        match db.enqueue_scheduled_message(&new_sched) {
                            Ok(rec) => {
                                let _ = reply_tx.send(WsServerFrame::Ack {
                                    correlation_id: 0,
                                    client_nonce: req.client_nonce,
                                    message_id: rec.scheduled_id,
                                    pts: 0,
                                });
                            }
                            Err(e) => {
                                let _ = reply_tx.send(WsServerFrame::Error {
                                    code: 500,
                                    message: format!("Failed to schedule message: {e}"),
                                    details: None,
                                });
                            }
                        }
                        return;
                    }
                }

                if let Some(pipeline) = maybe_pipeline {
                    let msg = MessageItem {
                        id: MessageId(0),
                        chat_id: req.chat_id,
                        peer_id: PeerId::User(user_id),
                        to_peer: PeerId::Chat(req.chat_id),
                        sender_id: user_id,
                        topic_id: req.topic_id,
                        flags: MessageFlags {
                            is_out: true,
                            is_silent: req.silent,
                            ..Default::default()
                        },
                        date: Utc::now(),
                        edit_date: None,
                        content: req.content.clone(),
                        reply_to: req.reply_to.map(ReplyHeader::new),
                        forward_info: None,
                        reactions: Vec::new(),
                        client_nonce: Some(req.client_nonce),
                        inline_keyboard: req.inline_keyboard.clone(),
                        reply_markup: req.reply_markup.clone(),
                        grouped_id: req.grouped_id,
                        media_spoiler: req.media_spoiler,
                        invert_caption: req.invert_caption,
                        ttl_seconds: req.ttl_seconds,
                        expires_at_ms: None,
                        effect_id: None,
                    };

                    match pipeline.process_incoming_message_strict(msg) {
                        Ok(pts_update) => {
                            let (msg_id, date_ms) = match &pts_update.event {
                                UpdateEvent::NewMessage(item) => {
                                    (item.id.0, item.date.timestamp_millis())
                                }
                                _ => (0, pts_update.timestamp_ms),
                            };
                            if let Some(ref db) = maybe_db {
                                let kb_json = req
                                    .inline_keyboard
                                    .as_ref()
                                    .and_then(|k| serde_json::to_string(k).ok());
                                if kb_json.is_some() {
                                    let _ = db.save_message_extras(
                                        req.chat_id,
                                        MsgId(msg_id),
                                        kb_json.as_deref(),
                                        None,
                                    );
                                }
                            }
                            self.index_ws_message(
                                req.chat_id,
                                msg_id,
                                user_id,
                                date_ms,
                                &req.content,
                            );
                            let _ = reply_tx.send(WsServerFrame::Ack {
                                correlation_id: 0,
                                client_nonce: req.client_nonce,
                                message_id: msg_id,
                                pts: pts_update.pts,
                            });
                            let pts_count = pts_update.pts_count;
                            self.broadcast_to_chat_and_members(
                                req.chat_id,
                                Some(user_id),
                                WsServerFrame::PtsPush(pts_update),
                            );
                            if pts_count > 0 && !matches!(req.content, MessageContent::Encrypted(_))
                            {
                                if let Some(handler) = self.message_sent_handler.read().clone() {
                                    let preview =
                                        crate::server::extract_message_content_text(&req.content);
                                    handler(
                                        req.chat_id,
                                        user_id,
                                        MsgId(msg_id),
                                        preview,
                                        req.reply_to,
                                        req.topic_id,
                                        date_ms,
                                        req.skip_server_bot_reply,
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: format!("Failed to process message: {e}"),
                                details: None,
                            });
                        }
                    }
                } else {
                    let msg_id = MessageId(self.next_msg_id.fetch_add(1, Ordering::SeqCst));
                    let pts = self.next_pts();
                    let now = Utc::now();
                    let message = MessageItem {
                        id: msg_id,
                        chat_id: req.chat_id,
                        peer_id: PeerId::User(user_id),
                        to_peer: PeerId::Chat(req.chat_id),
                        sender_id: user_id,
                        topic_id: req.topic_id,
                        flags: MessageFlags {
                            is_out: true,
                            ..Default::default()
                        },
                        date: now,
                        edit_date: None,
                        content: req.content,
                        reply_to: req.reply_to.map(ReplyHeader::new),
                        forward_info: None,
                        reactions: Vec::new(),
                        client_nonce: Some(req.client_nonce),
                        inline_keyboard: req.inline_keyboard.clone(),
                        reply_markup: req.reply_markup.clone(),
                        grouped_id: req.grouped_id,
                        media_spoiler: req.media_spoiler,
                        invert_caption: req.invert_caption,
                        ttl_seconds: req.ttl_seconds,
                        expires_at_ms: None,
                        effect_id: None,
                    };
                    let _ = reply_tx.send(WsServerFrame::Ack {
                        correlation_id: 0,
                        client_nonce: req.client_nonce,
                        message_id: msg_id.0,
                        pts,
                    });
                    let pts_update = PtsUpdate::new(
                        req.chat_id,
                        pts,
                        1,
                        UpdateEvent::NewMessage(message),
                        now.timestamp_millis(),
                    );
                    self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update.clone()));
                    self.broadcast_to_chat(req.chat_id.0, WsServerFrame::PtsPush(pts_update));
                }
            }
            WsClientFrame::EditMessage(req) => {
                if let MessageContent::Encrypted(ref env) = req.content {
                    if env.sender_user_id != user_id.0 {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 403,
                            message:
                                "EncryptedEnvelope sender_user_id must match authenticated user"
                                    .into(),
                            details: None,
                        });
                        return;
                    }
                }
                let maybe_pipeline = self.pipeline.read().clone();
                let maybe_db = self.resolve_db(maybe_pipeline.as_ref());
                let mut prev_content_snapshot: Option<(UserId, String)> = None;
                if let Some(ref db) = maybe_db {
                    if let Err(code) = Self::is_member_in_db(db, req.chat_id, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                    match db.get_message(req.chat_id, MsgId(req.message_id.0)) {
                        Ok(Some(rec)) if rec.deleted_at_ms.is_none() => {
                            if rec.sender_id != user_id
                                && !Self::can_edit_other_message_in_db(
                                    db,
                                    req.chat_id,
                                    user_id,
                                    rec.sender_id,
                                )
                            {
                                let _ = reply_tx.send(WsServerFrame::Error { code: 403, message: "Cannot edit another user's message without edit_messages permission".into(), details: None });
                                return;
                            }
                            let existing_is_encrypted =
                                serde_json::from_str::<MessageContent>(&rec.content_json)
                                    .is_ok_and(|c| matches!(c, MessageContent::Encrypted(_)));
                            let is_secret_chat =
                                db.get_secret_chat(req.chat_id).ok().flatten().is_some();
                            if (existing_is_encrypted || is_secret_chat)
                                && !matches!(req.content, MessageContent::Encrypted(_))
                            {
                                let _ = reply_tx.send(WsServerFrame::Error {
                                    code: 403,
                                    message: "Cannot replace an E2EE encrypted message or secret chat message with plaintext content".into(),
                                    details: Some("e2ee_plaintext_forbidden".into()),
                                });
                                return;
                            }
                            prev_content_snapshot = Some((rec.sender_id, rec.content_json));
                        }
                        Ok(_) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 404,
                                message: "Message not found".into(),
                                details: None,
                            });
                            return;
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                            return;
                        }
                    }
                }
                if let Some(pipeline) = maybe_pipeline {
                    match pipeline.edit_message(
                        req.chat_id,
                        MsgId(req.message_id.0),
                        req.content.clone(),
                    ) {
                        Ok(pts_update) => {
                            self.index_ws_message(
                                req.chat_id,
                                req.message_id.0,
                                user_id,
                                pts_update.timestamp_ms,
                                &req.content,
                            );
                            self.broadcast_to_chat_and_members(
                                req.chat_id,
                                Some(user_id),
                                WsServerFrame::PtsPush(pts_update),
                            );
                            if let (Some(db), Some((orig_sender, before_raw))) =
                                (&maybe_db, prev_content_snapshot)
                            {
                                let before_v: serde_json::Value = serde_json::from_str(&before_raw)
                                    .unwrap_or(serde_json::Value::Null);
                                let after_v = serde_json::to_value(&req.content)
                                    .unwrap_or(serde_json::Value::Null);
                                crate::messaging::permissions::record_admin_log_event(
                                    db,
                                    self,
                                    req.chat_id,
                                    user_id,
                                    "message_edited",
                                    Some(orig_sender),
                                    Some(MsgId(req.message_id.0)),
                                    Some(&before_v),
                                    Some(&after_v),
                                );
                            }
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                        }
                    }
                } else {
                    let pts = self.next_pts();
                    let now = Utc::now();
                    let message = MessageItem {
                        id: req.message_id,
                        chat_id: req.chat_id,
                        peer_id: PeerId::User(user_id),
                        to_peer: PeerId::Chat(req.chat_id),
                        sender_id: user_id,
                        topic_id: None,
                        flags: MessageFlags {
                            is_out: true,
                            is_edited: true,
                            ..Default::default()
                        },
                        date: now,
                        edit_date: Some(now),
                        content: req.content,
                        reply_to: None,
                        forward_info: None,
                        reactions: Vec::new(),
                        client_nonce: None,
                        inline_keyboard: None,
                        reply_markup: None,
                        grouped_id: None,
                        media_spoiler: false,
                        invert_caption: false,
                        ttl_seconds: None,
                        expires_at_ms: None,
                        effect_id: None,
                    };
                    let pts_update = PtsUpdate::new(
                        req.chat_id,
                        pts,
                        1,
                        UpdateEvent::EditMessage(message),
                        now.timestamp_millis(),
                    );
                    self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update.clone()));
                    self.broadcast_to_chat(req.chat_id.0, WsServerFrame::PtsPush(pts_update));
                }
            }
            WsClientFrame::DeleteMessages(req) => {
                let maybe_pipeline = self.pipeline.read().clone();
                let maybe_db = self.resolve_db(maybe_pipeline.as_ref());
                let mut delete_snapshots: Vec<(UserId, MsgId, String)> = Vec::new();
                if let Some(ref db) = maybe_db {
                    if let Err(code) = Self::is_member_in_db(db, req.chat_id, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                    if !req.for_everyone {
                        let msg_ids: Vec<MsgId> =
                            req.message_ids.iter().map(|m| MsgId(m.0)).collect();
                        if let Err(e) = db.hide_messages_for_user(
                            user_id,
                            req.chat_id,
                            &msg_ids,
                            Utc::now().timestamp_millis(),
                        ) {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                            return;
                        }
                        let tombstone =
                            DeleteTombstone::new(PeerId::Chat(req.chat_id), req.message_ids, false);
                        self.broadcast_to_user(
                            user_id,
                            WsServerFrame::Update(UpdateEvent::DeleteMessages(tombstone)),
                        );
                        return;
                    }
                    let chat_opt = db.get_chat(req.chat_id).ok().flatten();
                    let is_private_chat = chat_opt
                        .as_ref()
                        .is_some_and(|c| matches!(c.chat_type, 0 | 4 | 5));
                    let is_creator = chat_opt.as_ref().is_some_and(|c| c.creator_id == user_id);
                    let can_delete_others_for_everyone = is_private_chat
                        || is_creator
                        || (Self::is_admin_in_db(db, req.chat_id, user_id)
                            && db.get_chat_member(req.chat_id, user_id).ok().flatten()
                                .is_some_and(|m| (m.admin_rights & crate::messaging::permissions::ADMIN_RIGHTS_DELETE_MESSAGES) != 0));
                    for mid in &req.message_ids {
                        if let Ok(Some(rec)) = db.get_message(req.chat_id, MsgId(mid.0)) {
                            if rec.sender_id != user_id && !can_delete_others_for_everyone {
                                let _ = reply_tx.send(WsServerFrame::Error {
                                    code: 403,
                                    message: "Cannot delete another user's message for everyone"
                                        .into(),
                                    details: None,
                                });
                                return;
                            }
                            delete_snapshots.push((rec.sender_id, MsgId(mid.0), rec.content_json));
                        }
                    }
                }
                if let Some(pipeline) = maybe_pipeline {
                    let prev_pins = maybe_db
                        .as_ref()
                        .and_then(|db| db.list_pinned_messages(req.chat_id).ok())
                        .unwrap_or_default();
                    let removed_pinned = prev_pins
                        .iter()
                        .any(|pid| req.message_ids.iter().any(|mid| mid.0 == *pid));
                    let msg_ids: Vec<MsgId> = req.message_ids.iter().map(|m| MsgId(m.0)).collect();
                    match pipeline.delete_messages(req.chat_id, msg_ids, req.for_everyone) {
                        Ok(pts_update) => {
                            if let Some(ref indexer) = *self.search_indexer.read() {
                                for mid in &req.message_ids {
                                    indexer.delete_chat_message_nonblocking(
                                        req.chat_id.0.to_string(),
                                        mid.0.to_string(),
                                    );
                                }
                                indexer.commit_nonblocking();
                            }
                            self.broadcast_to_chat_and_members(
                                req.chat_id,
                                Some(user_id),
                                WsServerFrame::PtsPush(pts_update),
                            );
                            if let Some(ref db) = maybe_db {
                                for (orig_sender, mid, before_raw) in delete_snapshots {
                                    let before_v: serde_json::Value =
                                        serde_json::from_str(&before_raw)
                                            .unwrap_or(serde_json::Value::Null);
                                    crate::messaging::permissions::record_admin_log_event(
                                        db,
                                        self,
                                        req.chat_id,
                                        user_id,
                                        "message_deleted",
                                        Some(orig_sender),
                                        Some(mid),
                                        Some(&before_v),
                                        None,
                                    );
                                }
                            }
                            if removed_pinned {
                                if let Some(ref db) = maybe_db {
                                    let pinned_ids =
                                        db.list_pinned_messages(req.chat_id).unwrap_or_default();
                                    self.broadcast_to_chat_and_members(
                                        req.chat_id,
                                        None,
                                        WsServerFrame::Update(UpdateEvent::PinnedMessagesChanged {
                                            chat_id: req.chat_id,
                                            pinned_ids: pinned_ids.into_iter().map(MsgId).collect(),
                                        }),
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                        }
                    }
                } else {
                    let pts = self.next_pts();
                    let tombstone = DeleteTombstone::new(
                        PeerId::Chat(req.chat_id),
                        req.message_ids,
                        req.for_everyone,
                    );
                    let pts_update = PtsUpdate::new(
                        req.chat_id,
                        pts,
                        1,
                        UpdateEvent::DeleteMessages(tombstone),
                        Utc::now().timestamp_millis(),
                    );
                    self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update.clone()));
                    self.broadcast_to_chat(req.chat_id.0, WsServerFrame::PtsPush(pts_update));
                }
            }
            WsClientFrame::SendReaction(req) => {
                if let Some(db) = self.db.read().clone() {
                    if let Err(code) = Self::is_member_in_db(&db, req.chat_id, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                    let action = if req.add { "add" } else { "remove" };
                    match db.toggle_reaction_atomic(
                        req.chat_id,
                        MsgId(req.message_id.0),
                        user_id,
                        &req.emoji,
                        action,
                    ) {
                        Ok((pts, _details, counts)) => {
                            let ev =
                                ReactionEvent::new(req.chat_id, req.message_id, user_id, counts);
                            let pts_update = PtsUpdate::new(
                                req.chat_id,
                                pts,
                                1,
                                UpdateEvent::ReactionUpdated(ev),
                                Utc::now().timestamp_millis(),
                            );
                            self.broadcast_to_chat_and_members(
                                req.chat_id,
                                Some(user_id),
                                WsServerFrame::PtsPush(pts_update),
                            );
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 400,
                                message: e.to_string(),
                                details: None,
                            });
                        }
                    }
                } else {
                    let pts = self.next_pts();
                    let rx_count =
                        ReactionCount::new(req.emoji, if req.add { 1 } else { 0 }, req.add);
                    let ev =
                        ReactionEvent::new(req.chat_id, req.message_id, user_id, vec![rx_count]);
                    let pts_update = PtsUpdate::new(
                        req.chat_id,
                        pts,
                        1,
                        UpdateEvent::ReactionUpdated(ev),
                        Utc::now().timestamp_millis(),
                    );
                    self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update.clone()));
                    self.broadcast_to_chat(req.chat_id.0, WsServerFrame::PtsPush(pts_update));
                }
            }
            WsClientFrame::ReadHistory(req) => {
                if let Some(db) = self.db.read().clone() {
                    if let Err(code) = Self::is_member_in_db(&db, req.chat_id, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                    match db.mark_chat_read_atomic(req.chat_id, user_id, MsgId(req.max_id.0), 0) {
                        Ok((inbox_max, _outbox_max, unread, pts, senders)) => {
                            let now_ms = Utc::now().timestamp_millis();
                            let reader_ev = ReadHistoryEvent::new(
                                req.chat_id,
                                MessageId(inbox_max.0),
                                false,
                                unread,
                            );
                            let pts_update = PtsUpdate::new(
                                req.chat_id,
                                pts,
                                1,
                                UpdateEvent::ReadHistory(reader_ev),
                                now_ms,
                            );
                            self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update));
                            let outbox_update = PtsUpdate::new(
                                req.chat_id,
                                pts,
                                0,
                                UpdateEvent::ReadHistoryOut {
                                    max_id: MessageId(inbox_max.0),
                                },
                                now_ms,
                            );
                            for sender in senders {
                                self.broadcast_to_user(
                                    sender,
                                    WsServerFrame::PtsPush(outbox_update.clone()),
                                );
                            }
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                        }
                    }
                } else {
                    let pts = self.next_pts();
                    let ev = ReadHistoryEvent::new(req.chat_id, req.max_id, false, 0);
                    let pts_update = PtsUpdate::new(
                        req.chat_id,
                        pts,
                        1,
                        UpdateEvent::ReadHistory(ev),
                        Utc::now().timestamp_millis(),
                    );
                    self.broadcast_to_user(user_id, WsServerFrame::PtsPush(pts_update.clone()));
                    self.broadcast_to_chat(req.chat_id.0, WsServerFrame::PtsPush(pts_update));
                }
            }
            WsClientFrame::SendTyping(mut event) => {
                event.user_id = user_id;
                let chat_id = event.chat_id;
                let maybe_pipeline = self.pipeline.read().clone();
                if let Some(ref db) = self.resolve_db(maybe_pipeline.as_ref()) {
                    if Self::check_send_permitted_in_db(
                        db,
                        chat_id,
                        user_id,
                        None,
                        &MessageContent::plain_text(""),
                        false,
                    )
                    .is_err()
                    {
                        return;
                    }
                }
                let frame = WsServerFrame::Update(UpdateEvent::UserTyping(event));
                self.broadcast_to_chat_and_members(chat_id, None, frame);
            }
            WsClientFrame::SubscribeChat { chat_id } => {
                if let Some(db) = self.db.read().clone() {
                    if let Err(code) = Self::is_member_in_db(&db, ChatId(chat_id), user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                }
                self.subscribe_chat(chat_id, user_id);
            }
            WsClientFrame::UnsubscribeChat { chat_id } => {
                self.unsubscribe_chat(chat_id, user_id);
            }
            WsClientFrame::VotePoll {
                chat_id,
                message_id: _,
                poll_id,
                option_ids,
            } => {
                if let Some(db) = self.db.read().clone() {
                    let Ok(poll_id_i64) = i64::try_from(poll_id) else {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 404,
                            message: "Poll not found".into(),
                            details: None,
                        });
                        return;
                    };
                    let poll_cid = match db.get_poll_for_user(poll_id_i64, user_id) {
                        Ok(Some((cid, _))) => cid,
                        Ok(None) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 404,
                                message: "Poll not found".into(),
                                details: None,
                            });
                            return;
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                            return;
                        }
                    };
                    if poll_cid != chat_id {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code: 403,
                            message: "Poll does not belong to specified chat".into(),
                            details: None,
                        });
                        return;
                    }
                    if let Err(code) = Self::is_member_in_db(&db, poll_cid, user_id) {
                        let _ = reply_tx.send(WsServerFrame::Error {
                            code,
                            message: "Not authorized for chat".into(),
                            details: None,
                        });
                        return;
                    }
                    match db.vote_poll_atomic(poll_id_i64, user_id, &option_ids) {
                        Ok((cid, mid, pts, poll)) => {
                            let ev = UpdateEvent::PollUpdated {
                                chat_id: cid,
                                message_id: MessageId(mid.0),
                                poll,
                            };
                            let pts_update =
                                PtsUpdate::new(cid, pts, 1, ev, Utc::now().timestamp_millis());
                            self.broadcast_to_chat_and_members(
                                cid,
                                Some(user_id),
                                WsServerFrame::PtsPush(pts_update),
                            );
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 400,
                                message: e.to_string(),
                                details: None,
                            });
                        }
                    }
                }
            }
            WsClientFrame::CallSignal {
                call_id,
                signal_type,
                target_user_id,
                sdp,
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                let db = self.db.read().clone();
                let sh = self.signaling_hub.read().clone();
                let resolved_peer = if let Some(ref d) = db {
                    match d.get_call(&call_id) {
                        Ok(Some(rec)) => {
                            if rec.caller_id != user_id.0 && rec.callee_id != user_id.0 {
                                let _ = reply_tx.send(WsServerFrame::Error {
                                    code: 403,
                                    message: "Not authorized for this call".into(),
                                    details: None,
                                });
                                return;
                            }
                            let expected_peer = if rec.caller_id == user_id.0 {
                                rec.callee_id
                            } else {
                                rec.caller_id
                            };
                            if let Some(tuid) = target_user_id {
                                if tuid != expected_peer {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 403,
                                        message: "Target user is not a participant of this call"
                                            .into(),
                                        details: None,
                                    });
                                    return;
                                }
                            }
                            match d.apply_call_signal(
                                &call_id,
                                user_id.0,
                                &signal_type,
                                Utc::now().timestamp_millis(),
                            ) {
                                Ok(crate::db::social_store::CallSignalOutcome::Applied(_)) => {
                                    Some(UserId(expected_peer))
                                }
                                Ok(crate::db::social_store::CallSignalOutcome::NotFound) => {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 404,
                                        message: "Call not found".into(),
                                        details: None,
                                    });
                                    return;
                                }
                                Ok(crate::db::social_store::CallSignalOutcome::Forbidden(msg)) => {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 403,
                                        message: msg.into(),
                                        details: None,
                                    });
                                    return;
                                }
                                Ok(crate::db::social_store::CallSignalOutcome::Conflict {
                                    message,
                                    ..
                                }) => {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 409,
                                        message: message.into(),
                                        details: None,
                                    });
                                    return;
                                }
                                Err(e) => {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 500,
                                        message: e.to_string(),
                                        details: None,
                                    });
                                    return;
                                }
                            }
                        }
                        Ok(None) => {
                            if signal_type == "invite" {
                                if sh.as_ref().and_then(|s| s.get_session(&call_id)).is_some() {
                                    let _ = reply_tx.send(WsServerFrame::Error {
                                        code: 409,
                                        message: "Call already exists".into(),
                                        details: None,
                                    });
                                    return;
                                }
                                match target_user_id {
                                    Some(tuid) if tuid != user_id.0 => {
                                        let peer_uid = UserId(tuid);
                                        if d.is_user_blocked(peer_uid, user_id).unwrap_or(false)
                                            || d.is_user_blocked(user_id, peer_uid).unwrap_or(false)
                                        {
                                            let _ = reply_tx.send(WsServerFrame::Error {
                                                code: 403,
                                                message:
                                                    "Cannot initiate a call with a blocked user"
                                                        .into(),
                                                details: Some("user_is_blocked".into()),
                                            });
                                            return;
                                        }
                                        if !d
                                            .get_user(peer_uid)
                                            .ok()
                                            .flatten()
                                            .is_some_and(|u| u.is_bot)
                                            && !crate::routes::privacy::evaluate_privacy_rule(
                                                d,
                                                peer_uid,
                                                user_id,
                                                crate::routes::privacy::PrivacyCategory::Calls,
                                            )
                                        {
                                            let _ = reply_tx.send(WsServerFrame::Error {
                                                code: 403,
                                                message: "Callee's privacy settings forbid incoming calls".into(),
                                                details: Some("privacy_restricted".into()),
                                            });
                                            return;
                                        }
                                        Some(peer_uid)
                                    }
                                    _ => {
                                        let _ = reply_tx.send(WsServerFrame::Error {
                                            code: 400,
                                            message: "Invalid target_user_id for call invite"
                                                .into(),
                                            details: None,
                                        });
                                        return;
                                    }
                                }
                            } else if let Some(sess) =
                                sh.as_ref().and_then(|s| s.get_session(&call_id))
                            {
                                match sess.peer_of(user_id) {
                                    Ok(peer)
                                        if target_user_id.is_none()
                                            || target_user_id == Some(peer.0) =>
                                    {
                                        Some(peer)
                                    }
                                    _ => {
                                        let _ = reply_tx.send(WsServerFrame::Error {
                                            code: 403,
                                            message: "Not authorized for this call".into(),
                                            details: None,
                                        });
                                        return;
                                    }
                                }
                            } else {
                                let _ = reply_tx.send(WsServerFrame::Error {
                                    code: 404,
                                    message: "Call not found".into(),
                                    details: None,
                                });
                                return;
                            }
                        }
                        Err(e) => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 500,
                                message: e.to_string(),
                                details: None,
                            });
                            return;
                        }
                    }
                } else if signal_type == "invite" {
                    target_user_id.filter(|&tuid| tuid != user_id.0).map(UserId)
                } else if let Some(sess) = sh.as_ref().and_then(|s| s.get_session(&call_id)) {
                    match sess.peer_of(user_id) {
                        Ok(peer) if target_user_id.is_none() || target_user_id == Some(peer.0) => {
                            Some(peer)
                        }
                        _ => {
                            let _ = reply_tx.send(WsServerFrame::Error {
                                code: 403,
                                message: "Not authorized for this call".into(),
                                details: None,
                            });
                            return;
                        }
                    }
                } else {
                    None
                };
                let sig_req = CallSignalRequest {
                    call_id: call_id.clone(),
                    signal_type: signal_type.clone(),
                    sdp: sdp.clone(),
                    candidate: candidate.clone(),
                    sdp_mid: sdp_mid.clone(),
                    sdp_mline_index,
                    reason: None,
                };
                if let Some(sh_arc) = sh {
                    let sig_frame = match signal_type.as_str() {
                        "invite" => resolved_peer.map(|to_user| SignalingFrame::Invite {
                            call_id: call_id.clone(),
                            from_user: user_id,
                            to_user,
                            is_video: false,
                        }),
                        "ringing" => Some(SignalingFrame::Ringing {
                            call_id: call_id.clone(),
                        }),
                        "accept" => Some(SignalingFrame::Accept {
                            call_id: call_id.clone(),
                        }),
                        "offer" => sdp.map(|s| SignalingFrame::Offer {
                            call_id: call_id.clone(),
                            sdp: s,
                        }),
                        "answer" => sdp.map(|s| SignalingFrame::Answer {
                            call_id: call_id.clone(),
                            sdp: s,
                        }),
                        "ice_candidate" => candidate.map(|c| SignalingFrame::IceCandidate {
                            call_id: call_id.clone(),
                            candidate: c,
                            sdp_mid,
                            sdp_mline_index: sdp_mline_index.map(|v| v as u16),
                        }),
                        "hangup" => Some(SignalingFrame::Hangup {
                            call_id: call_id.clone(),
                            reason: "user_hangup".into(),
                        }),
                        _ => None,
                    };
                    if let Some(frame) = sig_frame {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.spawn(async move {
                                let _ = sh_arc.dispatch_frame(user_id, frame).await;
                            });
                        }
                    }
                }
                if let Some(peer) = resolved_peer {
                    let frame = WsServerFrame::Update(UpdateEvent::CallUpdated {
                        call_id,
                        state: signal_type,
                        signal: Some(sig_req),
                    });
                    self.broadcast_to_user(peer, frame);
                }
            }
            WsClientFrame::AckUpdates { chat_id: _, pts } => {
                let _ = reply_tx.send(WsServerFrame::Ack {
                    correlation_id: 0,
                    client_nonce: 0,
                    message_id: 0,
                    pts,
                });
            }
            WsClientFrame::MiniAppWebMcpResult(resp) => {
                self.mark_sender_webmcp_capable(user_id, reply_tx);
                if let Some(broker) = self.webmcp_broker.read().clone() {
                    broker.resolve_rpc_response(user_id, resp);
                }
            }
            WsClientFrame::MiniAppTakeoverState(evt) => {
                self.mark_sender_webmcp_capable(user_id, reply_tx);
                if let Some(broker) = self.webmcp_broker.read().clone() {
                    broker.handle_takeover_event(user_id, evt);
                }
            }
            WsClientFrame::MiniAppCapabilitiesSync(payload) => {
                self.mark_sender_webmcp_capable(user_id, reply_tx);
                if let Some(db) = self.db.read().clone() {
                    if let Err(err) = crate::miniapp_famap::apply_capabilities_sync(
                        &db,
                        user_id.0 as i64,
                        &payload,
                    ) {
                        warn!(
                            user_id = user_id.0,
                            bot = %payload.bot_username,
                            short = %payload.short_name,
                            error = %err,
                            "Rejected MiniAppCapabilitiesSync frame"
                        );
                    }
                }
            }
            WsClientFrame::CodingHostEvent(ev) => {
                if let Some(broker) = self.coding_agent_broker.read().clone() {
                    broker.handle_host_event(user_id, session_id, ev);
                }
            }
        }
    }
}

/// Upgraded WebSocket connection handler with 30s ping / 60s inactivity timeout
pub async fn handle_ws_socket(
    socket: axum::extract::ws::WebSocket,
    user_id: UserId,
    hub: Arc<GatewayHub>,
    heartbeat_interval_secs: u64,
    inactivity_timeout_secs: u64,
) {
    handle_ws_socket_with_session(
        socket,
        user_id,
        None,
        hub,
        heartbeat_interval_secs,
        inactivity_timeout_secs,
    )
    .await
}

/// Upgraded WebSocket connection handler bound to a specific session_id
pub async fn handle_ws_socket_with_session(
    socket: axum::extract::ws::WebSocket,
    user_id: UserId,
    session_id: Option<String>,
    hub: Arc<GatewayHub>,
    heartbeat_interval_secs: u64,
    inactivity_timeout_secs: u64,
) {
    let hub_weak = Arc::downgrade(&hub);
    drop(hub);
    handle_ws_socket_with_session_weak(
        socket,
        user_id,
        session_id,
        hub_weak,
        heartbeat_interval_secs,
        inactivity_timeout_secs,
    )
    .await
}

struct WsTaskCleanup {
    hub_weak: std::sync::Weak<GatewayHub>,
    conn_id: u64,
    forward_abort: tokio::task::AbortHandle,
    sig_abort: Option<tokio::task::AbortHandle>,
}

impl Drop for WsTaskCleanup {
    fn drop(&mut self) {
        self.forward_abort.abort();
        if let Some(ref sig) = self.sig_abort {
            sig.abort();
        }
        if let Some(hub) = self.hub_weak.upgrade() {
            hub.unregister_ws_tasks(self.conn_id);
        }
    }
}

/// Upgraded WebSocket connection handler using a `Weak<GatewayHub>` so idle WebSocket tasks
/// never pin `GatewayHub` or `TantivyIndexer` across server shutdown, exiting immediately on
/// `GatewayHub::shutdown()` or hub drop.
pub async fn handle_ws_socket_with_session_weak(
    socket: axum::extract::ws::WebSocket,
    user_id: UserId,
    session_id: Option<String>,
    hub_weak: std::sync::Weak<GatewayHub>,
    heartbeat_interval_secs: u64,
    inactivity_timeout_secs: u64,
) {
    handle_ws_socket_with_session_and_device_weak(
        socket,
        user_id,
        session_id,
        None,
        hub_weak,
        heartbeat_interval_secs,
        inactivity_timeout_secs,
    )
    .await;
}

/// Upgraded WebSocket connection handler that additionally binds a `(UserId, device_id)`
/// signaling endpoint into `SignalingHub` for same-account multi-device & remote-assist WebRTC.
pub async fn handle_ws_socket_with_session_and_device_weak(
    socket: axum::extract::ws::WebSocket,
    user_id: UserId,
    session_id: Option<String>,
    device_id: Option<String>,
    hub_weak: std::sync::Weak<GatewayHub>,
    heartbeat_interval_secs: u64,
    inactivity_timeout_secs: u64,
) {
    use axum::extract::ws::Message;
    use futures::{SinkExt, StreamExt};
    use std::time::Duration;

    let Some(hub) = hub_weak.upgrade() else {
        return;
    };
    if hub.is_shutdown() {
        return;
    }
    let mut shutdown_rx = hub.subscribe_shutdown();
    if *shutdown_rx.borrow_and_update() {
        return;
    }

    let normalized_device_id = device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let (mut ws_sender, mut ws_receiver) = socket.split();
    let (tx_raw, mut rx) = mpsc::channel::<WsServerFrame>(WS_CLIENT_OUTBOUND_QUEUE_CAP);
    let tx = ClientFrameSender::Bounded(tx_raw.clone());
    let (close_tx, mut close_rx) = tokio::sync::oneshot::channel::<()>();
    let (evict_tx_raw, mut evict_rx) = tokio::sync::watch::channel(false);
    let evict_tx = Arc::new(evict_tx_raw);
    let mut forward_evict_rx = evict_tx.subscribe();
    let ping_notify = Arc::new(tokio::sync::Notify::new());
    let forward_ping_notify = Arc::clone(&ping_notify);

    hub.register_bounded_session_with_evict(
        user_id,
        session_id.clone(),
        normalized_device_id.clone(),
        tx_raw.clone(),
        evict_tx,
    );
    hub.broadcast_user_status(user_id, true);
    hub.notify_user_online(user_id);
    let mut registered_sig_device: Option<(String, u64)> = None;
    let sig_task = if let Some(sh) = hub.signaling_hub() {
        let (sig_tx, mut sig_rx) = mpsc::channel::<SignalingFrame>(64);
        sh.register_client(user_id, sig_tx.clone());
        if let Some(ref dev) = normalized_device_id {
            let conn_gen = sh.register_device_client_gen(user_id, dev.clone(), sig_tx);
            registered_sig_device = Some((dev.clone(), conn_gen));
        }
        let tx_sig = tx.clone();
        let mut sig_shutdown_rx = hub.subscribe_shutdown();
        Some(tokio::spawn(async move {
            loop {
                if *sig_shutdown_rx.borrow_and_update() {
                    break;
                }
                tokio::select! {
                    _ = sig_shutdown_rx.changed() => { break; }
                    maybe_sf = sig_rx.recv() => {
                        let Some(sf) = maybe_sf else { break; };
                        let (call_id, state, signal) = match &sf {
                            SignalingFrame::Invite { call_id, .. } => (call_id.clone(), "ringing".into(), None),
                            SignalingFrame::Ringing { call_id } => (call_id.clone(), "ringing".into(), None),
                            SignalingFrame::Accept { call_id } => (call_id.clone(), "connected".into(), None),
                            SignalingFrame::Offer { call_id, sdp } => (
                                call_id.clone(),
                                "offer".into(),
                                Some(CallSignalRequest {
                                    call_id: call_id.clone(), signal_type: "offer".into(),
                                    sdp: Some(sdp.clone()), candidate: None, sdp_mid: None, sdp_mline_index: None, reason: None,
                                }),
                            ),
                            SignalingFrame::Answer { call_id, sdp } => (
                                call_id.clone(),
                                "answer".into(),
                                Some(CallSignalRequest {
                                    call_id: call_id.clone(), signal_type: "answer".into(),
                                    sdp: Some(sdp.clone()), candidate: None, sdp_mid: None, sdp_mline_index: None, reason: None,
                                }),
                            ),
                            SignalingFrame::IceCandidate { call_id, candidate, sdp_mid, sdp_mline_index } => (
                                call_id.clone(),
                                "ice_candidate".into(),
                                Some(CallSignalRequest {
                                    call_id: call_id.clone(), signal_type: "ice_candidate".into(),
                                    sdp: None, candidate: Some(candidate.clone()), sdp_mid: sdp_mid.clone(),
                                    sdp_mline_index: sdp_mline_index.map(|v| v as u32), reason: None,
                                }),
                            ),
                            SignalingFrame::Hangup { call_id, reason } => (
                                call_id.clone(),
                                "ended".into(),
                                Some(CallSignalRequest {
                                    call_id: call_id.clone(), signal_type: "hangup".into(),
                                    sdp: None, candidate: None, sdp_mid: None, sdp_mline_index: None, reason: Some(reason.clone()),
                                }),
                            ),
                        };
                        if tx_sig.send(WsServerFrame::Update(UpdateEvent::CallUpdated { call_id, state, signal })).is_err() {
                            break;
                        }
                    }
                }
            }
        }))
    } else {
        None
    };

    // Task forwarding outgoing frames and periodic RFC 6455 Ping frames to the WebSocket client
    let mut forward_shutdown_rx = hub.subscribe_shutdown();
    let forward_task = tokio::spawn(async move {
        let mut close_tx = Some(close_tx);
        loop {
            if *forward_shutdown_rx.borrow_and_update() || *forward_evict_rx.borrow_and_update() {
                let _ = tokio::time::timeout(
                    Duration::from_millis(150),
                    ws_sender.send(Message::Close(None)),
                )
                .await;
                let _ = tokio::time::timeout(Duration::from_millis(50), ws_sender.close()).await;
                if let Some(tx_done) = close_tx.take() {
                    let _ = tx_done.send(());
                }
                break;
            }
            tokio::select! {
                _ = forward_shutdown_rx.changed() => {
                    let _ = tokio::time::timeout(Duration::from_millis(150), ws_sender.send(Message::Close(None)),)
                    .await;
                    let _ = tokio::time::timeout(Duration::from_millis(50), ws_sender.close(),).await;
                    if let Some(tx_done) = close_tx.take() { let _ = tx_done.send(()); }
                    break;
                }
                _ = forward_evict_rx.changed() => {
                    if *forward_evict_rx.borrow_and_update() {
                        let _ = tokio::time::timeout(Duration::from_millis(150), ws_sender.send(Message::Close(None)))
                            .await;
                        let _ = tokio::time::timeout(Duration::from_millis(50), ws_sender.close()).await;
                        if let Some(tx_done) = close_tx.take() { let _ = tx_done.send(()); }
                        break;
                    }
                }
                _ = forward_ping_notify.notified() => {
                    let ping_res = tokio::time::timeout(
                        Duration::from_secs(10),
                        ws_sender.send(Message::Ping(Default::default())),
                    )
                    .await;
                    if !matches!(ping_res, Ok(Ok(()))) {
                        break;
                    }
                }
                maybe_frame = rx.recv() => {
                    let Some(frame) = maybe_frame else { break; };
                    let is_revoked_close = matches!(&frame, WsServerFrame::Error { code: 401, .. });
                    match serde_json::to_string(&frame) {
                        Ok(json) => {
                            if ws_sender.send(Message::Text(json.into())).await.is_err() { break; }
                            if is_revoked_close {
                                let _ = ws_sender.send(Message::Close(None)).await;
                                if let Some(tx_done) = close_tx.take() { let _ = tx_done.send(()); }
                                break;
                            }
                        }
                        Err(e) => { error!("Failed to serialize WsServerFrame: {e}"); }
                    }
                }
            }
        }
    });

    let mut tracked_handles = vec![forward_task.abort_handle()];
    let sig_abort = sig_task.as_ref().map(|t| t.abort_handle());
    if let Some(ref sa) = sig_abort {
        tracked_handles.push(sa.clone());
    }
    let conn_id = hub.register_ws_tasks(tracked_handles);
    let cleanup_guard = WsTaskCleanup {
        hub_weak: hub_weak.clone(),
        conn_id,
        forward_abort: forward_task.abort_handle(),
        sig_abort,
    };

    // Drop strong Arc<GatewayHub> before entering the idle select loop.
    drop(hub);

    let tx_clone = tx.clone();
    let mut last_activity = tokio::time::Instant::now();
    let inactivity_limit = Duration::from_secs(inactivity_timeout_secs);
    let ping_interval = Duration::from_secs(heartbeat_interval_secs.max(1));
    let mut heartbeat_timer =
        tokio::time::interval_at(tokio::time::Instant::now() + ping_interval, ping_interval);
    heartbeat_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow_and_update() || *evict_rx.borrow_and_update() {
            let _ = tokio::time::timeout(Duration::from_millis(200), &mut close_rx).await;
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                let _ = tokio::time::timeout(Duration::from_millis(200), &mut close_rx).await;
                break;
            }
            _ = evict_rx.changed() => {
                if *evict_rx.borrow_and_update() {
                    warn!(
                        user_id = user_id.0,
                        "WebSocket client evicted due to full outbound queue; closing socket to trigger reconnect"
                    );
                    let _ = tokio::time::timeout(Duration::from_millis(200), &mut close_rx).await;
                    break;
                }
            }
            _ = &mut close_rx => { break; }
            _ = heartbeat_timer.tick() => {
                if last_activity.elapsed() >= inactivity_limit {
                    warn!("WebSocket client {} timed out after {}s inactivity", user_id, inactivity_timeout_secs);
                    break;
                }
                ping_notify.notify_one();
            }
            msg = ws_receiver.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = tokio::time::Instant::now();
                        match serde_json::from_str::<WsClientFrame>(&text) {
                            Ok(client_frame) => {
                                let Some(hub) = hub_weak.upgrade() else { break; };
                                if hub.is_shutdown() { break; }
                                hub.handle_client_frame_with_sender(
                                    user_id,
                                    session_id.as_deref(),
                                    client_frame,
                                    &tx_clone,
                                );
                            }
                            Err(e) => {
                                warn!(
                                    user_id = user_id.0,
                                    error = %e,
                                    payload_len = text.len(),
                                    "Malformed WebSocket client frame"
                                );
                                let _ = tx_clone.send(WsServerFrame::Error {
                                    code: 400,
                                    message: format!("Malformed client frame: {e}"),
                                    details: None,
                                });
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_payload))) => { last_activity = tokio::time::Instant::now(); }
                    Some(Ok(Message::Pong(_))) => { last_activity = tokio::time::Instant::now(); }
                    Some(Ok(Message::Binary(bytes))) => {
                        debug!(
                            user_id = user_id.0,
                            bytes = bytes.len(),
                            "Ignoring unsupported binary WebSocket frame"
                        );
                    }
                    Some(Ok(Message::Close(_))) | None => { break; }
                    Some(Err(e)) => { debug!("WebSocket error for {}: {e}", user_id); break; }
                }
            }
        }
    }

    drop(cleanup_guard);
    if !*shutdown_rx.borrow() {
        if let Some(hub) = hub_weak.upgrade() {
            hub.unregister_bounded_sender(user_id, &tx_raw);
            if let Some((ref dev, conn_gen)) = registered_sig_device {
                if let Some(sh) = hub.signaling_hub() {
                    sh.unregister_device_client(user_id, dev, Some(conn_gen));
                }
            }
            if let Some(ref sid) = session_id {
                if !hub.has_user_session(user_id, sid) {
                    if let Some(broker) = hub.coding_agent_broker.read().clone() {
                        broker.mark_session_disconnected(user_id, sid);
                    }
                }
            }
            if !hub.is_shutdown() && hub.user_connection_count(user_id) == 0 {
                if let Some(ref db) = *hub.db.read() {
                    let _ = db.update_user_last_seen(user_id, Utc::now().timestamp_millis());
                }
                hub.broadcast_user_status(user_id, false);
                if let Some(sh) = hub.signaling_hub() {
                    sh.unregister_client(user_id);
                }
            }
        }
    }
}

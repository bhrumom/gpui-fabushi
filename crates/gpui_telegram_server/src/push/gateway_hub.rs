use super::{PushDeliveryReceipt, PushError, PushNotification, PushPlatform};
use crate::db::ServerDatabase;
use async_trait::async_trait;
use gpui_telegram_core::types::UserId;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

#[async_trait]
pub trait PushDispatcher: Send + Sync {
    fn platform(&self) -> PushPlatform;
    async fn dispatch(
        &self,
        token: &str,
        notification: &PushNotification,
    ) -> Result<PushDeliveryReceipt, PushError>;
}

#[derive(Clone)]
pub struct PushGatewayHub {
    dispatchers: Arc<RwLock<HashMap<PushPlatform, Arc<dyn PushDispatcher>>>>,
    db: Arc<ServerDatabase>,
}

impl PushGatewayHub {
    pub fn new(db: Arc<ServerDatabase>) -> Self {
        Self {
            dispatchers: Arc::new(RwLock::new(HashMap::new())),
            db,
        }
    }

    pub fn register_dispatcher(&self, dispatcher: Arc<dyn PushDispatcher>) {
        self.dispatchers
            .write()
            .insert(dispatcher.platform(), dispatcher);
    }
}

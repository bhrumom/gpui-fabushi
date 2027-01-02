use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::extensions::auth::extension::HostAuthExtension;
use crate::extensions::extension_ids_generated::HostExtensionId;

use super::cloud_agents_service::{
    CloudConversationTraceConverter, SandCloudAgentManager,
};


struct CloudAgentsExtensionInner {
    service: Arc<SandCloudAgentManager>,
    stopped: AtomicBool,
}

impl CloudAgentsExtensionInner {
    fn stop(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.service.dispose();
        }
    }
}

impl Drop for CloudAgentsExtensionInner {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct CloudAgentsExtension {
    inner: Arc<CloudAgentsExtensionInner>,
}

impl CloudAgentsExtension {
    pub fn new(service: Arc<SandCloudAgentManager>) -> Self {
        Self {
            inner: Arc::new(CloudAgentsExtensionInner {
                service,
                stopped: AtomicBool::new(false),
            }),
        }
    }

    pub fn service(&self) -> Arc<SandCloudAgentManager> {
        Arc::clone(&self.inner.service)
    }

    pub fn stop(&self) {
        self.inner.stop();
    }
}


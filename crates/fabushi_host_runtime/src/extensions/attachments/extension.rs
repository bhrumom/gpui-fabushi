use std::sync::Arc;

use serde_json::Value;

use crate::extensions::auth::extension::HostAuthExtension;
use crate::extensions::extension_ids_generated::HostExtensionId;
use crate::extensions::forever_box::ForeverBoxService;

use super::attachments_service::{
    AttachmentDiagnosticReporter, AttachmentsBox, AttachmentsService,
};
use super::generate_image_service::GenerateImageAuth;
use super::media_store::{MediaStoreLifecycleReporter, MediaStoreLifecycleWorker};


pub struct HostAttachmentsExtension {
    service: Arc<AttachmentsService>,
    lifecycle_worker: Option<MediaStoreLifecycleWorker>,
}

impl HostAttachmentsExtension {
    pub fn new(service: Arc<AttachmentsService>) -> Self {
        Self {
            service,
            lifecycle_worker: None,
        }
    }

    pub fn start_lifecycle_worker(
        &mut self,
        report: Option<AttachmentDiagnosticReporter>,
    ) -> Result<(), String> {
        let reporter: Option<MediaStoreLifecycleReporter> = report.map(|report| {
            Arc::new(move |operation: &str, error: &str| {
                report(serde_json::json!({
                    "extension": "attachments",
                    "kind": "media_store_lifecycle_failed",
                    "operation": operation,
                    "error": error,
                }));
            }) as MediaStoreLifecycleReporter
        });
        self.lifecycle_worker = Some(MediaStoreLifecycleWorker::start(reporter)?);
        Ok(())
    }


    pub fn service(&self) -> Arc<AttachmentsService> {
        Arc::clone(&self.service)
    }

    pub fn dispatch_gateway(
        &self,
        method: &str,
        args: &Value,
    ) -> Option<Result<Value, String>> {
        self.service.dispatch_gateway(method, args)
    }
}


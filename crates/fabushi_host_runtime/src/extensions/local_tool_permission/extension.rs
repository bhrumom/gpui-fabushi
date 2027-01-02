use std::sync::{Arc, Mutex};

use crate::extensions::extension_ids_generated::HostExtensionId;
use crate::extensions::settings::settings_service::SettingsService;
use crate::extensions::transcript::widget_responses::WidgetResponses;

use super::local_tool_permission_controller::{
    SandLocalToolAskRequest, SandLocalToolControllerSubscription, SandLocalToolDecision,
    SandLocalToolPermissionController, SandLocalToolRequest, SandLocalToolScope,
};
use super::local_tool_permission_resolution::{
    LocalToolPermissionResolutionArgs, SandLocalToolPermissionResolutionError,
    resolve_local_tool_permission_ask,
};



#[derive(Clone)]
struct TranscriptBinding {
    widget_responses: Arc<WidgetResponses>,
    boot_sweep_started_at_ms: u64,
    on_stranded_retirement: Option<Arc<dyn Fn() + Send + Sync>>,
    log: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

#[derive(Clone)]
pub struct HostLocalToolPermissionExtension {
    controller: Arc<SandLocalToolPermissionController>,
    transcript: Arc<Mutex<Option<TranscriptBinding>>>,
}

impl HostLocalToolPermissionExtension {
    pub fn controller(&self) -> Arc<SandLocalToolPermissionController> {
        Arc::clone(&self.controller)
    }

    pub fn blocked_reason(&self) -> Option<String> {
        self.controller.blocked_reason()
    }

    pub fn requires_approval(&self) -> bool {
        self.controller.requires_approval()
    }

    pub fn authorize(
        &self,
        scope: Option<&SandLocalToolScope>,
        request: &SandLocalToolRequest,
    ) -> SandLocalToolDecision {
        self.controller.authorize(scope, request)
    }

    pub fn bind_ask_surfaces(
        &self,
        provider: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) {
        self.controller.bind_ask_surfaces(provider);
    }

    pub fn bind_live_computer_check(
        &self,
        provider: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) {
        self.controller.bind_live_computer_check(provider);
    }

    pub fn bind_event_sink(
        &self,
        sink: Option<Arc<dyn Fn(SandLocalToolAskRequest) + Send + Sync>>,
    ) {
        self.controller.bind_event_sink(sink);
    }

    pub fn bind_approval_retired_sink(
        &self,
        sink: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    ) {
        self.controller.bind_approval_retired_sink(sink);
    }

    pub fn subscribe(
        &self,
        listener: Arc<
            dyn Fn(super::local_tool_permission_controller::SandLocalToolControllerEvent)
                + Send
                + Sync,
        >,
    ) -> SandLocalToolControllerSubscription {
        self.controller.subscribe(listener)
    }




    pub fn note_permission_changed(&self) {
        self.controller.note_permission_changed();
    }

    pub fn forget_agent(&self, agent_id: &str) {
        self.controller.forget_agent(agent_id);
    }

}


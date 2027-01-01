use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::agent_state::SandAgentState;
use super::memory_service::{MemoryService, MemorySynthesisBridge};
use super::memory_synthesis_service::MemorySynthesisService;


struct HostMemoryExtensionState {
    service: Arc<MemoryService>,
    agents_root_dir: PathBuf,
    synthesis: Mutex<Option<Arc<MemorySynthesisService>>>,
}

impl Drop for HostMemoryExtensionState {
    fn drop(&mut self) {
        self.service.dispose();
        if let Ok(slot) = self.synthesis.get_mut() {
            if let Some(synthesis) = slot.take() {
                synthesis.dispose();
            }
        }
    }
}

#[derive(Clone)]
pub struct HostMemoryExtension {
    state: Arc<HostMemoryExtensionState>,
}

impl HostMemoryExtension {
    pub fn service(&self) -> Arc<MemoryService> {
        Arc::clone(&self.state.service)
    }

    pub fn agents_root_dir(&self) -> &Path {
        &self.state.agents_root_dir
    }




}

pub fn start_memory_extension(
    agents_root_dir: impl Into<PathBuf>,
) -> HostMemoryExtension {
    let agents_root_dir = agents_root_dir.into();
    HostMemoryExtension {
        state: Arc::new(HostMemoryExtensionState {
            service: Arc::new(MemoryService::new(agents_root_dir.clone())),
            agents_root_dir,
            synthesis: Mutex::new(None),
        }),
    }
}

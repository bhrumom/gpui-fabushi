use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpgradeQuiesceSummary {
    pub quiescing: bool,
    pub running_turns: usize,
}

#[derive(Debug, Default)]
pub struct UpgradeRecreateResume {
    quiescing_for_upgrade: AtomicBool,
}

impl UpgradeRecreateResume {
    pub fn quiesce_for_upgrade(&self, running_turns: usize) -> UpgradeQuiesceSummary {
        self.quiescing_for_upgrade.store(true, Ordering::Release);
        UpgradeQuiesceSummary {
            quiescing: true,
            running_turns,
        }
    }

    pub fn is_quiescing_for_upgrade(&self) -> bool {
        self.quiescing_for_upgrade.load(Ordering::Acquire)
    }

    pub fn resume_after_recreate(&self) {
        self.quiescing_for_upgrade.store(false, Ordering::Release);
    }
}


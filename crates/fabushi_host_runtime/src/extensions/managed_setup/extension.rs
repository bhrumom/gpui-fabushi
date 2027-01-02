use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::Value;

use crate::extensions::auth::credential_renewer::RenewalOutcome;
use crate::extensions::auth::extension::HostAuthExtension;

use super::cursor_skills_marketplace::SkillCatalogEntry;
use super::production::ProductionManagedSetup;
use super::team_rules::ProductionTeamRulesResolver;

pub struct ManagedSetupExtension {
    auth: Arc<HostAuthExtension>,
    production: Arc<ProductionManagedSetup>,
    team_rules: Arc<ProductionTeamRulesResolver>,
    renewal_subscription: Option<u64>,
}

impl ManagedSetupExtension {



    pub fn team_rules(&self) -> &Arc<ProductionTeamRulesResolver> {
        &self.team_rules
    }

    pub fn managed_skills(&self) -> &Arc<super::managed_skills_service::SandManagedSkillsService> {
        self.production.managed_skills()
    }
}

impl Drop for ManagedSetupExtension {
    fn drop(&mut self) {
        if let Some(subscription) = self.renewal_subscription.take() {
            self.auth.service().unsubscribe_from_renewal(subscription);
        }
        self.production.managed_skills().dispose();
    }
}


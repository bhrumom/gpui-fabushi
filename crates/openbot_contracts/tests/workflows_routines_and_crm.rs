//! Lean CI smoke tests for `openbot_contracts` workflows, routines, and CRM contracts.

use openbot_contracts::crm::CRM_LIMITS;
use openbot_contracts::workflows::{WORKFLOW_NODE_REGISTRY, WorkflowGraph};

#[test]
fn workflows_routines_and_crm_smoke() {
    assert!(!WORKFLOW_NODE_REGISTRY.is_empty());
    assert!(WorkflowGraph::default().nodes.is_empty());
    assert!(CRM_LIMITS.page > 0);
}

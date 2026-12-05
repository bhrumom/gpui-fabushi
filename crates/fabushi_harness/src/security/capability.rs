//! Monotonically attenuating capability tokens for subagent delegation.
//!
//! Guarantees that a child subagent can NEVER escalate beyond its parent:
//! - `child_toolsets = parent_toolsets ∩ requested_toolsets`
//! - `child_max_depth = min(parent_max_depth, requested).saturating_sub(1)`
//! - `caller_is_admin`, `allowed_chat_ids`, and `workspace_root` are strictly inherited/narrowed
//! - Cancellation propagates downward via a linked child `CancellationToken`.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Errors raised during subagent capability derivation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CapabilityError {
    #[error("parent capability token has already been cancelled")]
    ParentCancelled,
    #[error("maximum delegation depth reached (remaining depth = 0)")]
    DepthExhausted,
    #[error("requested workspace root `{requested}` escapes parent workspace `{parent}`")]
    WorkspaceEscalation { parent: PathBuf, requested: PathBuf },
}

/// Requested constraints for a child subagent capability token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentCapabilityRequest {
    /// Toolsets requested by the model or orchestrator; intersected with parent toolsets.
    pub requested_toolsets: Option<BTreeSet<String>>,
    /// Requested remaining depth; clamped to parent depth then decremented by 1.
    pub requested_max_depth: Option<u8>,
    /// Optional attempt to narrow admin privilege; can never elevate `false -> true`.
    pub requested_caller_is_admin: Option<bool>,
    /// Optional narrowed set of allowed chat IDs; intersected with parent's allowed set.
    pub requested_chat_ids: Option<BTreeSet<i64>>,
    /// Optional sub-directory within the parent's `workspace_root`.
    pub requested_workspace_root: Option<PathBuf>,
}

/// Unforgeable host-managed capability token carried by an agent or subagent.
#[derive(Debug, Clone)]
pub struct CapabilityToken {
    token_id: String,
    parent_token_id: Option<String>,
    toolsets: BTreeSet<String>,
    max_depth: u8,
    caller_is_admin: bool,
    allowed_chat_ids: Option<BTreeSet<i64>>,
    workspace_root: PathBuf,
    cancel_token: CancellationToken,
}

impl CapabilityToken {
    /// Creates a root capability token owned by the host runtime.
    pub fn new_root(
        toolsets: impl IntoIterator<Item = impl Into<String>>,
        max_depth: u8,
        caller_is_admin: bool,
        allowed_chat_ids: Option<BTreeSet<i64>>,
        workspace_root: impl Into<PathBuf>,
    ) -> Self {
        let normalized_root = normalize_lexical_path(&workspace_root.into());
        Self {
            token_id: format!("cap_{}", Uuid::new_v4().simple()),
            parent_token_id: None,
            toolsets: toolsets
                .into_iter()
                .map(|s| s.into().trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            max_depth,
            caller_is_admin,
            allowed_chat_ids,
            workspace_root: normalized_root,
            cancel_token: CancellationToken::new(),
        }
    }

    pub fn token_id(&self) -> &str {
        &self.token_id
    }

    pub fn parent_token_id(&self) -> Option<&str> {
        self.parent_token_id.as_deref()
    }

    pub fn toolsets(&self) -> &BTreeSet<String> {
        &self.toolsets
    }

    pub fn max_depth(&self) -> u8 {
        self.max_depth
    }

    pub fn caller_is_admin(&self) -> bool {
        self.caller_is_admin
    }

    pub fn allowed_chat_ids(&self) -> Option<&BTreeSet<i64>> {
        self.allowed_chat_ids.as_ref()
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel_token
    }

    /// Cancels this token and transitively cancels every derived descendant token.
    pub fn cancel(&self) {
        self.cancel_token.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    pub fn is_toolset_allowed(&self, toolset: &str) -> bool {
        let normalized = toolset.trim().to_ascii_lowercase();
        self.toolsets.contains(&normalized)
    }

    pub fn is_chat_allowed(&self, chat_id: i64) -> bool {
        match &self.allowed_chat_ids {
            Some(allowed) => allowed.contains(&chat_id),
            None => true,
        }
    }

    /// Derives a strictly attenuated child token linked to this token's cancellation tree.
    pub fn derive_child(
        &self,
        req: &SubagentCapabilityRequest,
    ) -> Result<CapabilityToken, CapabilityError> {
        if self.cancel_token.is_cancelled() {
            return Err(CapabilityError::ParentCancelled);
        }
        if self.max_depth == 0 {
            return Err(CapabilityError::DepthExhausted);
        }

        // 1. Toolsets: strict intersection `parent ∩ requested`.
        let child_toolsets = match &req.requested_toolsets {
            Some(requested) => {
                let normalized_req: BTreeSet<String> = requested
                    .iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                self.toolsets
                    .intersection(&normalized_req)
                    .cloned()
                    .collect()
            }
            None => self.toolsets.clone(),
        };

        // 2. Depth: `min(parent_max_depth, requested).saturating_sub(1)`.
        let bounded_depth = match req.requested_max_depth {
            Some(requested) => self.max_depth.min(requested),
            None => self.max_depth,
        };
        let child_max_depth = bounded_depth.saturating_sub(1);

        // 3. Admin privilege: strictly monotonic (`false` can never become `true`).
        let child_caller_is_admin = self.caller_is_admin
            && req
                .requested_caller_is_admin
                .unwrap_or(self.caller_is_admin);

        // 4. Allowed chat IDs: inherit or narrow via intersection; never widen.
        let child_chat_ids = match (&self.allowed_chat_ids, &req.requested_chat_ids) {
            (Some(parent_set), Some(req_set)) => {
                Some(parent_set.intersection(req_set).copied().collect())
            }
            (Some(parent_set), None) => Some(parent_set.clone()),
            (None, Some(req_set)) => Some(req_set.clone()),
            (None, None) => None,
        };

        // 5. Workspace root: must remain identical to or physically/lexically inside parent root.
        let child_workspace_root = match &req.requested_workspace_root {
            Some(requested) => {
                let candidate = if requested.is_absolute() {
                    normalize_lexical_path(requested)
                } else {
                    normalize_lexical_path(&self.workspace_root.join(requested))
                };
                if !is_path_within_root(&self.workspace_root, &candidate) {
                    return Err(CapabilityError::WorkspaceEscalation {
                        parent: self.workspace_root.clone(),
                        requested: candidate,
                    });
                }
                candidate
            }
            None => self.workspace_root.clone(),
        };

        Ok(CapabilityToken {
            token_id: format!("cap_{}", Uuid::new_v4().simple()),
            parent_token_id: Some(self.token_id.clone()),
            toolsets: child_toolsets,
            max_depth: child_max_depth,
            caller_is_admin: child_caller_is_admin,
            allowed_chat_ids: child_chat_ids,
            workspace_root: child_workspace_root,
            cancel_token: self.cancel_token.child_token(),
        })
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut stack = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            other => stack.push(other.as_os_str()),
        }
    }
    stack
}

fn is_path_within_root(parent_root: &Path, candidate: &Path) -> bool {
    let canon_parent =
        std::fs::canonicalize(parent_root).unwrap_or_else(|_| normalize_lexical_path(parent_root));
    let canon_candidate =
        std::fs::canonicalize(candidate).unwrap_or_else(|_| normalize_lexical_path(candidate));
    canon_candidate.starts_with(&canon_parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_of(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn child_derivation_enforces_monotonic_attenuation() {
        let allowed_chats: BTreeSet<i64> = [100, 200].into_iter().collect();
        let root = CapabilityToken::new_root(
            ["read", "search", "git"],
            3,
            false,
            Some(allowed_chats),
            "/workspace/project",
        );

        // Child attempts to escalate toolsets, max_depth, admin, and chat IDs.
        let req = SubagentCapabilityRequest {
            requested_toolsets: Some(set_of(&["read", "terminal", "sudo_all"])),
            requested_max_depth: Some(99),
            requested_caller_is_admin: Some(true),
            requested_chat_ids: Some([100, 999].into_iter().collect()),
            requested_workspace_root: Some(PathBuf::from("crates/app")),
        };

        let child = root.derive_child(&req).expect("attenuated child");
        assert_eq!(child.toolsets(), &set_of(&["read"]));
        assert!(!child.is_toolset_allowed("terminal"));
        assert_eq!(child.max_depth(), 2);
        assert!(!child.caller_is_admin());
        assert!(child.is_chat_allowed(100));
        assert!(!child.is_chat_allowed(200));
        assert!(!child.is_chat_allowed(999));
        assert_eq!(
            child.workspace_root(),
            Path::new("/workspace/project/crates/app")
        );
        assert_eq!(child.parent_token_id(), Some(root.token_id()));

        // Grandchild decrements depth again and stops at zero.
        let grand = child
            .derive_child(&SubagentCapabilityRequest {
                requested_max_depth: Some(1),
                ..Default::default()
            })
            .expect("grandchild");
        assert_eq!(grand.max_depth(), 0);
        assert_eq!(
            grand
                .derive_child(&SubagentCapabilityRequest::default())
                .unwrap_err(),
            CapabilityError::DepthExhausted
        );
    }

    #[test]
    fn workspace_escape_is_rejected() {
        let root = CapabilityToken::new_root(["read"], 2, true, None, "/workspace/project");
        let escape = root.derive_child(&SubagentCapabilityRequest {
            requested_workspace_root: Some(PathBuf::from("../../etc")),
            ..Default::default()
        });
        assert!(matches!(
            escape,
            Err(CapabilityError::WorkspaceEscalation { .. })
        ));
    }

    #[test]
    fn parent_cancellation_cascades_downward_without_affecting_parent() {
        let root = CapabilityToken::new_root(["read"], 3, false, None, "/workspace/project");
        let child_a = root
            .derive_child(&SubagentCapabilityRequest::default())
            .expect("child_a");
        let child_b = root
            .derive_child(&SubagentCapabilityRequest::default())
            .expect("child_b");
        let grandchild_b = child_b
            .derive_child(&SubagentCapabilityRequest::default())
            .expect("grandchild_b");

        // Cancelling child_a does not cancel root or siblings.
        child_a.cancel();
        assert!(child_a.is_cancelled());
        assert!(!root.is_cancelled());
        assert!(!child_b.is_cancelled());

        // Cancelling root cascades to child_b and grandchild_b and blocks new children.
        root.cancel();
        assert!(child_b.is_cancelled());
        assert!(grandchild_b.is_cancelled());
        assert_eq!(
            root.derive_child(&SubagentCapabilityRequest::default())
                .unwrap_err(),
            CapabilityError::ParentCancelled
        );
    }
}

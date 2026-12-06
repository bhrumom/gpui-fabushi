//! Unified Workspace, Worktree, Diff-Annotation, Artifact, Vault-Search, Orchestration DAG,
//! Host Roster & Journal server operations backed by [`crate::storage::FabushiStateDb`] and
//! [`crate::workspace::WorkspaceManager`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::storage::FabushiStateDb;
use crate::workspace::{WorkspaceLeaseKind, WorkspaceManager};

use super::types::{
    ArtifactRecord, DiffAnnotationRecord, ExecutionHostRecord, JournalEntryRecord,
    LOCAL_EXECUTION_HOST_ID, OrchestrationGateRecord, OrchestrationMessageRecord,
    OrchestrationRunRecord, OrchestrationTaskRecord, ServerOpsError, VaultIndexDoc, WorktreeEntry,
};

/// Unified workspace/IDE/orchestration operations replacing `OrcaIdeFacade`.
pub struct FabushiWorkspaceOps {
    state_db: Arc<FabushiStateDb>,
    worktrees_root: PathBuf,
}

impl FabushiWorkspaceOps {
    pub fn new(state_db: Arc<FabushiStateDb>, worktrees_root: PathBuf) -> Self {
        Self {
            state_db,
            worktrees_root,
        }
    }

    pub fn worktrees_root(&self) -> &Path {
        &self.worktrees_root
    }

    fn save_json<T: Serialize>(&self, key: &str, val: &T) -> Result<(), ServerOpsError> {
        let raw = serde_json::to_string(val)?;
        self.state_db.kv_set(key, &raw)?;
        Ok(())
    }

    fn load_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, ServerOpsError> {
        match self.state_db.kv_get(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    fn list_prefix_json<T: DeserializeOwned>(
        &self,
        prefix: &str,
    ) -> Result<Vec<T>, ServerOpsError> {
        let pairs = self.state_db.kv_list_prefix(prefix)?;
        let mut out = Vec::with_capacity(pairs.len());
        for (key, raw) in pairs {
            match serde_json::from_str::<T>(&raw) {
                Ok(item) => out.push(item),
                Err(err) => {
                    tracing::warn!(
                        kv_key = %key,
                        prefix = %prefix,
                        phase = "server_ops_workspace_kv_list",
                        error_code = "server_ops_corrupt_record",
                        error = %err,
                        "Skipped corrupt JSON record in FabushiWorkspaceOps"
                    );
                }
            }
        }
        Ok(out)
    }

    // ---- Worktrees ----

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeEntry>, ServerOpsError> {
        self.list_prefix_json("ops:worktree:")
    }

    pub fn create_worktree(
        &self,
        repo_root: &Path,
        branch: Option<&str>,
        label: Option<String>,
    ) -> Result<WorktreeEntry, ServerOpsError> {
        self.create_worktree_inner(repo_root, None, branch, label)
    }

    pub fn create_worktree_confined(
        &self,
        repo_root: &Path,
        confine_root: &Path,
        branch: Option<&str>,
        label: Option<String>,
    ) -> Result<WorktreeEntry, ServerOpsError> {
        self.create_worktree_inner(repo_root, Some(confine_root), branch, label)
    }

    fn create_worktree_inner(
        &self,
        repo_root: &Path,
        confine_root: Option<&Path>,
        branch: Option<&str>,
        label: Option<String>,
    ) -> Result<WorktreeEntry, ServerOpsError> {
        if !repo_root.is_dir() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "worktree creation failed",
                    "repo_root",
                    &repo_root.display().to_string(),
                    "existing Git repository directory path",
                    "pass an existing repository root directory under `repo_root`",
                ),
            ));
        }
        let id = format!("wt_{}", Uuid::new_v4().simple());
        let lease = match confine_root {
            Some(root) => WorkspaceManager::acquire_git_worktree_confined(
                repo_root,
                root,
                &self.worktrees_root,
                &id,
                branch,
                false,
            )?,
            None => WorkspaceManager::acquire_git_worktree(
                repo_root,
                &self.worktrees_root,
                &id,
                branch,
                false,
            )?,
        };
        let now = Utc::now().to_rfc3339();
        let resolved_branch = match lease.kind() {
            WorkspaceLeaseKind::GitWorktree { branch, .. } => branch.clone(),
            _ => branch
                .map(str::to_string)
                .unwrap_or_else(|| format!("fabushi/{id}")),
        };
        let entry = WorktreeEntry {
            id: id.clone(),
            repo_root: repo_root.display().to_string(),
            path: lease.working_dir().display().to_string(),
            branch: resolved_branch,
            status: "active".into(),
            proxy_port: None,
            label,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&format!("ops:worktree:{id}"), &entry)?;
        Ok(entry)
    }

    pub fn patch_worktree(
        &self,
        wt_id: &str,
        label: Option<String>,
        proxy_port: Option<u16>,
    ) -> Result<WorktreeEntry, ServerOpsError> {
        if proxy_port == Some(0) {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "worktree patch failed",
                    "proxy_port",
                    "0",
                    "TCP port number in 1..=65535",
                    "pass a valid non-zero port such as 3000 or omit `proxy_port`",
                ),
            ));
        }
        let key = format!("ops:worktree:{wt_id}");
        let mut entry: WorktreeEntry = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("worktree `{wt_id}`")))?;
        if let Some(l) = label {
            entry.label = Some(l);
        }
        if let Some(p) = proxy_port {
            entry.proxy_port = Some(p);
        }
        entry.updated_at = Utc::now().to_rfc3339();
        self.save_json(&key, &entry)?;
        Ok(entry)
    }

    pub fn delete_worktree(&self, wt_id: &str) -> Result<bool, ServerOpsError> {
        let key = format!("ops:worktree:{wt_id}");
        if let Some(entry) = self.load_json::<WorktreeEntry>(&key)? {
            let wt_path = PathBuf::from(&entry.path);
            if wt_path.starts_with(&self.worktrees_root) && wt_path.exists() {
                if let Err(err) = std::fs::remove_dir_all(&wt_path) {
                    tracing::warn!(
                        worktree_id = %wt_id,
                        path = %wt_path.display(),
                        phase = "server_ops_worktree_delete",
                        error_code = "worktree_dir_cleanup_failed",
                        error = %err,
                        "Failed removing worktree directory during deletion"
                    );
                }
            }
        }
        Ok(self.state_db.kv_delete(&key)?)
    }

    pub fn registered_worktree_ports(&self) -> Result<BTreeMap<String, u16>, ServerOpsError> {
        let mut map = BTreeMap::new();
        for wt in self.list_worktrees()? {
            if let Some(port) = wt.proxy_port {
                map.insert(wt.id, port);
            }
        }
        Ok(map)
    }

    // ---- Diff Annotations ----

    pub fn list_diff_annotations(
        &self,
        worktree_id: Option<&str>,
    ) -> Result<Vec<DiffAnnotationRecord>, ServerOpsError> {
        let mut list: Vec<DiffAnnotationRecord> = self.list_prefix_json("ops:diff_ann:")?;
        if let Some(wt) = worktree_id {
            list.retain(|a| a.worktree_id.as_deref() == Some(wt));
        }
        Ok(list)
    }

    pub fn create_diff_annotation(
        &self,
        worktree_id: Option<String>,
        file_path: String,
        line: u32,
        comment: String,
        author: String,
    ) -> Result<DiffAnnotationRecord, ServerOpsError> {
        let file_clean = file_path.trim();
        if file_clean.is_empty() || file_clean.contains('\0') {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "diff annotation creation failed",
                    "file_path",
                    "<empty>",
                    "non-empty relative file path",
                    "pass {\"file_path\": \"src/main.rs\", \"line\": 42, \"comment\": \"...\"}",
                ),
            ));
        }
        if line == 0 {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "diff annotation creation failed",
                    "line",
                    "0",
                    "1-indexed positive line number (>= 1)",
                    "pass a 1-based line number such as 1",
                ),
            ));
        }
        let comment_clean = comment.trim();
        if comment_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "diff annotation creation failed",
                    "comment",
                    "<empty>",
                    "non-empty review comment",
                    "pass a non-empty `comment` string",
                ),
            ));
        }
        let rec = DiffAnnotationRecord {
            id: format!("dann_{}", Uuid::new_v4().simple()),
            worktree_id,
            file_path: file_clean.to_string(),
            line,
            comment: comment_clean.to_string(),
            author: if author.trim().is_empty() {
                "user".into()
            } else {
                author.trim().to_string()
            },
            resolved: false,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:diff_ann:{}", rec.id), &rec)?;
        Ok(rec)
    }

    pub fn delete_diff_annotation(&self, ann_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self.state_db.kv_delete(&format!("ops:diff_ann:{ann_id}"))?)
    }

    // ---- Artifacts ----

    pub fn list_artifacts(&self) -> Result<Vec<ArtifactRecord>, ServerOpsError> {
        self.list_prefix_json("ops:artifact:")
    }

    pub fn create_artifact(
        &self,
        kind: String,
        title: String,
        content_type: String,
        body: String,
        metadata: BTreeMap<String, Value>,
    ) -> Result<ArtifactRecord, ServerOpsError> {
        let kind_clean = kind.trim();
        let title_clean = title.trim();
        if kind_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "artifact creation failed",
                    "kind",
                    "<empty>",
                    "non-empty artifact kind (e.g. `markdown`, `diff`, `report`)",
                    "pass {\"kind\": \"markdown\", \"title\": \"Summary\", \"body\": \"...\"}",
                ),
            ));
        }
        if title_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "artifact creation failed",
                    "title",
                    "<empty>",
                    "non-empty artifact title",
                    "pass {\"kind\": \"markdown\", \"title\": \"Summary\", \"body\": \"...\"}",
                ),
            ));
        }
        let rec = ArtifactRecord {
            id: format!("art_{}", Uuid::new_v4().simple()),
            kind: kind_clean.to_string(),
            title: title_clean.to_string(),
            content_type: if content_type.trim().is_empty() {
                "text/plain".into()
            } else {
                content_type.trim().to_string()
            },
            body,
            metadata,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:artifact:{}", rec.id), &rec)?;
        Ok(rec)
    }

    pub fn get_artifact(&self, art_id: &str) -> Result<ArtifactRecord, ServerOpsError> {
        self.load_json(&format!("ops:artifact:{art_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("artifact `{art_id}`")))
    }

    pub fn delete_artifact(&self, art_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self.state_db.kv_delete(&format!("ops:artifact:{art_id}"))?)
    }

    // ---- Vault Search ----

    pub fn index_vault_doc(
        &self,
        doc_id: Option<String>,
        title: String,
        path: String,
        body: String,
    ) -> Result<VaultIndexDoc, ServerOpsError> {
        let doc = VaultIndexDoc {
            doc_id: doc_id.unwrap_or_else(|| format!("vdoc_{}", Uuid::new_v4().simple())),
            title,
            path,
            body,
            updated_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:vault_idx:{}", doc.doc_id), &doc)?;
        Ok(doc)
    }

    pub fn search_vault(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<VaultIndexDoc>, ServerOpsError> {
        let needle = query.trim().to_ascii_lowercase();
        let all: Vec<VaultIndexDoc> = self.list_prefix_json("ops:vault_idx:")?;
        let mut hits: Vec<VaultIndexDoc> = all
            .into_iter()
            .filter(|d| {
                needle.is_empty()
                    || d.title.to_ascii_lowercase().contains(&needle)
                    || d.path.to_ascii_lowercase().contains(&needle)
                    || d.body.to_ascii_lowercase().contains(&needle)
            })
            .collect();
        hits.truncate(limit.clamp(1, 200));
        Ok(hits)
    }

    // ---- Orchestration Runs, Tasks, Mailbox, Gates & Execution Hosts ----

    pub fn list_runs(&self) -> Result<Vec<OrchestrationRunRecord>, ServerOpsError> {
        self.list_prefix_json("ops:orch_run:")
    }

    pub fn create_run(
        &self,
        title: String,
        host_id: Option<String>,
        metadata: Value,
    ) -> Result<OrchestrationRunRecord, ServerOpsError> {
        let now = Utc::now().to_rfc3339();
        let run = OrchestrationRunRecord {
            run_id: format!("run_{}", Uuid::new_v4().simple()),
            title,
            status: "active".into(),
            host_id: host_id.unwrap_or_else(|| LOCAL_EXECUTION_HOST_ID.to_string()),
            generation: 1,
            metadata,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&format!("ops:orch_run:{}", run.run_id), &run)?;
        Ok(run)
    }

    pub fn get_run(&self, run_id: &str) -> Result<OrchestrationRunRecord, ServerOpsError> {
        self.load_json(&format!("ops:orch_run:{run_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("run `{run_id}`")))
    }

    pub fn create_task(
        &self,
        run_id: &str,
        title: String,
        assignee: Option<String>,
        dependencies: Vec<String>,
    ) -> Result<OrchestrationTaskRecord, ServerOpsError> {
        let _ = self.get_run(run_id)?;
        let task = OrchestrationTaskRecord {
            task_id: format!("task_{}", Uuid::new_v4().simple()),
            run_id: run_id.to_string(),
            title,
            status: "pending".into(),
            assignee,
            dependencies,
            output: None,
            updated_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:orch_task:{run_id}:{}", task.task_id), &task)?;
        Ok(task)
    }

    pub fn list_tasks(&self, run_id: &str) -> Result<Vec<OrchestrationTaskRecord>, ServerOpsError> {
        self.list_prefix_json(&format!("ops:orch_task:{run_id}:"))
    }

    pub fn transition_task(
        &self,
        run_id: &str,
        task_id: &str,
        status: &str,
        output: Option<Value>,
    ) -> Result<OrchestrationTaskRecord, ServerOpsError> {
        let key = format!("ops:orch_task:{run_id}:{task_id}");
        let mut task: OrchestrationTaskRecord = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("task `{task_id}`")))?;
        task.status = status.to_string();
        if output.is_some() {
            task.output = output;
        }
        task.updated_at = Utc::now().to_rfc3339();
        self.save_json(&key, &task)?;
        Ok(task)
    }

    pub fn send_mailbox_message(
        &self,
        run_id: &str,
        from: String,
        to: String,
        kind: String,
        payload: Value,
    ) -> Result<OrchestrationMessageRecord, ServerOpsError> {
        let msg = OrchestrationMessageRecord {
            message_id: format!("msg_{}", Uuid::new_v4().simple()),
            run_id: run_id.to_string(),
            from,
            to,
            kind,
            payload,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:orch_msg:{run_id}:{}", msg.message_id), &msg)?;
        Ok(msg)
    }

    pub fn check_mailbox(
        &self,
        run_id: &str,
        recipient: Option<&str>,
    ) -> Result<Vec<OrchestrationMessageRecord>, ServerOpsError> {
        let mut msgs: Vec<OrchestrationMessageRecord> =
            self.list_prefix_json(&format!("ops:orch_msg:{run_id}:"))?;
        if let Some(to) = recipient {
            msgs.retain(|m| m.to == to || m.to == "*");
        }
        Ok(msgs)
    }

    pub fn create_gate(
        &self,
        run_id: &str,
        title: String,
    ) -> Result<OrchestrationGateRecord, ServerOpsError> {
        let gate = OrchestrationGateRecord {
            gate_id: format!("gate_{}", Uuid::new_v4().simple()),
            run_id: run_id.to_string(),
            title,
            status: "pending".into(),
            resolution: None,
            created_at: Utc::now().to_rfc3339(),
            resolved_at: None,
        };
        self.save_json(&format!("ops:orch_gate:{run_id}:{}", gate.gate_id), &gate)?;
        Ok(gate)
    }

    pub fn resolve_gate(
        &self,
        run_id: &str,
        gate_id: &str,
        status: &str,
        resolution: Option<Value>,
    ) -> Result<OrchestrationGateRecord, ServerOpsError> {
        let key = format!("ops:orch_gate:{run_id}:{gate_id}");
        let mut gate: OrchestrationGateRecord = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("gate `{gate_id}`")))?;
        gate.status = status.to_string();
        gate.resolution = resolution;
        gate.resolved_at = Some(Utc::now().to_rfc3339());
        self.save_json(&key, &gate)?;
        Ok(gate)
    }

    pub fn list_hosts(&self) -> Result<Vec<ExecutionHostRecord>, ServerOpsError> {
        let mut hosts: Vec<ExecutionHostRecord> = self.list_prefix_json("ops:host:")?;
        if !hosts.iter().any(|h| h.host_id == LOCAL_EXECUTION_HOST_ID) {
            hosts.insert(
                0,
                ExecutionHostRecord {
                    host_id: LOCAL_EXECUTION_HOST_ID.to_string(),
                    display_name: "Local Host".into(),
                    endpoint: None,
                    status: "online".into(),
                    is_selected: hosts.iter().all(|h| !h.is_selected),
                    updated_at: Utc::now().to_rfc3339(),
                },
            );
        }
        Ok(hosts)
    }

    pub fn register_host(
        &self,
        host_id: String,
        display_name: String,
        endpoint: Option<String>,
    ) -> Result<ExecutionHostRecord, ServerOpsError> {
        let rec = ExecutionHostRecord {
            host_id: host_id.clone(),
            display_name,
            endpoint,
            status: "online".into(),
            is_selected: false,
            updated_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:host:{host_id}"), &rec)?;
        Ok(rec)
    }

    pub fn select_host(&self, host_id: &str) -> Result<ExecutionHostRecord, ServerOpsError> {
        let hosts = self.list_hosts()?;
        let mut selected = None;
        for mut h in hosts {
            h.is_selected = h.host_id == host_id;
            if h.is_selected {
                selected = Some(h.clone());
            }
            self.save_json(&format!("ops:host:{}", h.host_id), &h)?;
        }
        selected.ok_or_else(|| ServerOpsError::NotFound(format!("host `{host_id}`")))
    }

    // ---- Chat Journal & Profile State ----

    pub fn append_journal(
        &self,
        session_id: &str,
        role: String,
        content: String,
    ) -> Result<JournalEntryRecord, ServerOpsError> {
        let rec = JournalEntryRecord {
            entry_id: format!("jrn_{}", Uuid::new_v4().simple()),
            session_id: session_id.to_string(),
            role,
            content,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:journal:{session_id}:{}", rec.entry_id), &rec)?;
        Ok(rec)
    }

    pub fn list_journal(
        &self,
        session_id: &str,
    ) -> Result<Vec<JournalEntryRecord>, ServerOpsError> {
        self.list_prefix_json(&format!("ops:journal:{session_id}:"))
    }

    pub fn get_profile_state(&self) -> Result<Value, ServerOpsError> {
        Ok(self
            .load_json("ops:profile:state")?
            .unwrap_or_else(|| json!({})))
    }

    pub fn set_profile_state(&self, state: Value) -> Result<Value, ServerOpsError> {
        self.save_json("ops:profile:state", &state)?;
        Ok(state)
    }
}

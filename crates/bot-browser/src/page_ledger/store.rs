//! Immutable versioned filesystem persistence for [`super::PageLedger`].

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::{ManagedPage, PageLedger, PageLedgerEntry, PageOrigin, ReconcileOptions};
use crate::ref_registry::{PageRefState, validate_page_ref_state};
use crate::types::BotBrowserError;

const MAX_WRITE_CONFLICTS: usize = 8;

#[derive(Debug, Clone)]
struct LedgerVersionFile {
    seq: u64,
    path: PathBuf,
}

/// Immutable versioned filesystem store for TaskSpace [`PageLedger`] documents.
#[derive(Debug, Clone)]
pub struct PageLedgerStore {
    root_dir: PathBuf,
    browser_instance_id: Option<String>,
}

impl PageLedgerStore {
    pub fn new(root_dir: impl Into<PathBuf>, browser_instance_id: Option<String>) -> Self {
        let instance = browser_instance_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            root_dir: root_dir.into(),
            browser_instance_id: instance,
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn browser_instance_id(&self) -> Option<&str> {
        self.browser_instance_id.as_deref()
    }

    /// Reads the latest valid ledger version for `space_id`, returning an empty uninitialized
    /// ledger when none exists yet.
    pub fn read(&self, space_id: u64) -> Result<PageLedger, BotBrowserError> {
        assert_space_id(space_id)?;
        Ok(self.load(space_id)?.0)
    }

    /// Replaces any stale ledger for a newly created space with its initial agent-owned `p1` page.
    pub fn initialize_created_space(
        &self,
        space_id: u64,
        target_id: &str,
    ) -> Result<ManagedPage, BotBrowserError> {
        assert_space_id(space_id)?;
        assert_target_id(target_id)?;
        let mut ledger = PageLedger::empty(space_id, self.browser_instance_id.clone());
        let label = next_automatic_label(&mut ledger);
        let entry = PageLedgerEntry {
            target_id: target_id.to_string(),
            opened_by: PageOrigin::Agent,
            refs: None,
        };
        ledger.initialized = true;
        ledger.used_labels.push(label.clone());
        ledger.pages.insert(label.clone(), entry.clone());
        self.write_latest(space_id, &ledger)?;
        Ok(ManagedPage::from_entry(label, entry))
    }

    /// Adds a target tab under a permanent label (explicit `label` or next automatic `pN`).
    pub fn add_page(
        &self,
        space_id: u64,
        target_id: &str,
        label: Option<&str>,
        opened_by: PageOrigin,
    ) -> Result<ManagedPage, BotBrowserError> {
        assert_space_id(space_id)?;
        assert_target_id(target_id)?;
        if let Some(lbl) = label {
            assert_label(lbl)?;
        }
        let mut created: Option<ManagedPage> = None;
        self.update(space_id, |ledger| {
            if let Some((existing_lbl, _)) = ledger
                .pages
                .iter()
                .find(|(_, entry)| entry.target_id == target_id)
            {
                return Err(BotBrowserError::Storage(format!(
                    "target {target_id} is already managed as page {existing_lbl}"
                )));
            }
            let chosen = match label {
                Some(explicit) => {
                    if ledger.used_labels.iter().any(|u| u == explicit) {
                        return Err(BotBrowserError::Storage(format!(
                            "page label already used: {explicit}"
                        )));
                    }
                    explicit.to_string()
                }
                None => next_automatic_label(ledger),
            };
            let entry = PageLedgerEntry {
                target_id: target_id.to_string(),
                opened_by,
                refs: None,
            };
            ledger.initialized = true;
            ledger.unmanaged_targets.remove(target_id);
            ledger.used_labels.push(chosen.clone());
            ledger.pages.insert(chosen.clone(), entry.clone());
            created = Some(ManagedPage::from_entry(chosen, entry));
            Ok(())
        })?;
        created.ok_or_else(|| BotBrowserError::Storage("failed creating managed page".to_string()))
    }

    /// Looks up an active managed page by label, distinguishing released, closed, and unknown
    /// labels with clear errors.
    pub fn get_page(&self, space_id: u64, label: &str) -> Result<ManagedPage, BotBrowserError> {
        assert_space_id(space_id)?;
        assert_label(label)?;
        let ledger = self.read(space_id)?;
        if let Some(entry) = ledger.pages.get(label) {
            return Ok(ManagedPage::from_entry(label.to_string(), entry.clone()));
        }
        Err(missing_label_error(&ledger, label))
    }

    /// Persists a validated [`PageRefState`] onto a managed page entry.
    pub fn set_page_refs(
        &self,
        space_id: u64,
        label: &str,
        refs: PageRefState,
    ) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        assert_label(label)?;
        validate_page_ref_state(&refs)?;
        self.update(space_id, |ledger| {
            let Some(entry) = ledger.pages.get_mut(label) else {
                return Err(missing_label_error(ledger, label));
            };
            entry.refs = Some(refs.clone());
            Ok(())
        })?;
        Ok(())
    }

    /// Marks a managed page closed (removing it from active `pages` while keeping its label
    /// permanently retired in `used_labels`).
    pub fn close_page(&self, space_id: u64, label: &str) -> Result<ManagedPage, BotBrowserError> {
        assert_space_id(space_id)?;
        assert_label(label)?;
        let mut removed: Option<ManagedPage> = None;
        self.update(space_id, |ledger| {
            let Some(entry) = ledger.pages.remove(label) else {
                return Err(missing_label_error(ledger, label));
            };
            removed = Some(ManagedPage::from_entry(label.to_string(), entry));
            Ok(())
        })?;
        removed.ok_or_else(|| BotBrowserError::Storage("failed closing page".to_string()))
    }

    /// Releases a managed page back to unmanaged status (recording its label in `released_labels`
    /// and preserving its `opened_by` origin in `unmanaged_targets`).
    pub fn release_page(
        &self,
        space_id: u64,
        label: &str,
    ) -> Result<ManagedPage, BotBrowserError> {
        assert_space_id(space_id)?;
        assert_label(label)?;
        let mut released: Option<ManagedPage> = None;
        self.update(space_id, |ledger| {
            let Some(entry) = ledger.pages.remove(label) else {
                return Err(missing_label_error(ledger, label));
            };
            ledger.released_labels.push(label.to_string());
            ledger
                .unmanaged_targets
                .insert(entry.target_id.clone(), entry.opened_by);
            released = Some(ManagedPage::from_entry(label.to_string(), entry));
            Ok(())
        })?;
        released.ok_or_else(|| BotBrowserError::Storage("failed releasing page".to_string()))
    }

    /// Explicitly records a live target as unmanaged with the given [`PageOrigin`].
    pub fn keep_unmanaged(
        &self,
        space_id: u64,
        target_id: &str,
        opened_by: PageOrigin,
    ) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        assert_target_id(target_id)?;
        self.update(space_id, |ledger| {
            if let Some((existing_lbl, _)) = ledger
                .pages
                .iter()
                .find(|(_, entry)| entry.target_id == target_id)
            {
                return Err(BotBrowserError::Storage(format!(
                    "target {target_id} is already managed as page {existing_lbl}"
                )));
            }
            ledger.initialized = true;
            ledger
                .unmanaged_targets
                .insert(target_id.to_string(), opened_by);
            Ok(())
        })?;
        Ok(())
    }

    /// Marks the next reconciliation as crossing a human user-control boundary so any tabs opened
    /// by the user during takeover are protected as `PageOrigin::Unknown`.
    pub fn begin_user_control(&self, space_id: u64) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        self.update(space_id, |ledger| {
            ledger.user_control_pending = true;
            Ok(())
        })?;
        Ok(())
    }

    /// Rolls back a pending user-control marker if handoff did not proceed.
    pub fn cancel_user_control(&self, space_id: u64) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        self.update(space_id, |ledger| {
            ledger.user_control_pending = false;
            Ok(())
        })?;
        Ok(())
    }

    /// Reconciles the persisted ledger against the currently live browser target IDs.
    pub fn reconcile(
        &self,
        space_id: u64,
        live_target_ids: &[String],
        options: ReconcileOptions,
    ) -> Result<PageLedger, BotBrowserError> {
        assert_space_id(space_id)?;
        let live: HashSet<&str> = live_target_ids.iter().map(String::as_str).collect();
        let current = self.read(space_id)?;

        let has_missing_page = current
            .pages
            .values()
            .any(|p| !live.contains(p.target_id.as_str()));
        let has_missing_unmanaged = current
            .unmanaged_targets
            .keys()
            .any(|tid| !live.contains(tid.as_str()));
        let has_missing_retained = current
            .retained_targets
            .iter()
            .any(|tid| !live.contains(tid.as_str()));
        let known_targets: HashSet<&str> = current
            .pages
            .values()
            .map(|p| p.target_id.as_str())
            .chain(current.unmanaged_targets.keys().map(String::as_str))
            .collect();
        let has_new = live_target_ids
            .iter()
            .any(|tid| !known_targets.contains(tid.as_str()));
        let needs_init = !current.initialized;
        let protects_user_tabs = options.after_user_control || current.user_control_pending;
        let should_adopt =
            current.initialized && options.auto_adopt_new && !protects_user_tabs && has_new;

        if !has_missing_page
            && !has_missing_unmanaged
            && !has_missing_retained
            && !needs_init
            && !protects_user_tabs
            && !should_adopt
        {
            return Ok(current);
        }

        self.update(space_id, |ledger| {
            ledger
                .pages
                .retain(|_, page| live.contains(page.target_id.as_str()));
            ledger
                .unmanaged_targets
                .retain(|tid, _| live.contains(tid.as_str()));
            ledger
                .retained_targets
                .retain(|tid| live.contains(tid.as_str()));

            let managed_set: HashSet<String> = ledger
                .pages
                .values()
                .map(|p| p.target_id.clone())
                .collect();
            let untracked: Vec<String> = live_target_ids
                .iter()
                .filter(|tid| {
                    !managed_set.contains(tid.as_str())
                        && !ledger.unmanaged_targets.contains_key(tid.as_str())
                })
                .cloned()
                .collect();

            if !ledger.initialized || protects_user_tabs {
                for tid in untracked {
                    ledger.unmanaged_targets.insert(tid, PageOrigin::Unknown);
                }
                ledger.initialized = true;
                ledger.user_control_pending = false;
                return Ok(());
            }

            if !options.auto_adopt_new {
                return Ok(());
            }

            for tid in untracked {
                let label = next_automatic_label(ledger);
                ledger.used_labels.push(label.clone());
                ledger.pages.insert(
                    label,
                    PageLedgerEntry {
                        target_id: tid,
                        opened_by: PageOrigin::Agent,
                        refs: None,
                    },
                );
            }
            Ok(())
        })
    }

    /// Ends a task whose tabs stay open for the user (`finish(keep)`): clears active labels while
    /// retaining provenance of agent-opened tabs so a subsequent claim distinguishes them from
    /// user-opened tabs.
    pub fn retain_for_user(
        &self,
        space_id: u64,
        target_ids: &[String],
    ) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        for tid in target_ids {
            assert_target_id(tid)?;
        }
        let mut ledger = PageLedger::empty(space_id, self.browser_instance_id.clone());
        for tid in target_ids {
            ledger
                .unmanaged_targets
                .insert(tid.clone(), PageOrigin::Agent);
        }
        ledger.retained_targets = target_ids.to_vec();
        self.write_latest(space_id, &ledger)?;
        Ok(())
    }

    /// Removes all persisted ledger versions for `space_id` after the space closes.
    pub fn discard(&self, space_id: u64) -> Result<(), BotBrowserError> {
        assert_space_id(space_id)?;
        let versions = self.list_versions(space_id)?;
        remove_files_best_effort(&versions);
        Ok(())
    }

    /// Lists all active space ledgers stored for this store's browser instance.
    pub fn list_spaces(&self) -> Result<Vec<PageLedger>, BotBrowserError> {
        let entries = match fs::read_dir(&self.root_dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(BotBrowserError::Io(err.to_string())),
        };
        let suffix = scope_suffix(self.browser_instance_id.as_deref());
        let mut space_ids = BTreeSet::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if let Some(space_id) = parse_space_id_from_filename(name_str, &suffix) {
                space_ids.insert(space_id);
            }
        }
        let mut ledgers = Vec::with_capacity(space_ids.len());
        for sid in space_ids {
            if let Ok(ledger) = self.read(sid) {
                if ledger.initialized
                    || !ledger.pages.is_empty()
                    || !ledger.retained_targets.is_empty()
                    || !ledger.unmanaged_targets.is_empty()
                {
                    ledgers.push(ledger);
                }
            }
        }
        Ok(ledgers)
    }

    fn update<F>(&self, space_id: u64, mut mutate: F) -> Result<PageLedger, BotBrowserError>
    where
        F: FnMut(&mut PageLedger) -> Result<(), BotBrowserError>,
    {
        for conflict in 0..=MAX_WRITE_CONFLICTS {
            let (mut ledger, files) = self.load(space_id)?;
            mutate(&mut ledger)?;
            match self.write_version(space_id, &ledger, &files) {
                Ok(_) => return Ok(ledger),
                Err(WriteError::Conflict) if conflict < MAX_WRITE_CONFLICTS => continue,
                Err(WriteError::Conflict) => {
                    return Err(BotBrowserError::Storage(format!(
                        "page ledger write conflict persisted after {MAX_WRITE_CONFLICTS} retries for space {space_id}"
                    )));
                }
                Err(WriteError::Other(err)) => return Err(err),
            }
        }
        Err(BotBrowserError::Storage(
            "page ledger update exhausted retries".to_string(),
        ))
    }

    fn write_latest(&self, space_id: u64, ledger: &PageLedger) -> Result<(), BotBrowserError> {
        for conflict in 0..=MAX_WRITE_CONFLICTS {
            let files = self.list_versions(space_id)?;
            match self.write_version(space_id, ledger, &files) {
                Ok(_) => return Ok(()),
                Err(WriteError::Conflict) if conflict < MAX_WRITE_CONFLICTS => continue,
                Err(WriteError::Conflict) => {
                    return Err(BotBrowserError::Storage(format!(
                        "page ledger write_latest conflict exhausted retries for space {space_id}"
                    )));
                }
                Err(WriteError::Other(err)) => return Err(err),
            }
        }
        Ok(())
    }

    fn load(&self, space_id: u64) -> Result<(PageLedger, Vec<LedgerVersionFile>), BotBrowserError> {
        let files = self.list_versions(space_id)?;
        for file in &files {
            let Ok(raw) = fs::read_to_string(&file.path) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<PageLedger>(&raw) else {
                // Skip truncated/in-progress version so readers see last complete snapshot.
                continue;
            };
            if !matches_instance(&parsed, self.browser_instance_id.as_deref()) {
                continue;
            }
            validate_ledger(&parsed, space_id)?;
            return Ok((parsed, files));
        }
        Ok((
            PageLedger::empty(space_id, self.browser_instance_id.clone()),
            files,
        ))
    }

    fn write_version(
        &self,
        space_id: u64,
        ledger: &PageLedger,
        previous_files: &[LedgerVersionFile],
    ) -> Result<LedgerVersionFile, WriteError> {
        ensure_private_dir(&self.root_dir).map_err(WriteError::Other)?;
        let next_seq = previous_files.first().map_or(1, |f| f.seq.saturating_add(1));
        let suffix = scope_suffix(self.browser_instance_id.as_deref());
        let file_name = format!("space-{space_id}{suffix}.{next_seq}.json");
        let path = self.root_dir.join(file_name);

        let serialized = serde_json::to_string_pretty(ledger)
            .map_err(|e| WriteError::Other(BotBrowserError::Storage(e.to_string())))?;
        let mut payload = serialized.into_bytes();
        payload.push(b'\n');

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = match opts.open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(WriteError::Conflict);
            }
            Err(err) => return Err(WriteError::Other(BotBrowserError::Io(err.to_string()))),
        };
        file.write_all(&payload)
            .and_then(|_| file.sync_all())
            .map_err(|err| WriteError::Other(BotBrowserError::Io(err.to_string())))?;

        remove_files_best_effort(previous_files);
        Ok(LedgerVersionFile {
            seq: next_seq,
            path,
        })
    }

    fn list_versions(&self, space_id: u64) -> Result<Vec<LedgerVersionFile>, BotBrowserError> {
        let entries = match fs::read_dir(&self.root_dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(BotBrowserError::Io(err.to_string())),
        };
        let prefix = format!(
            "space-{space_id}{}",
            scope_suffix(self.browser_instance_id.as_deref())
        );
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else {
                continue;
            };
            if let Some(seq) = parse_version_seq(name, &prefix) {
                out.push(LedgerVersionFile {
                    seq,
                    path: entry.path(),
                });
            }
        }
        out.sort_by(|a, b| b.seq.cmp(&a.seq));
        Ok(out)
    }
}

enum WriteError {
    Conflict,
    Other(BotBrowserError),
}

fn ensure_private_dir(dir: &Path) -> Result<(), BotBrowserError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn remove_files_best_effort(files: &[LedgerVersionFile]) {
    for f in files {
        let _ = fs::remove_file(&f.path);
    }
}

fn scope_suffix(instance_id: Option<&str>) -> String {
    match instance_id {
        None => String::new(),
        Some(raw) => {
            let sanitized: String = raw
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            format!("@{sanitized}")
        }
    }
}

fn parse_version_seq(file_name: &str, expected_prefix: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".json")?;
    if stem == expected_prefix {
        return Some(0);
    }
    let rest = stem.strip_prefix(expected_prefix)?.strip_prefix('.')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok()
}

fn parse_space_id_from_filename(file_name: &str, expected_suffix: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".json")?;
    let without_prefix = stem.strip_prefix("space-")?;
    let digit_end = without_prefix
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_end == 0 {
        return None;
    }
    let space_id = without_prefix[..digit_end].parse::<u64>().ok()?;
    let remainder = &without_prefix[digit_end..];
    if expected_suffix.is_empty() {
        if remainder.is_empty()
            || (remainder.starts_with('.')
                && remainder.len() > 1
                && remainder[1..].bytes().all(|b| b.is_ascii_digit()))
        {
            return Some(space_id);
        }
        return None;
    }
    let after_suffix = remainder.strip_prefix(expected_suffix)?;
    if after_suffix.is_empty()
        || (after_suffix.starts_with('.')
            && after_suffix.len() > 1
            && after_suffix[1..].bytes().all(|b| b.is_ascii_digit()))
    {
        return Some(space_id);
    }
    None
}

fn matches_instance(ledger: &PageLedger, expected: Option<&str>) -> bool {
    match (expected, ledger.browser_instance_id.as_deref()) {
        (Some(exp), Some(actual)) => exp == actual,
        _ => true,
    }
}

fn validate_ledger(ledger: &PageLedger, expected_space_id: u64) -> Result<(), BotBrowserError> {
    if ledger.space_id != expected_space_id {
        return Err(BotBrowserError::Storage(format!(
            "page ledger space_id mismatch: expected {expected_space_id}, got {}",
            ledger.space_id
        )));
    }
    if ledger.next_label < 1 {
        return Err(BotBrowserError::Storage(
            "invalid page ledger: next_label must be >= 1".to_string(),
        ));
    }
    for (label, entry) in &ledger.pages {
        assert_label(label)?;
        assert_target_id(&entry.target_id)?;
        if let Some(ref refs) = entry.refs {
            validate_page_ref_state(refs)?;
        }
    }
    Ok(())
}

fn next_automatic_label(ledger: &mut PageLedger) -> String {
    let used: HashSet<&str> = ledger.used_labels.iter().map(String::as_str).collect();
    let mut seq = ledger.next_label.max(1);
    let mut candidate = format!("p{seq}");
    while used.contains(candidate.as_str()) {
        seq = seq.saturating_add(1);
        candidate = format!("p{seq}");
    }
    ledger.next_label = seq.saturating_add(1);
    candidate
}

fn missing_label_error(ledger: &PageLedger, label: &str) -> BotBrowserError {
    if ledger.released_labels.iter().any(|l| l == label) {
        return BotBrowserError::Storage(format!("page {label} was released"));
    }
    if ledger.used_labels.iter().any(|l| l == label) {
        return BotBrowserError::Storage(format!("page {label} was closed"));
    }
    BotBrowserError::Storage(format!("page label not found: {label}"))
}

fn assert_space_id(space_id: u64) -> Result<(), BotBrowserError> {
    if space_id == 0 {
        return Err(BotBrowserError::Storage(
            "space_id must be a positive integer".to_string(),
        ));
    }
    Ok(())
}

fn assert_target_id(target_id: &str) -> Result<(), BotBrowserError> {
    if target_id.trim().is_empty() {
        return Err(BotBrowserError::Storage(
            "target_id cannot be empty".to_string(),
        ));
    }
    Ok(())
}

fn assert_label(label: &str) -> Result<(), BotBrowserError> {
    let trimmed = label.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(BotBrowserError::Storage(format!(
            "invalid page label '{label}'"
        )));
    }
    Ok(())
}

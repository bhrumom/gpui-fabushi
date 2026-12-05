//! Deterministic overlay stacking and input-dispatch kernel (`OverlayStack`).
//!
//! Organizes overlays across 10 [`VisualLayer`]s, 4 [`KeyBand`]s, and 4
//! [`EscapeBand`]s, validating dependencies and resolving paint, key-dispatch,
//! and Escape ordering via Kahn's topological sort with deterministic tie-breaking.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Visual Z-order layers, ordered lowest (`SurfacePopover`) to highest (`Toast`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VisualLayer {
    SurfacePopover = 0,
    InlineMenu = 1,
    SideDrawer = 2,
    SubSheet = 3,
    Modal = 4,
    NestedModal = 5,
    CommandPalette = 6,
    AuthModal = 7,
    SystemAlert = 8,
    Toast = 9,
}

impl VisualLayer {
    /// All 10 visual layers ordered lowest to highest.
    pub const ALL: [Self; 10] = [
        Self::SurfacePopover,
        Self::InlineMenu,
        Self::SideDrawer,
        Self::SubSheet,
        Self::Modal,
        Self::NestedModal,
        Self::CommandPalette,
        Self::AuthModal,
        Self::SystemAlert,
        Self::Toast,
    ];

    /// Numeric layer rank (`0..=9`).
    #[inline]
    pub const fn rank(self) -> u8 {
        self as u8
    }
}

/// Keyboard dispatch priority bands (highest priority `Popup` -> lowest `Low`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyBand {
    Popup = 0,
    Modal = 1,
    Mid = 2,
    Low = 3,
}

/// Escape dismissal priority bands (highest priority `Chrome` -> lowest `Fallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EscapeBand {
    Chrome = 0,
    SessionAction = 1,
    PagePopover = 2,
    Fallback = 3,
}

/// Declarative registration specification for a single overlay surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlaySpec {
    pub id: String,
    pub visual_layer: VisualLayer,
    pub key_band: KeyBand,
    pub escape_band: EscapeBand,
    /// IDs of overlays that this overlay must be stacked *after* (painted above).
    pub after: Vec<String>,
}

impl OverlaySpec {
    /// Creates an [`OverlaySpec`] with no explicit `after` edges.
    pub fn new(
        id: impl Into<String>,
        visual_layer: VisualLayer,
        key_band: KeyBand,
        escape_band: EscapeBand,
    ) -> Self {
        Self {
            id: id.into(),
            visual_layer,
            key_band,
            escape_band,
            after: Vec::new(),
        }
    }

    /// Appends explicit dependency overlay IDs that must precede this overlay.
    pub fn after(mut self, deps: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.after.extend(deps.into_iter().map(Into::into));
        self
    }
}

/// Errors produced when validating or topologically sorting an [`OverlayStack`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OverlayGraphError {
    #[error("duplicate overlay id: {id}")]
    DuplicateId { id: String },
    #[error("overlay '{overlay_id}' depends on unknown overlay '{missing_dep}'")]
    MissingDependency {
        overlay_id: String,
        missing_dep: String,
    },
    #[error("overlay '{id}' cannot depend on itself")]
    SelfDependency { id: String },
    #[error("overlay dependency cycle detected involving: {involved:?}")]
    CycleDetected { involved: Vec<String> },
}

/// Builder that collects [`OverlaySpec`]s and compiles them via Kahn's topological sort.
#[derive(Debug, Clone, Default)]
pub struct OverlayStack {
    specs: BTreeMap<String, OverlaySpec>,
}

impl OverlayStack {
    /// Creates an empty [`OverlayStack`] builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an overlay specification, rejecting duplicate IDs.
    pub fn register(&mut self, spec: OverlaySpec) -> Result<&mut Self, OverlayGraphError> {
        if self.specs.contains_key(&spec.id) {
            return Err(OverlayGraphError::DuplicateId { id: spec.id });
        }
        self.specs.insert(spec.id.clone(), spec);
        Ok(self)
    }

    /// Validates dependency edges and compiles deterministic paint, key-dispatch,
    /// and Escape orders via dense-ID Kahn's topological sort.
    pub fn build(self) -> Result<CompiledOverlayStack, OverlayGraphError> {
        let n = self.specs.len();
        // `self.specs` is sorted lexicographically by id, so dense node index `0..n`
        // preserves exact lexicographic tie-breaking with zero String clones in Kahn's heap.
        let ids: Vec<&str> = self.specs.keys().map(String::as_str).collect();
        let layers: Vec<VisualLayer> = self.specs.values().map(|s| s.visual_layer).collect();
        let key_bands: Vec<KeyBand> = self.specs.values().map(|s| s.key_band).collect();
        let escape_bands: Vec<EscapeBand> = self.specs.values().map(|s| s.escape_band).collect();

        let id_to_node: HashMap<&str, usize> =
            ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();

        let mut in_degree = vec![0usize; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

        for (u, (id, spec)) in self.specs.iter().enumerate() {
            let mut seen_deps: Vec<usize> = Vec::with_capacity(spec.after.len());
            for dep in &spec.after {
                if dep == id {
                    return Err(OverlayGraphError::SelfDependency { id: id.clone() });
                }
                let Some(&dep_u) = id_to_node.get(dep.as_str()) else {
                    return Err(OverlayGraphError::MissingDependency {
                        overlay_id: id.clone(),
                        missing_dep: dep.clone(),
                    });
                };
                if !seen_deps.contains(&dep_u) {
                    seen_deps.push(dep_u);
                    in_degree[u] += 1;
                    dependents[dep_u].push(u);
                }
            }
        }

        // Deterministic min-heap tie-breaking by (visual_layer, dense_id == lexicographic id).
        let mut ready: BinaryHeap<Reverse<(VisualLayer, usize)>> = BinaryHeap::new();
        for u in 0..n {
            if in_degree[u] == 0 {
                ready.push(Reverse((layers[u], u)));
            }
        }

        let mut paint_nodes: Vec<usize> = Vec::with_capacity(n);
        while let Some(Reverse((_, u))) = ready.pop() {
            paint_nodes.push(u);
            for &child in &dependents[u] {
                in_degree[child] -= 1;
                if in_degree[child] == 0 {
                    ready.push(Reverse((layers[child], child)));
                }
            }
        }

        if paint_nodes.len() != n {
            let involved: Vec<String> = (0..n)
                .filter(|&u| in_degree[u] > 0)
                .map(|u| ids[u].to_owned())
                .collect();
            return Err(OverlayGraphError::CycleDetected { involved });
        }

        let mut paint_rank = vec![0usize; n];
        for (rank, &u) in paint_nodes.iter().enumerate() {
            paint_rank[u] = rank;
        }

        // Key dispatch: highest-priority KeyBand first; within a band, topmost painted overlay first.
        let mut key_nodes = paint_nodes.clone();
        key_nodes.sort_unstable_by(|&a, &b| {
            key_bands[a]
                .cmp(&key_bands[b])
                .then_with(|| paint_rank[b].cmp(&paint_rank[a]))
                .then_with(|| a.cmp(&b))
        });

        // Escape dispatch: highest-priority EscapeBand first; within a band, topmost painted overlay first.
        let mut escape_nodes = paint_nodes.clone();
        escape_nodes.sort_unstable_by(|&a, &b| {
            escape_bands[a]
                .cmp(&escape_bands[b])
                .then_with(|| paint_rank[b].cmp(&paint_rank[a]))
                .then_with(|| a.cmp(&b))
        });

        let mut key_rank = vec![0usize; n];
        for (rank, &u) in key_nodes.iter().enumerate() {
            key_rank[u] = rank;
        }
        let mut escape_rank = vec![0usize; n];
        for (rank, &u) in escape_nodes.iter().enumerate() {
            escape_rank[u] = rank;
        }

        let paint_order: Vec<String> = paint_nodes.iter().map(|&u| ids[u].to_owned()).collect();
        let key_dispatch_order: Vec<String> =
            key_nodes.iter().map(|&u| ids[u].to_owned()).collect();
        let escape_order: Vec<String> = escape_nodes.iter().map(|&u| ids[u].to_owned()).collect();

        let mut id_to_ranks = HashMap::with_capacity(n);
        for u in 0..n {
            id_to_ranks.insert(
                ids[u].to_owned(),
                OverlayRanks {
                    paint: paint_rank[u],
                    key: key_rank[u],
                    escape: escape_rank[u],
                },
            );
        }

        Ok(CompiledOverlayStack {
            specs: self.specs,
            paint_order,
            key_dispatch_order,
            escape_order,
            id_to_ranks,
            active: BTreeSet::new(),
            active_paint: BTreeSet::new(),
            active_key: BTreeSet::new(),
            active_escape: BTreeSet::new(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayRanks {
    paint: usize,
    key: usize,
    escape: usize,
}

/// Immutable compiled overlay ordering paired with an indexed runtime active set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledOverlayStack {
    specs: BTreeMap<String, OverlaySpec>,
    paint_order: Vec<String>,
    key_dispatch_order: Vec<String>,
    escape_order: Vec<String>,
    id_to_ranks: HashMap<String, OverlayRanks>,
    active: BTreeSet<String>,
    active_paint: BTreeSet<usize>,
    active_key: BTreeSet<usize>,
    active_escape: BTreeSet<usize>,
}

impl CompiledOverlayStack {
    /// Activates a registered overlay ID. Returns `false` if unknown.
    pub fn activate(&mut self, id: &str) -> bool {
        let Some(&ranks) = self.id_to_ranks.get(id) else {
            return false;
        };
        if self.active.insert(id.to_string()) {
            self.active_paint.insert(ranks.paint);
            self.active_key.insert(ranks.key);
            self.active_escape.insert(ranks.escape);
        }
        true
    }

    /// Deactivates an overlay ID. Returns `true` if it was active.
    pub fn deactivate(&mut self, id: &str) -> bool {
        if !self.active.remove(id) {
            return false;
        }
        if let Some(&ranks) = self.id_to_ranks.get(id) {
            self.active_paint.remove(&ranks.paint);
            self.active_key.remove(&ranks.key);
            self.active_escape.remove(&ranks.escape);
        }
        true
    }

    /// Returns `true` iff `id` is currently active in the internal active set.
    pub fn is_active(&self, id: &str) -> bool {
        self.active.contains(id)
    }

    /// Returns the internal runtime active set.
    pub fn active_set(&self) -> &BTreeSet<String> {
        &self.active
    }

    /// Looks up a compiled [`OverlaySpec`] by ID.
    pub fn spec(&self, id: &str) -> Option<&OverlaySpec> {
        self.specs.get(id)
    }

    /// Returns the full compiled paint order (lowest -> highest).
    pub fn all_paint_order(&self) -> &[String] {
        &self.paint_order
    }

    /// Returns the full compiled key-dispatch order (highest priority -> lowest).
    pub fn all_key_dispatch_order(&self) -> &[String] {
        &self.key_dispatch_order
    }

    /// Returns the full compiled Escape order (highest priority -> lowest).
    pub fn all_escape_order(&self) -> &[String] {
        &self.escape_order
    }

    /// Returns the single highest-priority Escape target among `active` in `O(min(A, V))`.
    pub fn top_escape_target(&self, active: &BTreeSet<String>) -> Option<&str> {
        if active.is_empty() {
            return None;
        }
        if active.len().saturating_mul(4) < self.escape_order.len() {
            let best_rank = active
                .iter()
                .filter_map(|id| self.id_to_ranks.get(id.as_str()).map(|r| r.escape))
                .min()?;
            return Some(self.escape_order[best_rank].as_str());
        }
        self.escape_order
            .iter()
            .find(|id| active.contains(id.as_str()))
            .map(String::as_str)
    }

    /// Returns the ordered key-dispatch targets among `active` in `O(min(A log A, V log A))`.
    pub fn key_dispatch_order(&self, active: &BTreeSet<String>) -> Vec<&str> {
        if active.is_empty() {
            return Vec::new();
        }
        if active.len().saturating_mul(4) < self.key_dispatch_order.len() {
            let mut ranks: Vec<usize> = active
                .iter()
                .filter_map(|id| self.id_to_ranks.get(id.as_str()).map(|r| r.key))
                .collect();
            ranks.sort_unstable();
            return ranks
                .into_iter()
                .map(|r| self.key_dispatch_order[r].as_str())
                .collect();
        }
        self.key_dispatch_order
            .iter()
            .filter(|id| active.contains(id.as_str()))
            .map(String::as_str)
            .collect()
    }

    /// Returns the ordered paint targets among `active` (lowest -> highest) in `O(min(A log A, V log A))`.
    pub fn paint_order(&self, active: &BTreeSet<String>) -> Vec<&str> {
        if active.is_empty() {
            return Vec::new();
        }
        if active.len().saturating_mul(4) < self.paint_order.len() {
            let mut ranks: Vec<usize> = active
                .iter()
                .filter_map(|id| self.id_to_ranks.get(id.as_str()).map(|r| r.paint))
                .collect();
            ranks.sort_unstable();
            return ranks
                .into_iter()
                .map(|r| self.paint_order[r].as_str())
                .collect();
        }
        self.paint_order
            .iter()
            .filter(|id| active.contains(id.as_str()))
            .map(String::as_str)
            .collect()
    }

    /// Returns the highest-priority active Escape target in `O(1)`.
    pub fn active_top_escape_target(&self) -> Option<&str> {
        self.active_escape
            .first()
            .map(|&r| self.escape_order[r].as_str())
    }

    /// Returns the active key-dispatch targets in `O(A)`.
    pub fn active_key_dispatch_order(&self) -> Vec<&str> {
        self.active_key
            .iter()
            .map(|&r| self.key_dispatch_order[r].as_str())
            .collect()
    }

    /// Returns the active paint targets (lowest -> highest) in `O(A)`.
    pub fn active_paint_order(&self) -> Vec<&str> {
        self.active_paint
            .iter()
            .map(|&r| self.paint_order[r].as_str())
            .collect()
    }
}

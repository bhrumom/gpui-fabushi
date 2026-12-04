//! Deterministic overlay stacking and input-dispatch kernel (`OverlayStack`).
//!
//! Organizes overlays across 10 [`VisualLayer`]s, 4 [`KeyBand`]s, and 4
//! [`EscapeBand`]s, validating dependencies and resolving paint, key-dispatch,
//! and Escape ordering via Kahn's topological sort with deterministic tie-breaking.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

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
    /// and Escape orders via Kahn's topological sort.
    pub fn build(self) -> Result<CompiledOverlayStack, OverlayGraphError> {
        let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for (id, spec) in &self.specs {
            in_degree.insert(id.clone(), 0);
            dependents.entry(id.clone()).or_default();
            let mut seen_deps = BTreeSet::new();
            for dep in &spec.after {
                if dep == id {
                    return Err(OverlayGraphError::SelfDependency { id: id.clone() });
                }
                if !self.specs.contains_key(dep) {
                    return Err(OverlayGraphError::MissingDependency {
                        overlay_id: id.clone(),
                        missing_dep: dep.clone(),
                    });
                }
                if seen_deps.insert(dep.clone()) {
                    *in_degree.entry(id.clone()).or_insert(0) += 1;
                    dependents.entry(dep.clone()).or_default().push(id.clone());
                }
            }
        }

        // Deterministic min-heap tie-breaking by (visual_layer, id).
        let mut ready: BinaryHeap<Reverse<(VisualLayer, String)>> = BinaryHeap::new();
        for (id, &deg) in &in_degree {
            if deg == 0 {
                let layer = self.specs[id].visual_layer;
                ready.push(Reverse((layer, id.clone())));
            }
        }

        let mut paint_order: Vec<String> = Vec::with_capacity(self.specs.len());
        while let Some(Reverse((_, id))) = ready.pop() {
            paint_order.push(id.clone());
            if let Some(children) = dependents.get(&id) {
                for child in children {
                    if let Some(deg) = in_degree.get_mut(child) {
                        *deg -= 1;
                        if *deg == 0 {
                            let layer = self.specs[child].visual_layer;
                            ready.push(Reverse((layer, child.clone())));
                        }
                    }
                }
            }
        }

        if paint_order.len() != self.specs.len() {
            let involved: Vec<String> = in_degree
                .into_iter()
                .filter_map(|(id, deg)| (deg > 0).then_some(id))
                .collect();
            return Err(OverlayGraphError::CycleDetected { involved });
        }

        let paint_rank: BTreeMap<String, usize> = paint_order
            .iter()
            .enumerate()
            .map(|(idx, id)| (id.clone(), idx))
            .collect();

        // Key dispatch: highest-priority KeyBand first; within a band, topmost painted overlay first.
        let mut key_dispatch_order = paint_order.clone();
        key_dispatch_order.sort_by(|a, b| {
            let sa = &self.specs[a];
            let sb = &self.specs[b];
            sa.key_band
                .cmp(&sb.key_band)
                .then_with(|| paint_rank[b].cmp(&paint_rank[a]))
                .then_with(|| a.cmp(b))
        });

        // Escape dispatch: highest-priority EscapeBand first; within a band, topmost painted overlay first.
        let mut escape_order = paint_order.clone();
        escape_order.sort_by(|a, b| {
            let sa = &self.specs[a];
            let sb = &self.specs[b];
            sa.escape_band
                .cmp(&sb.escape_band)
                .then_with(|| paint_rank[b].cmp(&paint_rank[a]))
                .then_with(|| a.cmp(b))
        });

        Ok(CompiledOverlayStack {
            specs: self.specs,
            paint_order,
            key_dispatch_order,
            escape_order,
            active: BTreeSet::new(),
        })
    }
}

/// Immutable compiled overlay ordering paired with a runtime active set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledOverlayStack {
    specs: BTreeMap<String, OverlaySpec>,
    paint_order: Vec<String>,
    key_dispatch_order: Vec<String>,
    escape_order: Vec<String>,
    active: BTreeSet<String>,
}

impl CompiledOverlayStack {
    /// Activates a registered overlay ID. Returns `false` if unknown.
    pub fn activate(&mut self, id: &str) -> bool {
        if !self.specs.contains_key(id) {
            return false;
        }
        self.active.insert(id.to_string());
        true
    }

    /// Deactivates an overlay ID. Returns `true` if it was active.
    pub fn deactivate(&mut self, id: &str) -> bool {
        self.active.remove(id)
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

    /// Returns the single highest-priority Escape target among `active`.
    pub fn top_escape_target(&self, active: &BTreeSet<String>) -> Option<&str> {
        self.escape_order
            .iter()
            .find(|id| active.contains(id.as_str()))
            .map(String::as_str)
    }

    /// Returns the ordered key-dispatch targets among `active`.
    pub fn key_dispatch_order(&self, active: &BTreeSet<String>) -> Vec<&str> {
        self.key_dispatch_order
            .iter()
            .filter(|id| active.contains(id.as_str()))
            .map(String::as_str)
            .collect()
    }

    /// Returns the ordered paint targets among `active` (lowest -> highest).
    pub fn paint_order(&self, active: &BTreeSet<String>) -> Vec<&str> {
        self.paint_order
            .iter()
            .filter(|id| active.contains(id.as_str()))
            .map(String::as_str)
            .collect()
    }

    /// Convenience wrapper over [`Self::top_escape_target`] using the internal active set.
    pub fn active_top_escape_target(&self) -> Option<&str> {
        self.top_escape_target(&self.active)
    }

    /// Convenience wrapper over [`Self::key_dispatch_order`] using the internal active set.
    pub fn active_key_dispatch_order(&self) -> Vec<&str> {
        self.key_dispatch_order(&self.active)
    }

    /// Convenience wrapper over [`Self::paint_order`] using the internal active set.
    pub fn active_paint_order(&self) -> Vec<&str> {
        self.paint_order(&self.active)
    }
}

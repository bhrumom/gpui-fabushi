use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value};

pub const TOOL_CALL_IDENTITY_CAP: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolSurfaceUpdate {
    pub fields: Map<String, Value>,
}

impl ToolSurfaceUpdate {
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.fields.insert("name".into(), Value::String(name.into()));
        self
    }
}

#[derive(Debug, Default)]
pub struct ToolCallIdentity {
    names: HashMap<String, String>,
    name_order: VecDeque<String>,
    held: HashMap<String, ToolSurfaceUpdate>,
    held_order: VecDeque<String>,
}

impl ToolCallIdentity {




    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    fn insert_name(&mut self, id: String, name: String) {
        if !self.names.contains_key(&id) {
            self.name_order.push_back(id.clone());
        }
        self.names.insert(id, name);
        while self.names.len() > TOOL_CALL_IDENTITY_CAP {
            let Some(oldest) = self.name_order.pop_front() else {
                break;
            };
            self.names.remove(&oldest);
        }
    }
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GenerativeCardLayout {
    VerticalStack,
    HorizontalRow,
    KeyValueGrid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum GenerativeComponent {
    Text {
        text: String,
        bold: bool,
        color: Option<String>,
    },
    Badge {
        label: String,
        color: String,
    },
    Progress {
        value: f32,
        max: f32,
        label: Option<String>,
    },
    Button {
        id: String,
        label: String,
        action_payload: String,
    },
    Divider,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerativeCard {
    pub card_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub layout: GenerativeCardLayout,
    pub components: Vec<GenerativeComponent>,
    pub status: Option<String>,
}

impl GenerativeCard {
    pub fn sanitize_text(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    }

    /// Sanitizes text for display without double-escaping characters that are
    /// already encoded as HTML entities (e.g. from `append_streaming_delta`).
    pub fn sanitize_text_once(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let rest = &raw[i..];
            if rest.starts_with('&') {
                let known_entity = ["&amp;", "&lt;", "&gt;", "&quot;", "&#39;", "&#x27;"]
                    .iter()
                    .find(|&&ent| rest.starts_with(ent));
                if let Some(&ent) = known_entity {
                    out.push_str(ent);
                    i += ent.len();
                    continue;
                }
                out.push_str("&amp;");
                i += 1;
            } else {
                let Some(ch) = rest.chars().next() else {
                    break;
                };
                match ch {
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    '\'' => out.push_str("&#39;"),
                    other => out.push(other),
                }
                i += ch.len_utf8();
            }
        }
        out
    }

    pub fn append_streaming_delta(
        &mut self,
        component_idx: usize,
        delta: &str,
    ) -> Result<(), String> {
        let comp = self
            .components
            .get_mut(component_idx)
            .ok_or_else(|| format!("Component index {component_idx} out of bounds"))?;
        match comp {
            GenerativeComponent::Text { text, .. } => {
                text.push_str(&Self::sanitize_text(delta));
                Ok(())
            }
            _ => Err("Target component is not a Text stream target".into()),
        }
    }
}

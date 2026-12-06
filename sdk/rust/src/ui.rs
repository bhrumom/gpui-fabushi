#![forbid(unsafe_code)]

//! L1 Declarative UI (`MiniAppUiSchema`) types and ergonomic fluent builder
//! for cross-platform native GPUI, SwiftUI, Jetpack Compose, and Web/Extension cards.

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeParams {
    pub bg_color: String,
    pub secondary_bg_color: String,
    pub text_color: String,
    pub hint_color: String,
    pub button_color: String,
    pub button_text_color: String,
}

impl Default for ThemeParams {
    fn default() -> Self {
        Self {
            bg_color: "#0B0E14".to_string(),
            secondary_bg_color: "#1B263B".to_string(),
            text_color: "#E8EAF6".to_string(),
            hint_color: "#9FA8DA".to_string(),
            button_color: "#D4AF37".to_string(),
            button_text_color: "#0B0E14".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ActionButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
    #[serde(default = "default_true")]
    pub is_visible: bool,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub is_progress_visible: bool,
    #[serde(default)]
    pub action_id: String,
    #[serde(default)]
    pub sends_data: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum WidgetKind {
    #[serde(alias = "header")]
    Header,
    #[serde(alias = "badge")]
    Badge,
    #[serde(alias = "metric_card", alias = "metricCard")]
    MetricCard,
    #[default]
    #[serde(alias = "text")]
    Text,
    #[serde(alias = "text_input", alias = "textInput")]
    TextInput,
    #[serde(alias = "select")]
    Select,
    #[serde(alias = "toggle")]
    Toggle,
    #[serde(alias = "counter")]
    Counter,
    #[serde(alias = "list_item", alias = "listItem")]
    ListItem,
    #[serde(alias = "button")]
    Button,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UiWidget {
    pub id: String,
    #[serde(alias = "type", alias = "widget_type")]
    pub kind: WidgetKind,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UiSchema {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub theme: ThemeParams,
    #[serde(default)]
    pub widgets: Vec<UiWidget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_button: Option<ActionButton>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_button: Option<ActionButton>,
    #[serde(default)]
    pub back_button_visible: bool,
    #[serde(default)]
    pub settings_button_visible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copilot_suggestions: Vec<String>,
}

/// Fluent builder for L1 Declarative `UiSchema` trees.
pub struct UiSchemaBuilder {
    schema: UiSchema,
}

impl UiSchemaBuilder {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            schema: UiSchema {
                title: title.into(),
                ..UiSchema::default()
            },
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.schema.subtitle = subtitle.into();
        self
    }

    pub fn theme(mut self, theme: ThemeParams) -> Self {
        self.schema.theme = theme;
        self
    }

    pub fn header(mut self, id: impl Into<String>, label: impl Into<String>, subtitle: Option<&str>) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Header,
            label: label.into(),
            subtitle: subtitle.map(ToString::to_string),
            ..UiWidget::default()
        });
        self
    }

    pub fn badge(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        variant: Option<&str>,
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Badge,
            label: label.into(),
            value: value.into(),
            variant: variant.map(ToString::to_string),
            ..UiWidget::default()
        });
        self
    }

    pub fn metric_card(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        subtitle: Option<&str>,
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::MetricCard,
            label: label.into(),
            value: value.into(),
            subtitle: subtitle.map(ToString::to_string),
            ..UiWidget::default()
        });
        self
    }

    pub fn text(mut self, id: impl Into<String>, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Text,
            label: label.into(),
            value: value.into(),
            ..UiWidget::default()
        });
        self
    }

    pub fn text_input(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        placeholder: Option<&str>,
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::TextInput,
            label: label.into(),
            value: value.into(),
            placeholder: placeholder.map(ToString::to_string),
            ..UiWidget::default()
        });
        self
    }

    pub fn select(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        options: &[&str],
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Select,
            label: label.into(),
            value: value.into(),
            options: options.iter().map(|s| (*s).to_string()).collect(),
            ..UiWidget::default()
        });
        self
    }

    pub fn toggle(mut self, id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Toggle,
            label: label.into(),
            checked,
            ..UiWidget::default()
        });
        self
    }

    pub fn counter(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        count: i64,
        min: Option<i64>,
        max: Option<i64>,
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Counter,
            label: label.into(),
            count,
            min,
            max,
            ..UiWidget::default()
        });
        self
    }

    pub fn button(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        action_id: impl Into<String>,
    ) -> Self {
        self.schema.widgets.push(UiWidget {
            id: id.into(),
            kind: WidgetKind::Button,
            label: label.into(),
            action_id: Some(action_id.into()),
            ..UiWidget::default()
        });
        self
    }

    pub fn main_button(mut self, text: impl Into<String>, action_id: impl Into<String>) -> Self {
        self.schema.main_button = Some(ActionButton {
            text: text.into(),
            action_id: action_id.into(),
            is_visible: true,
            is_active: true,
            ..ActionButton::default()
        });
        self
    }

    pub fn secondary_button(
        mut self,
        text: impl Into<String>,
        action_id: impl Into<String>,
        sends_data: bool,
    ) -> Self {
        self.schema.secondary_button = Some(ActionButton {
            text: text.into(),
            action_id: action_id.into(),
            is_visible: true,
            is_active: true,
            sends_data,
            ..ActionButton::default()
        });
        self
    }

    pub fn copilot_suggestion(mut self, prompt: impl Into<String>) -> Self {
        self.schema.copilot_suggestions.push(prompt.into());
        self
    }

    pub fn build(self) -> UiSchema {
        self.schema
    }
}

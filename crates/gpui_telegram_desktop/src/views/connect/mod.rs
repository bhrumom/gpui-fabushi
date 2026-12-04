//! Unified GPUI Connect Provider Modal & Multi-Account Manager (`OC-F28`).
//!
//! Driven by `opencode_core::ConnectMachine` and sized with `opencode_core::DialogSize`,
//! wired directly to `gpui_telegram_client::IntegrationsClient`.

pub mod accounts;
pub mod catalog;
pub mod forms;
pub mod modal;
mod modal_accounts;
mod modal_flows;
pub mod render;
mod render_accounts;
mod render_catalog;
mod render_waiting;

#[cfg(test)]
mod tests;

pub use accounts::{
    normalize_wellknown_url_input, parse_import_input, ImportPayloadPreview, MultiAccountState,
};
pub use catalog::{
    builtin_id_to_integration_ids, builtin_id_to_primary_integration_id, catalog_hints_for,
    filter_integrations, integration_id_to_builtin_id, integration_matches_builtin,
    is_first_party_integration, is_popular_integration, is_remote_environment,
    is_remote_server_url, method_kind_badge, normalize_integration_view_list, provider_icon_key,
    provider_search_aliases, ConnectCatalogTab, ConnectModalTab, ProviderCatalogHints,
    PROVIDER_CATALOG_HINTS,
};
pub use forms::{
    evaluate_form_predicate, form_field_bool, form_field_display_string, form_value_is_present,
    form_values_from_string_map, method_requires_form, seed_form_defaults,
    string_map_from_form_values, validate_dynamic_form, visible_form_fields,
};
pub use modal::{
    ConnectInputField, ConnectModalEvent, ConnectModalOpenRequest, ConnectProviderModal,
};

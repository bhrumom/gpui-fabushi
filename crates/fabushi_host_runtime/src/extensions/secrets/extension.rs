use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::extensions::extension_ids_generated::HostExtensionId;
use crate::extensions::forever_box::forever_box_service::ForeverBoxService;

use super::secrets_service::{
    BoxSecretsApplier, BoxSecretsApplierOptions, BoxSecretsApplyError,
    BoxSecretsLog, BoxSecretsSetError, BoxSecretsStatus,
};



pub struct HostSecretsExtension {
    service: BoxSecretsApplier,
}

impl HostSecretsExtension {
    pub fn new(service: BoxSecretsApplier) -> Self {
        Self { service }
    }

    pub fn set_secrets(
        &self,
        secrets: BTreeMap<String, String>,
    ) -> Result<BoxSecretsStatus, BoxSecretsSetError> {
        self.service.set_secrets(secrets)
    }

    pub fn get_status(&self) -> BoxSecretsStatus {
        self.service.get_status()
    }

    pub fn stop(&self) {
        self.service.stop();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretsGatewayError {
    BadRequest(String),
    Internal(String),
}

fn status_json(status: BoxSecretsStatus) -> Value {
    json!({
        "keys": status.keys,
        "isApplied": status.is_applied,
        "lastAppliedAtMs": status.last_applied_at_ms,
    })
}

fn decode_secrets(args: &Value) -> Result<BTreeMap<String, String>, SecretsGatewayError> {
    let secrets = args
        .get("secrets")
        .and_then(Value::as_object)
        .ok_or_else(|| SecretsGatewayError::BadRequest(
            "setBoxSecrets requires a secrets object".into(),
        ))?;
    let mut decoded = BTreeMap::new();
    for (key, value) in secrets {
        let Some(value) = value.as_str() else {
            return Err(SecretsGatewayError::BadRequest(format!(
                "setBoxSecrets secret {key} must be a string"
            )));
        };
        decoded.insert(key.clone(), value.to_string());
    }
    Ok(decoded)
}



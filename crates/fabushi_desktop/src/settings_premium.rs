//! Settings Premium View and State Machine
//!
//! Provides the complete state machine, business logic, and UI representation
//! for Fabushi Premium membership purchase (Alipay RSA2), redeem code activation,
//! quota comparisons, and active limit multipliers.

use fabushi_client::net::http_client::{
    CreateAlipayOrderResponse, HttpClient, HttpClientError, UseRedeemCodeResponse,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Fabushi Premium feature quotas and limits
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PremiumLimits {
    pub max_channels: usize,
    pub max_pinned_dialogs: usize,
    pub max_upload_size_mb: usize,
    pub max_accounts: usize,
    pub voice_to_text: bool,
    pub star_badge: bool,
    pub doubled_limits: bool,
}

impl Default for PremiumLimits {
    fn default() -> Self {
        Self::standard()
    }
}

impl PremiumLimits {
    /// Free/Standard user limits
    pub fn standard() -> Self {
        Self {
            max_channels: 500,
            max_pinned_dialogs: 5,
            max_upload_size_mb: 2048, // 2 GB
            max_accounts: 3,
            voice_to_text: false,
            star_badge: false,
            doubled_limits: false,
        }
    }

    /// Premium member limits (2x capacity & exclusive features)
    pub fn premium() -> Self {
        Self {
            max_channels: 1000,
            max_pinned_dialogs: 10,
            max_upload_size_mb: 4096, // 4 GB
            max_accounts: 6,
            voice_to_text: true,
            star_badge: true,
            doubled_limits: true,
        }
    }
}

/// Catalog plan item
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PremiumPlanOption {
    pub id: &'static str,
    pub name: &'static str,
    pub duration_days: u32,
    pub price_cny: &'static str,
    pub monthly_equivalent: &'static str,
    pub discount_tag: Option<&'static str>,
}


/// State machine for Premium Settings UI
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PremiumViewState {
    Loading,
    FreeUser {
        selected_plan: String,
        redeem_code_input: String,
        is_submitting: bool,
        error_message: Option<String>,
    },
    Purchasing {
        order_id: String,
        payment_url: String,
        order_string: Option<String>,
        polling_active: bool,
        status_message: String,
    },
    PremiumActive {
        plan_type: String,
        days_left: u32,
        expires_at: Option<String>,
        limits: PremiumLimits,
    },
    Error(String),
}

/// Controller managing the Premium Settings view lifecycle
pub struct SettingsPremiumController {
    http_client: Arc<HttpClient>,
    token: String,
    state: PremiumViewState,
}

impl SettingsPremiumController {
    pub fn new(http_client: Arc<HttpClient>, token: String) -> Self {
        Self {
            http_client,
            token,
            state: PremiumViewState::Loading,
        }
    }

    pub fn state(&self) -> &PremiumViewState {
        &self.state
    }

    pub fn set_state(&mut self, state: PremiumViewState) {
        self.state = state;
    }


    /// Selects a subscription plan
    pub fn select_plan(&mut self, plan_id: &str) {
        if let PremiumViewState::FreeUser { selected_plan, .. } = &mut self.state {
            *selected_plan = plan_id.to_string();
        }
    }


    /// Submits a redeem code for instant activation
    pub async fn submit_redeem_code(&mut self) -> Result<UseRedeemCodeResponse, HttpClientError> {
        let code = match &self.state {
            PremiumViewState::FreeUser { redeem_code_input, .. } => redeem_code_input.clone(),
            _ => {
                return Err(HttpClientError::Api {
                    status: 400,
                    message: "Invalid state for redeem code submission".into(),
                });
            }
        };

        if code.len() < 8 || code.len() > 64 {
            let msg = "Redeem code must be between 8 and 64 characters".to_string();
            if let PremiumViewState::FreeUser { error_message, .. } = &mut self.state {
                *error_message = Some(msg.clone());
            }
            return Err(HttpClientError::Api {
                status: 400,
                message: msg,
            });
        }

        if let PremiumViewState::FreeUser { is_submitting, .. } = &mut self.state {
            *is_submitting = true;
        }

        match self.http_client.use_redeem_code(&self.token, &code).await {
            Ok(resp) => {
                // Immediately transition to active
                self.state = PremiumViewState::PremiumActive {
                    plan_type: resp.plan.clone(),
                    days_left: resp.duration_days,
                    expires_at: chrono::DateTime::from_timestamp_millis(resp.expires_at)
                        .map(|dt| dt.to_rfc3339()),
                    limits: PremiumLimits::premium(),
                };
                Ok(resp)
            }
            Err(e) => {
                let msg = e.to_string();
                if let PremiumViewState::FreeUser { is_submitting, error_message, .. } = &mut self.state {
                    *is_submitting = false;
                    *error_message = Some(msg);
                }
                Err(e)
            }
        }
    }




}

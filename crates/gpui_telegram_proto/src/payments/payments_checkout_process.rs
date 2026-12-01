//! Telegram Desktop 1:1 Parity Submodule: `PaymentsCheckoutProcess`
//! Subsystem: `payments` | Feature ID: `CAP-06`
//! Upstream Sources: `Telegram/SourceFiles/payments/payments_checkout_process.cpp`, `Telegram/SourceFiles/payments/payments_checkout_process.h`

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CardField {
    #[default]
    Number,
    ExpireDate,
    Cvc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InformationField {
    #[default]
    Name,
    Phone,
    Email,
    ShippingAddress,
}

pub type InfoField = InformationField;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Payment,
    Receipt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CheckoutResult {
    #[default]
    Paid,
    Pending,
    Cancelled,
    Failed,
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SubmitState {
    #[default]
    None,
    Validating,
    Validated,
    Finishing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CloudPasswordState {
    #[default]
    Initial,
    Active,
    Pending,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Error {
    pub code: i32,
    pub description: String,
    pub message: String,
    pub parameter: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Field {
    pub name: String,
    pub title: String,
    pub value: String,
    pub is_required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Form {
    pub form_id: u64,
    pub title: String,
    pub description: String,
    pub invoice: String,
    pub can_save_credentials: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FormUpdate {
    pub form_id: u64,
    pub total_amount: i64,
    pub currency: String,
    pub shipping_options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GenericBox {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HistoryItem {
    pub peer_id: i64,
    pub msg_id: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct InvoiceCredits {
    pub credits: u64,
    pub amount: u64,
    pub currency: String,
    pub random_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Panel {
    pub is_open: bool,
    pub mode: Mode,
    pub submit_state: SubmitState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PasscodeBox {
    pub is_prompting: bool,
    pub has_recovery: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Session {
    pub session_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PaidInvoice {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionProcesses {
    pub by_item: HashMap<String, PaymentsCheckoutProcess>,
    pub by_slug: HashMap<String, PaymentsCheckoutProcess>,
    pub by_random_id: HashMap<u64, PaymentsCheckoutProcess>,
    pub payment_started_by_item: HashMap<String, PaidInvoice>,
    pub payment_started_by_slug: HashMap<String, PaidInvoice>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaymentsCheckoutProcess {
    pub is_enabled: bool,
    pub mode: Mode,
    pub submit_state: SubmitState,
    pub result: Option<CheckoutResult>,
    pub invoice_id: String,
    pub form: Option<Form>,
    pub error: Option<Error>,
    pub updated_at: i64,
    #[serde(default)]
    pub base_amount: i64,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub available_shipping_options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_shipping_option: Option<String>,
    #[serde(default)]
    pub shipping_prices: HashMap<String, i64>,
    #[serde(default)]
    pub tip_amount: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tip_amount: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_information_error: Option<(InformationField, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_card_error: Option<(CardField, String)>,
    #[serde(default)]
    pub payment_method_edited: bool,
}

impl Default for PaymentsCheckoutProcess {
    fn default() -> Self {
        Self {
            is_enabled: true,
            mode: Mode::Payment,
            submit_state: SubmitState::None,
            result: None,
            invoice_id: String::new(),
            form: None,
            error: None,
            updated_at: chrono::Utc::now().timestamp(),
            base_amount: 0,
            currency: String::new(),
            available_shipping_options: Vec::new(),
            selected_shipping_option: None,
            shipping_prices: HashMap::new(),
            tip_amount: 0,
            max_tip_amount: None,
            active_information_error: None,
            active_card_error: None,
            payment_method_edited: false,
        }
    }
}

impl PaymentsCheckoutProcess {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_invoice(invoice_id: impl Into<String>, mode: Mode) -> Self {
        Self {
            invoice_id: invoice_id.into(),
            mode,
            ..Self::default()
        }
    }

    pub fn is_active(&self) -> bool {
        self.is_enabled && self.result.is_none()
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.is_enabled = enabled;
        self.updated_at = chrono::Utc::now().timestamp();
    }

    pub fn start(&mut self) -> Result<(), &'static str> {
        self.is_enabled = true;
        self.submit_state = SubmitState::None;
        self.result = None;
        self.error = None;
        self.active_information_error = None;
        self.active_card_error = None;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn clear_all(&mut self) -> Result<(), &'static str> {
        self.submit_state = SubmitState::None;
        self.result = None;
        self.form = None;
        self.error = None;
        self.base_amount = 0;
        self.currency.clear();
        self.available_shipping_options.clear();
        self.selected_shipping_option = None;
        self.shipping_prices.clear();
        self.tip_amount = 0;
        self.max_tip_amount = None;
        self.active_information_error = None;
        self.active_card_error = None;
        self.payment_method_edited = false;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn invoice_paid(&mut self) -> Result<CheckoutResult, &'static str> {
        self.submit_state = SubmitState::Finishing;
        self.result = Some(CheckoutResult::Paid);
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(CheckoutResult::Paid)
    }

    pub fn register_payment_start(&mut self) -> Result<(), &'static str> {
        if self.mode == Mode::Receipt {
            return Err("Cannot start payment in receipt mode");
        }
        if self.result == Some(CheckoutResult::Paid) {
            return Err("Invoice is already paid");
        }
        self.submit_state = SubmitState::Validating;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn unregister_payment_start(&mut self) -> Result<(), &'static str> {
        self.submit_state = SubmitState::None;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn close(&mut self) -> Result<(), &'static str> {
        self.is_enabled = false;
        if self.result.is_none() {
            self.result = Some(CheckoutResult::Cancelled);
        }
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn close_and_reactivate(&mut self, result: CheckoutResult) {
        self.result = Some(result);
        self.is_enabled = false;
        self.updated_at = chrono::Utc::now().timestamp();
    }

    pub fn handle_form_update(&mut self, update: FormUpdate) -> Result<(), &'static str> {
        if update.total_amount < 0 {
            return Err("total_amount cannot be negative");
        }
        let currency_trimmed = update.currency.trim();
        if currency_trimmed.is_empty() {
            return Err("currency cannot be empty");
        }
        if let Some(ref mut form) = self.form {
            form.form_id = update.form_id;
        }
        self.base_amount = update.total_amount;
        self.currency = currency_trimmed.to_ascii_uppercase();
        self.available_shipping_options = update.shipping_options;
        if let Some(ref chosen) = self.selected_shipping_option {
            if !self.available_shipping_options.is_empty()
                && !self.available_shipping_options.iter().any(|o| o == chosen)
            {
                self.selected_shipping_option = None;
            }
        }
        self.error = None;
        self.submit_state = SubmitState::Validated;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn handle_error(&mut self, error: Error) -> Result<(), &'static str> {
        self.error = Some(error);
        self.submit_state = SubmitState::None;
        self.result = Some(CheckoutResult::Failed);
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn register_shipping_price(
        &mut self,
        option_id: impl Into<String>,
        price: i64,
    ) -> Result<(), &'static str> {
        let id = option_id.into();
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err("Shipping option id cannot be empty");
        }
        if price < 0 {
            return Err("Shipping price cannot be negative");
        }
        self.shipping_prices.insert(trimmed.to_string(), price);
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn choose_shipping_option(&mut self, option_id: &str) -> Result<(), &'static str> {
        if !self.is_active() {
            return Err("Checkout process is not active");
        }
        if self.mode == Mode::Receipt {
            return Err("Cannot choose shipping option in receipt mode");
        }
        let trimmed = option_id.trim();
        if trimmed.is_empty() {
            return Err("Shipping option id cannot be empty");
        }
        if !self.available_shipping_options.is_empty()
            && !self
                .available_shipping_options
                .iter()
                .any(|o| o == trimmed)
        {
            return Err("Unknown shipping option");
        }
        self.selected_shipping_option = Some(trimmed.to_string());
        self.active_information_error = None;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn choose_tips(&mut self, tip_amount: i64) -> Result<(), &'static str> {
        if !self.is_active() {
            return Err("Checkout process is not active");
        }
        if self.mode == Mode::Receipt {
            return Err("Cannot choose tips in receipt mode");
        }
        if tip_amount < 0 {
            return Err("Tip amount cannot be negative");
        }
        if let Some(max_tip) = self.max_tip_amount {
            if tip_amount > max_tip {
                return Err("Tip amount exceeds maximum allowed");
            }
        }
        self.tip_amount = tip_amount;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }

    pub fn total_amount(&self) -> i64 {
        let ship = self
            .selected_shipping_option
            .as_deref()
            .and_then(|id| self.shipping_prices.get(id).copied())
            .unwrap_or(0)
            .max(0);
        self.base_amount
            .saturating_add(ship)
            .saturating_add(self.tip_amount)
    }

    pub fn show_information_error(
        &mut self,
        field: InformationField,
        message: impl Into<String>,
    ) {
        self.active_information_error = Some((field, message.into()));
        self.submit_state = SubmitState::None;
        self.updated_at = chrono::Utc::now().timestamp();
    }

    pub fn show_card_error(&mut self, field: CardField, message: impl Into<String>) {
        self.active_card_error = Some((field, message.into()));
        self.submit_state = SubmitState::None;
        self.updated_at = chrono::Utc::now().timestamp();
    }

    pub fn edit_payment_method(&mut self) -> Result<(), &'static str> {
        if self.result == Some(CheckoutResult::Paid) {
            return Err("Cannot edit payment method after invoice is paid");
        }
        self.active_card_error = None;
        self.submit_state = SubmitState::None;
        self.payment_method_edited = true;
        self.updated_at = chrono::Utc::now().timestamp();
        Ok(())
    }
}

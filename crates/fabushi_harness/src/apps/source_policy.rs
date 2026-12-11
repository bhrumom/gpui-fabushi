#![forbid(unsafe_code)]

//! Machine-readable plugin source protection, SPDX license classification, AI read/derive
//! policy resolution (`manifest.sourcePolicy`), and commercial monetization contracts
//! (`manifest.monetization`) for `fabushi.app/v1`.
//!
//! Fail-closed invariants:
//! - Any manifest omitting `sourcePolicy` derives its effective policy from `listing.allowRemix`:
//!   - `allowRemix == true`  -> `Open` (`allow_ai_read = true`, `allow_ai_derive = true`)
//!   - `allowRemix == false` -> `Closed` (`allow_ai_read = false`, `allow_ai_derive = false`)
//! - `visibility == Closed` cannot claim `allowAiRead = true` or `allowAiDerive = true`.
//! - `allowAiDerive = true` always requires `allowAiRead = true` and `visibility == Open`.
//! - Paid models (`oneTime` / `subscription`) validate positive price, supported currency, and
//!   bounded offline entitlement lease TTLs (`1 hour ..= 30 days`).

use fabushi_subscription::miniapp_entitlement::{
    MAX_ENTITLEMENT_LEASE_SECS, MIN_ENTITLEMENT_LEASE_SECS,
};
use fabushi_subscription::miniapp_payments::normalize_payment_currency;
use serde::{Deserialize, Serialize};

use super::manifest::{FabushiAppManifestV1, ManifestError};

fn default_true() -> bool {
    true
}

/// Machine-readable source-code visibility posture declared in `manifest.sourcePolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceVisibility {
    /// Closed / proprietary source: installed files are protected from AI inspection & derivation.
    #[default]
    Closed,
    /// Inspection permitted for auditing/learning, but AI/human derivation/cloning is forbidden.
    InspectOnly,
    /// Open for inspection and Remix/derivative creation subject to license & attribution.
    Open,
}

impl AppSourceVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::InspectOnly => "inspectOnly",
            Self::Open => "open",
        }
    }
}

/// Machine-readable source protection & AI access policy (`manifest.sourcePolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSourcePolicySpec {
    #[serde(default)]
    pub visibility: AppSourceVisibility,
    #[serde(default)]
    pub allow_ai_read: bool,
    #[serde(default)]
    pub allow_ai_derive: bool,
    #[serde(default = "default_true")]
    pub require_attribution: bool,
}

impl Default for AppSourcePolicySpec {
    fn default() -> Self {
        Self {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            require_attribution: true,
        }
    }
}

impl AppSourcePolicySpec {
    /// Preset for proprietary / closed-source apps blocking AI reading and derivation.
    pub const fn closed_proprietary() -> Self {
        Self {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            require_attribution: true,
        }
    }

    /// Preset for source-available apps permitting read-only auditing without cloning/derivation.
    pub const fn inspect_only() -> Self {
        Self {
            visibility: AppSourceVisibility::InspectOnly,
            allow_ai_read: true,
            allow_ai_derive: false,
            require_attribution: true,
        }
    }

    /// Preset for open-source remixable apps permitting AI reading, Remix, and attribution.
    pub const fn open_remixable() -> Self {
        Self {
            visibility: AppSourceVisibility::Open,
            allow_ai_read: true,
            allow_ai_derive: true,
            require_attribution: true,
        }
    }
}

/// Commercial pricing model declared by a Fabushi MiniApp (`manifest.monetization.pricingModel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppPricingModel {
    #[default]
    Free,
    OneTime,
    Subscription,
    Freemium,
}

impl AppPricingModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::OneTime => "oneTime",
            Self::Subscription => "subscription",
            Self::Freemium => "freemium",
        }
    }

    pub const fn is_paid_upfront(self) -> bool {
        matches!(self, Self::OneTime | Self::Subscription)
    }
}

/// Monetization, gated-download, and offline entitlement-lease contract (`manifest.monetization`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppMonetizationSpec {
    #[serde(default)]
    pub pricing_model: AppPricingModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_minor: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_period_secs: Option<i64>,
    #[serde(default)]
    pub require_entitlement_for_download: bool,
    #[serde(default)]
    pub require_entitlement_for_launch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entitlement_lease_secs: Option<i64>,
}

/// Authoritative fail-closed effective source policy resolved for an installed or store app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveAppSourcePolicy {
    pub visibility: AppSourceVisibility,
    pub allow_ai_read: bool,
    pub allow_ai_derive: bool,
    pub allow_remix: bool,
    pub require_attribution: bool,
    pub license: String,
    pub explicit: bool,
}

/// Well-known permissive open-source SPDX identifiers that permit derivative works with attribution.
pub const PERMISSIVE_SPDX_LICENSES: &[&str] = &[
    "MIT",
    "MIT-0",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "0BSD",
    "Unlicense",
    "CC0-1.0",
    "MPL-2.0",
    "Zlib",
    "BSL-1.0",
];

/// Returns `true` when `raw` matches a recognized permissive SPDX identifier (case-insensitive).
pub fn is_permissive_spdx_license(raw: &str) -> bool {
    let trimmed = raw.trim();
    PERMISSIVE_SPDX_LICENSES
        .iter()
        .any(|id| id.eq_ignore_ascii_case(trimmed))
}

/// Returns `true` when `raw` explicitly indicates a proprietary / non-open-source license.
pub fn is_proprietary_license(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "proprietary"
        || lower == "unlicensed"
        || lower == "all-rights-reserved"
        || lower == "commercial"
        || lower.starts_with("licenseref-proprietary")
        || lower.starts_with("licenseref-commercial")
}

/// Resolves the fail-closed effective source & AI access policy for `manifest`.
pub fn resolve_effective_source_policy(manifest: &FabushiAppManifestV1) -> EffectiveAppSourcePolicy {
    let listing_allow_remix = manifest.listing.as_ref().is_some_and(|l| l.allow_remix);
    let license = manifest
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("LicenseRef-Proprietary")
        .to_string();

    if let Some(sp) = &manifest.source_policy {
        let allow_ai_read = sp.visibility != AppSourceVisibility::Closed && sp.allow_ai_read;
        let allow_ai_derive =
            sp.visibility == AppSourceVisibility::Open && allow_ai_read && sp.allow_ai_derive;
        return EffectiveAppSourcePolicy {
            visibility: sp.visibility,
            allow_ai_read,
            allow_ai_derive,
            allow_remix: listing_allow_remix && allow_ai_derive,
            require_attribution: sp.require_attribution,
            license,
            explicit: true,
        };
    }

    // Legacy manifests without explicit `sourcePolicy`: strictly derive from `listing.allowRemix`.
    // Default (fail-closed) is Closed / no AI read / no AI derive.
    if listing_allow_remix && !is_proprietary_license(&license) {
        EffectiveAppSourcePolicy {
            visibility: AppSourceVisibility::Open,
            allow_ai_read: true,
            allow_ai_derive: true,
            allow_remix: true,
            require_attribution: true,
            license,
            explicit: false,
        }
    } else {
        EffectiveAppSourcePolicy {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            allow_remix: false,
            require_attribution: true,
            license,
            explicit: false,
        }
    }
}

/// Returns `true` when downloading the `.fapp` / `.zip` archive requires a verified entitlement.
pub fn requires_entitlement_for_download(manifest: &FabushiAppManifestV1) -> bool {
    manifest.monetization.as_ref().is_some_and(|m| {
        m.require_entitlement_for_download || m.pricing_model.is_paid_upfront()
    })
}

/// Returns `true` when launching the installed app requires a valid ES256 signed offline lease.
pub fn requires_entitlement_for_launch(manifest: &FabushiAppManifestV1) -> bool {
    manifest.monetization.as_ref().is_some_and(|m| {
        m.require_entitlement_for_launch || m.pricing_model.is_paid_upfront()
    })
}

/// Validates optional `manifest.sourcePolicy` and `manifest.monetization` consistency rules.
pub fn validate_source_policy_and_monetization(
    manifest: &FabushiAppManifestV1,
) -> Result<(), ManifestError> {
    if let Some(sp) = &manifest.source_policy {
        match sp.visibility {
            AppSourceVisibility::Closed => {
                if sp.allow_ai_read || sp.allow_ai_derive {
                    return Err(ManifestError::InvalidListing {
                        field: "sourcePolicy",
                        reason: "visibility `closed` cannot enable allowAiRead or allowAiDerive"
                            .to_string(),
                    });
                }
            }
            AppSourceVisibility::InspectOnly => {
                if sp.allow_ai_derive {
                    return Err(ManifestError::InvalidListing {
                        field: "sourcePolicy",
                        reason: "visibility `inspectOnly` cannot enable allowAiDerive".to_string(),
                    });
                }
            }
            AppSourceVisibility::Open => {
                if sp.allow_ai_derive && !sp.allow_ai_read {
                    return Err(ManifestError::InvalidListing {
                        field: "sourcePolicy",
                        reason: "allowAiDerive requires allowAiRead to be true".to_string(),
                    });
                }
            }
        }
        if sp.allow_ai_derive {
            if let Some(lic) = manifest.license.as_deref() {
                if is_proprietary_license(lic) {
                    return Err(ManifestError::InvalidListing {
                        field: "sourcePolicy",
                        reason: format!(
                            "proprietary license `{lic}` conflicts with allowAiDerive=true; use a permissive SPDX license (e.g. MIT, Apache-2.0) or disable allowAiDerive"
                        ),
                    });
                }
            }
        }
    }

    if let Some(mon) = &manifest.monetization {
        if let Some(price) = mon.price_minor {
            if price < 0 {
                return Err(ManifestError::InvalidListing {
                    field: "monetization.priceMinor",
                    reason: "priceMinor must be non-negative".to_string(),
                });
            }
            if mon.pricing_model.is_paid_upfront() && price == 0 {
                return Err(ManifestError::InvalidListing {
                    field: "monetization.priceMinor",
                    reason: "oneTime / subscription apps must declare a positive priceMinor"
                        .to_string(),
                });
            }
        }
        if let Some(cur) = mon.currency.as_deref() {
            normalize_payment_currency(cur).map_err(|e| ManifestError::InvalidListing {
                field: "monetization.currency",
                reason: e.to_string(),
            })?;
        }
        if mon.pricing_model == AppPricingModel::Subscription {
            if let Some(period) = mon.subscription_period_secs {
                if period < 86_400 {
                    return Err(ManifestError::InvalidListing {
                        field: "monetization.subscriptionPeriodSecs",
                        reason: "subscriptionPeriodSecs must be at least 86400 (1 day)".to_string(),
                    });
                }
            }
        }
        if let Some(lease) = mon.entitlement_lease_secs {
            if !(MIN_ENTITLEMENT_LEASE_SECS..=MAX_ENTITLEMENT_LEASE_SECS).contains(&lease) {
                return Err(ManifestError::InvalidListing {
                    field: "monetization.entitlementLeaseSecs",
                    reason: format!(
                        "entitlementLeaseSecs must be within {MIN_ENTITLEMENT_LEASE_SECS}..={MAX_ENTITLEMENT_LEASE_SECS}"
                    ),
                });
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::manifest::AppStoreListingSpec;

    #[test]
    fn legacy_manifest_defaults_fail_closed_unless_allow_remix_and_non_proprietary() {
        let mut m = FabushiAppManifestV1::default();
        m.id = "com.example.tool".into();
        m.slug = "tool".into();
        m.name = "Tool".into();
        m.license = Some("Apache-2.0".into());
        // No listing / allowRemix=false -> fail-closed
        let eff = resolve_effective_source_policy(&m);
        assert_eq!(eff.visibility, AppSourceVisibility::Closed);
        assert!(!eff.allow_ai_read);
        assert!(!eff.allow_ai_derive);

        // Enabling allowRemix with MIT opens read & derive
        m.license = Some("MIT".into());
        m.listing = Some(AppStoreListingSpec {
            allow_remix: true,
            ..Default::default()
        });
        let eff_open = resolve_effective_source_policy(&m);
        assert_eq!(eff_open.visibility, AppSourceVisibility::Open);
        assert!(eff_open.allow_ai_read);
        assert!(eff_open.allow_ai_derive);

        // Proprietary license stays closed even if legacy allowRemix flag was flipped
        m.license = Some("LicenseRef-Proprietary".into());
        let eff_prop = resolve_effective_source_policy(&m);
        assert!(!eff_prop.allow_ai_read);
        assert!(!eff_prop.allow_ai_derive);
    }

    #[test]
    fn validates_inconsistent_source_policy_and_monetization() {
        let mut m = FabushiAppManifestV1::default();
        m.source_policy = Some(AppSourcePolicySpec {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: true,
            allow_ai_derive: false,
            require_attribution: true,
        });
        assert!(validate_source_policy_and_monetization(&m).is_err());

        m.source_policy = Some(AppSourcePolicySpec::open_remixable());
        m.license = Some("LicenseRef-Proprietary".into());
        assert!(validate_source_policy_and_monetization(&m).is_err());

        m.license = Some("MIT".into());
        assert!(validate_source_policy_and_monetization(&m).is_ok());

        m.monetization = Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::OneTime,
            price_minor: Some(0),
            currency: Some("USD".into()),
            ..Default::default()
        });
        assert!(validate_source_policy_and_monetization(&m).is_err());

        m.monetization = Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::Subscription,
            price_minor: Some(999),
            currency: Some("USD".into()),
            subscription_period_secs: Some(30 * 86_400),
            require_entitlement_for_download: true,
            require_entitlement_for_launch: true,
            entitlement_lease_secs: Some(14 * 86_400),
        });
        assert!(validate_source_policy_and_monetization(&m).is_ok());
        assert!(requires_entitlement_for_download(&m));
        assert!(requires_entitlement_for_launch(&m));
    }
}

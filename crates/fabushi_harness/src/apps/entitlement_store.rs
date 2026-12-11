#![forbid(unsafe_code)]

//! Host-side verified offline entitlement lease store (`FabushiEntitlementStore`) anchored at
//! `~/.fabushi/apps/entitlements.json` with atomic `0600` persistence.
//!
//! Security invariants:
//! - Every entitlement lease stored or returned MUST pass ES256 JWS signature, audience (`app_id`),
//!   subject (`openid`), optional `device_id`, and expiry verification against the pinned platform
//!   [`JwksDocument`].
//! - Never accepts unsigned claims or LLM-supplied entitlement booleans.
//! - Fails closed (`EntitlementError::EntitlementRequired`) when a paid app requiring launch
//!   entitlement lacks a valid, unexpired offline lease.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use fabushi_subscription::actor_jwt::JwksDocument;
use fabushi_subscription::miniapp_entitlement::{
    MiniAppEntitlementClaims, verify_miniapp_entitlement_token,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::manifest::{AppTrustTier, FabushiAppManifestV1};
use super::source_policy::requires_entitlement_for_launch;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

const ENTITLEMENTS_FILE_NAME: &str = "entitlements.json";
const ENTITLEMENT_STORE_SCHEMA_V1: u32 = 1;

/// Structured errors emitted by [`FabushiEntitlementStore`].
#[derive(Debug, Error)]
pub enum EntitlementError {
    #[error("platform JWKS is not pinned locally; online refresh required to verify entitlement")]
    JwksUnavailable,
    #[error("entitlement required to launch paid app `{app_id}`: {reason}")]
    EntitlementRequired { app_id: String, reason: String },
    #[error("entitlement token verification failed: {0}")]
    VerificationFailed(String),
    #[error("entitlement store serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("entitlement store I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Persisted ES256-signed entitlement lease entry stored per `(app_id, sub)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEntitlementLease {
    pub app_id: String,
    pub sub: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub token: String,
    pub stored_at_secs: i64,
    pub expires_at_secs: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntitlementStoreFile {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jwks: Option<JwksDocument>,
    /// Keyed by `app_id` -> latest verified lease for this host profile.
    #[serde(default)]
    leases: BTreeMap<String, StoredEntitlementLease>,
}

/// Thread-safe, atomic-`0600` local store for platform ES256 MiniApp offline entitlement leases.
pub struct FabushiEntitlementStore {
    store_path: PathBuf,
    state: Mutex<EntitlementStoreFile>,
}

impl FabushiEntitlementStore {
    /// Opens the canonical `~/.fabushi/apps/entitlements.json` store.
    pub fn open_default() -> Result<Self, EntitlementError> {
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "could not resolve user home directory for ~/.fabushi/apps/entitlements.json",
            )
        })?;
        Self::open(paths.primary_file_for_write("apps"))
    }

    /// Opens or initializes an entitlement store inside `apps_root`.
    pub fn open(apps_root: impl Into<PathBuf>) -> Result<Self, EntitlementError> {
        let root = apps_root.into();
        fs::create_dir_all(&root)?;
        let store_path = root.join(ENTITLEMENTS_FILE_NAME);
        let state = if store_path.is_file() {
            let raw = fs::read(&store_path)?;
            serde_json::from_slice::<EntitlementStoreFile>(&raw)?
        } else {
            EntitlementStoreFile {
                schema_version: ENTITLEMENT_STORE_SCHEMA_V1,
                jwks: None,
                leases: BTreeMap::new(),
            }
        };
        Ok(Self {
            store_path,
            state: Mutex::new(state),
        })
    }

    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    /// Pins/updates the platform ES256 [`JwksDocument`] used for offline verification.
    pub fn upsert_jwks(&self, jwks: JwksDocument) -> Result<(), EntitlementError> {
        if jwks.keys.is_empty() {
            return Err(EntitlementError::VerificationFailed(
                "refusing to pin empty JWKS document".to_string(),
            ));
        }
        let mut guard = self.state.lock();
        guard.schema_version = ENTITLEMENT_STORE_SCHEMA_V1;
        guard.jwks = Some(jwks);
        self.persist_locked(&guard)
    }

    /// Returns a clone of the currently pinned [`JwksDocument`], if available.
    pub fn jwks(&self) -> Option<JwksDocument> {
        self.state.lock().jwks.clone()
    }

    /// Cryptographically verifies `token` against the pinned JWKS and persists it atomically.
    pub fn store_verified_lease(
        &self,
        token: &str,
        expected_issuer: Option<&str>,
        expected_app_id: &str,
        expected_sub: Option<&str>,
        expected_device_id: Option<&str>,
        now_secs: i64,
    ) -> Result<MiniAppEntitlementClaims, EntitlementError> {
        let mut guard = self.state.lock();
        let jwks = guard
            .jwks
            .as_ref()
            .ok_or(EntitlementError::JwksUnavailable)?;
        let claims = verify_miniapp_entitlement_token(
            jwks,
            token,
            expected_issuer,
            expected_app_id,
            expected_sub,
            expected_device_id,
            now_secs,
        )
        .map_err(|e| EntitlementError::VerificationFailed(e.to_string()))?;

        guard.schema_version = ENTITLEMENT_STORE_SCHEMA_V1;
        guard.leases.insert(
            claims.aud.clone(),
            StoredEntitlementLease {
                app_id: claims.aud.clone(),
                sub: claims.sub.clone(),
                device_id: claims.device_id.clone(),
                token: token.trim().to_string(),
                stored_at_secs: now_secs,
                expires_at_secs: claims.exp,
            },
        );
        self.persist_locked(&guard)?;
        Ok(claims)
    }

    /// Verifies the cached offline entitlement lease for `app_id` against the pinned JWKS.
    pub fn verify_cached_entitlement(
        &self,
        app_id: &str,
        expected_issuer: Option<&str>,
        expected_sub: Option<&str>,
        expected_device_id: Option<&str>,
        now_secs: i64,
    ) -> Result<MiniAppEntitlementClaims, EntitlementError> {
        let guard = self.state.lock();
        let jwks = guard
            .jwks
            .as_ref()
            .ok_or(EntitlementError::JwksUnavailable)?;
        let lease = guard
            .leases
            .get(app_id)
            .ok_or_else(|| EntitlementError::EntitlementRequired {
                app_id: app_id.to_string(),
                reason: "no cached entitlement lease found".to_string(),
            })?;
        verify_miniapp_entitlement_token(
            jwks,
            &lease.token,
            expected_issuer,
            app_id,
            expected_sub,
            expected_device_id,
            now_secs,
        )
        .map_err(|e| EntitlementError::EntitlementRequired {
            app_id: app_id.to_string(),
            reason: e.to_string(),
        })
    }

    /// Enforces launch-time entitlement verification for paid apps declaring
    /// `monetization.requireEntitlementForLaunch = true` (or `oneTime` / `subscription`).
    ///
    /// Returns:
    /// - `Ok(None)` when the app is free, ungated, or `localDev` sideload.
    /// - `Ok(Some(claims))` when a valid offline ES256 lease satisfies the launch gate.
    /// - `Err(EntitlementError::EntitlementRequired)` (fail-closed) when missing/expired/invalid.
    pub fn check_launch_entitlement(
        &self,
        manifest: &FabushiAppManifestV1,
        expected_issuer: Option<&str>,
        expected_sub: Option<&str>,
        expected_device_id: Option<&str>,
        now_secs: i64,
    ) -> Result<Option<MiniAppEntitlementClaims>, EntitlementError> {
        if manifest.trust_tier == AppTrustTier::LocalDev
            || !requires_entitlement_for_launch(manifest)
        {
            return Ok(None);
        }
        let claims = self.verify_cached_entitlement(
            &manifest.id,
            expected_issuer,
            expected_sub,
            expected_device_id,
            now_secs,
        )?;
        Ok(Some(claims))
    }

    /// Removes any locally cached entitlement lease for `app_id`.
    pub fn revoke_local_lease(&self, app_id: &str) -> Result<bool, EntitlementError> {
        let mut guard = self.state.lock();
        let removed = guard.leases.remove(app_id).is_some();
        if removed {
            self.persist_locked(&guard)?;
        }
        Ok(removed)
    }

    /// Convenience helper using current UTC wall clock.
    pub fn now_secs() -> i64 {
        Utc::now().timestamp()
    }

    fn persist_locked(&self, file: &EntitlementStoreFile) -> Result<(), EntitlementError> {
        let bytes = serde_json::to_vec_pretty(file)?;
        write_file_atomic(&self.store_path, &bytes, true)?;
        Ok(())
    }
}

impl super::runtime::HostBridgeDispatcher {
    /// Checks launch-time entitlement for `app_id` against the attached [`FabushiEntitlementStore`].
    pub fn check_app_launch_entitlement(
        &self,
        app_id: &str,
        expected_issuer: Option<&str>,
        expected_sub: Option<&str>,
        expected_device_id: Option<&str>,
    ) -> Result<Option<MiniAppEntitlementClaims>, EntitlementError> {
        let Some(rec) = self.installer.get_installed_arc(app_id) else {
            return Err(EntitlementError::EntitlementRequired {
                app_id: app_id.to_string(),
                reason: "app is not installed".to_string(),
            });
        };
        if !requires_entitlement_for_launch(&rec.manifest)
            || rec.manifest.trust_tier == AppTrustTier::LocalDev
        {
            return Ok(None);
        }
        let store = self
            .get_entitlement_store()
            .ok_or(EntitlementError::JwksUnavailable)?;
        store.check_launch_entitlement(
            &rec.manifest,
            expected_issuer,
            expected_sub,
            expected_device_id,
            FabushiEntitlementStore::now_secs(),
        )
    }

    pub(super) async fn handle_payment_get_entitlement(
        &self,
        req: &super::runtime_types::HostBridgeRequest,
        rec: &super::installer::InstalledAppRecord,
        cap_token: &crate::security::capability::CapabilityToken,
        params: &serde_json::Value,
    ) -> super::runtime_types::HostBridgeResponse {
        use serde_json::{Value, json};
        use super::runtime_types::{
            HostBridgeResponse, RPC_ERR_CAPABILITY_UNSUPPORTED, RPC_ERR_INVALID_PARAMS,
            RPC_ERR_OFFLINE_UNAVAILABLE,
        };

        if let Some(err) = super::runtime_handlers::require_cap(req, cap_token, "payments") {
            return err;
        }
        let device_id = match params.get("deviceId") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() > 128
                    || !trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                {
                    return HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_INVALID_PARAMS,
                        "INVALID_PARAMS",
                        "`deviceId` must be <= 128 chars `[A-Za-z0-9_.-]`",
                        None,
                    );
                } else {
                    Some(trimmed.to_string())
                }
            }
            Some(_) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    "`deviceId` must be a string",
                    None,
                );
            }
        };

        if !self.is_offline_mode() {
            if let Some(delegate) = self.get_auth_payment_delegate() {
                match delegate.get_entitlement(&req.app_id, device_id.as_deref()).await {
                    Ok(val) => {
                        if let Some(store) = self.get_entitlement_store() {
                            if val.get("entitled").and_then(Value::as_bool) == Some(false) {
                                let _ = store.revoke_local_lease(&req.app_id);
                            } else if let Some(tok) = val
                                .get("entitlementToken")
                                .or_else(|| val.get("entitlement_token"))
                                .and_then(Value::as_str)
                            {
                                let _ = store.store_verified_lease(
                                    tok,
                                    None,
                                    &req.app_id,
                                    None,
                                    device_id.as_deref(),
                                    FabushiEntitlementStore::now_secs(),
                                );
                            }
                        }
                        return HostBridgeResponse::ok(&req.id, val);
                    }
                    Err(err)
                        if err.kind != "OFFLINE_UNAVAILABLE"
                            && err.kind != "CAPABILITY_UNSUPPORTED" =>
                    {
                        return err.into_bridge_response(&req.id);
                    }
                    Err(_) => {}
                }
            }
        }

        if let Some(store) = self.get_entitlement_store() {
            let now = FabushiEntitlementStore::now_secs();
            match store.verify_cached_entitlement(&req.app_id, None, None, device_id.as_deref(), now) {
                Ok(claims) => {
                    return HostBridgeResponse::ok(
                        &req.id,
                        json!({
                            "appId": claims.aud,
                            "entitled": true,
                            "entitlementKind": claims.entitlement_kind.as_str(),
                            "openId": claims.sub,
                            "planId": claims.plan_id,
                            "orderId": claims.order_id,
                            "deviceId": claims.device_id,
                            "issuedAt": claims.iat,
                            "expiresAt": claims.exp,
                            "subscriptionExpiresAt": claims.subscription_expires_at,
                            "offlineVerified": true,
                        }),
                    );
                }
                Err(_) if !requires_entitlement_for_launch(&rec.manifest) => {
                    return HostBridgeResponse::ok(
                        &req.id,
                        json!({
                            "appId": req.app_id,
                            "entitled": true,
                            "entitlementKind": "free",
                            "offlineVerified": true,
                        }),
                    );
                }
                Err(err) => {
                    return HostBridgeResponse::ok(
                        &req.id,
                        json!({
                            "appId": req.app_id,
                            "entitled": false,
                            "entitlementKind": "free",
                            "offlineVerified": true,
                            "reason": err.to_string(),
                        }),
                    );
                }
            }
        }

        if self.is_offline_mode() {
            HostBridgeResponse::err(
                &req.id,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                format!("host is currently offline; `{}` is unavailable", req.method),
                Some(json!({ "method": req.method })),
            )
        } else {
            HostBridgeResponse::err(
                &req.id,
                RPC_ERR_CAPABILITY_UNSUPPORTED,
                "CAPABILITY_UNSUPPORTED",
                format!(
                    "host auth/payment delegate is not configured for `{}` (fail-closed)",
                    req.method
                ),
                Some(json!({ "method": req.method })),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::source_policy::{AppMonetizationSpec, AppPricingModel};
    use fabushi_subscription::actor_jwt::ActorJwtSigner;
    use fabushi_subscription::miniapp_entitlement::{
        DEFAULT_ENTITLEMENT_LEASE_SECS, MiniAppEntitlementKind, sign_miniapp_entitlement_token,
    };

    #[test]
    fn offline_entitlement_store_enforces_signed_launch_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FabushiEntitlementStore::open(tmp.path()).unwrap();
        let signer = ActorJwtSigner::generate().unwrap();
        let now = 1_765_000_000;

        let mut paid_manifest = FabushiAppManifestV1::default();
        paid_manifest.id = "com.acme.paid-pro".into();
        paid_manifest.slug = "paid-pro".into();
        paid_manifest.name = "Paid Pro".into();
        paid_manifest.trust_tier = AppTrustTier::Verified;
        paid_manifest.monetization = Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::OneTime,
            price_minor: Some(1999),
            currency: Some("USD".into()),
            require_entitlement_for_download: true,
            require_entitlement_for_launch: true,
            ..Default::default()
        });

        // Without pinned JWKS / lease -> fails closed
        assert!(store
            .check_launch_entitlement(
                &paid_manifest,
                Some("https://fabushi.app"),
                Some("fb_oid_alice"),
                Some("dev_1"),
                now,
            )
            .is_err());

        store.upsert_jwks(signer.jwks()).unwrap();

        // Still fails closed with no lease cached
        assert!(store
            .check_launch_entitlement(
                &paid_manifest,
                Some("https://fabushi.app"),
                Some("fb_oid_alice"),
                Some("dev_1"),
                now,
            )
            .is_err());

        let token = sign_miniapp_entitlement_token(
            &signer,
            &MiniAppEntitlementClaims {
                iss: "https://fabushi.app".into(),
                sub: "fb_oid_alice".into(),
                aud: "com.acme.paid-pro".into(),
                jti: "ent_1".into(),
                entitlement_kind: MiniAppEntitlementKind::Purchased,
                plan_id: Some("pro".into()),
                order_id: Some("ord_1".into()),
                device_id: Some("dev_1".into()),
                min_version: None,
                max_version: None,
                iat: now,
                exp: now + DEFAULT_ENTITLEMENT_LEASE_SECS,
                subscription_expires_at: None,
            },
        )
        .unwrap();

        store
            .store_verified_lease(
                &token,
                Some("https://fabushi.app"),
                "com.acme.paid-pro",
                Some("fb_oid_alice"),
                Some("dev_1"),
                now + 5,
            )
            .unwrap();

        // Re-open from disk and verify offline launch succeeds for Alice on dev_1
        let reopened = FabushiEntitlementStore::open(tmp.path()).unwrap();
        let verified = reopened
            .check_launch_entitlement(
                &paid_manifest,
                Some("https://fabushi.app"),
                Some("fb_oid_alice"),
                Some("dev_1"),
                now + 3600,
            )
            .unwrap()
            .expect("paid app must return verified claims");
        assert_eq!(verified.entitlement_kind, MiniAppEntitlementKind::Purchased);

        // Copying the lease to Bob or another device fails closed!
        assert!(reopened
            .check_launch_entitlement(
                &paid_manifest,
                Some("https://fabushi.app"),
                Some("fb_oid_bob"),
                Some("dev_1"),
                now + 3600,
            )
            .is_err());
        assert!(reopened
            .check_launch_entitlement(
                &paid_manifest,
                Some("https://fabushi.app"),
                Some("fb_oid_alice"),
                Some("dev_stolen"),
                now + 3600,
            )
            .is_err());
    }
}

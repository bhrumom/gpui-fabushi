//! Ozone authentication (Basic Admin, ES256K/ES256 Service Auth JWT, HS256 PDS JWT) and 4-tier RBAC.

use std::sync::Arc;

use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::tools_ozone::moderation::ModEvent;
use atproto_core::lexicon::tools_ozone::team::TeamRole;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::error::PdsError;
use atproto_pds::jwt::{ServiceAuthPolicy, ServiceAuthRegistry, verify_basic_admin_b64};

use crate::config::OzoneConfig;
use crate::error::{OzoneError, OzoneResult};
use crate::store::OzoneStore;

const OZONE_AUTH_POLICY: ServiceAuthPolicy<'static> = ServiceAuthPolicy {
    allowed_aud_fragments: &["atproto_labeler"],
    require_full_access_scope: true,
    full_access_exempt_lxm: Some("com.atproto.moderation.createReport"),
};

/// Pluggable callback resolving an account DID to its `#atproto` [`VerifyingKey`].
pub type VerifyingKeyResolver = Arc<dyn Fn(&Did) -> Option<VerifyingKey> + Send + Sync>;

/// Pluggable callback resolving a custom Bearer token to an authenticated user [`Did`].
pub type BearerAuthHook = Arc<dyn Fn(&str) -> Option<Did> + Send + Sync>;

/// Pluggable callback validating HS256 session liveness `(did, jti, scope)` against PDS state.
pub type SessionValidator =
    Arc<dyn Fn(&Did, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;

/// Authenticated caller context resolved from HTTP `Authorization` headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OzoneCaller {
    pub did: Did,
    pub role: Option<TeamRole>,
    pub is_basic_admin: bool,
}

impl OzoneCaller {
    /// Creates an internal admin caller context (used for programmatic admin / AutoMod calls).
    pub fn admin(did: Did) -> Self {
        Self {
            did,
            role: Some(TeamRole::RoleAdmin),
            is_basic_admin: true,
        }
    }
}

/// Thread-safe registry of DID documents, verifying keys, HS256 secret, and pluggable auth hooks.
#[derive(Clone, Default)]
pub struct OzoneAuthRegistry {
    shared: ServiceAuthRegistry,
}

impl OzoneAuthRegistry {
    /// Creates a new auth registry initialized with an optional HS256 JWT secret.
    pub fn new(jwt_secret: Option<Vec<u8>>) -> Self {
        Self {
            shared: ServiceAuthRegistry::new(jwt_secret, true),
        }
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.shared.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.shared.register_verifying_key(did, key);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.shared.set_jwt_secret(secret);
    }

    pub fn set_auth_resolver(&self, resolver: VerifyingKeyResolver) {
        self.shared.set_key_resolver(resolver);
    }

    pub fn set_bearer_hook(&self, hook: BearerAuthHook) {
        self.shared.set_bearer_hook(hook);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.shared.set_session_validator(validator);
    }

    /// Authenticates an incoming HTTP `Authorization` header (Basic admin OR Bearer JWT).
    pub fn authenticate(
        &self,
        auth_header: Option<&str>,
        config: &OzoneConfig,
        store: &OzoneStore,
        expected_lxm: Option<&str>,
    ) -> OzoneResult<OzoneCaller> {
        let raw = auth_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| OzoneError::AuthRequired("missing Authorization header".to_owned()))?;

        if let Some(b64) = raw.strip_prefix("Basic ").or_else(|| raw.strip_prefix("basic ")) {
            verify_basic_admin_b64(b64.trim(), &config.admin_password)
                .map_err(|e| OzoneError::InvalidToken(e.detail().to_owned()))?;
            return Ok(OzoneCaller {
                did: config.admin_did.clone(),
                role: Some(TeamRole::RoleAdmin),
                is_basic_admin: true,
            });
        }

        let token = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OzoneError::InvalidToken("Authorization must use Basic or Bearer scheme".to_owned())
            })?;

        let did = self
            .shared
            .verify_bearer_token(token, &config.service_did, expected_lxm, OZONE_AUTH_POLICY)
            .map_err(|err| match err {
                PdsError::ExpiredToken(m) => OzoneError::ExpiredToken(m),
                PdsError::Forbidden(m) => OzoneError::Forbidden(m),
                PdsError::AuthRequired(m) => OzoneError::AuthRequired(m),
                PdsError::Internal(m) => OzoneError::Internal(m),
                other => OzoneError::InvalidToken(other.detail().to_owned()),
            })?;
        let role = match store.get_member(&did)? {
            Some(m) if !m.disabled.unwrap_or(false) => Some(m.role),
            _ => None,
        };

        Ok(OzoneCaller {
            did,
            role,
            is_basic_admin: false,
        })
    }
}

/// Requires that the caller is an active member of the Ozone moderation team.
pub fn require_team_member(caller: &OzoneCaller) -> OzoneResult<TeamRole> {
    caller.role.ok_or_else(|| {
        OzoneError::Forbidden(format!(
            "actor '{}' is not an active Ozone team member",
            caller.did
        ))
    })
}

/// Requires `#roleAdmin` (or Basic admin credentials).
pub fn require_admin(caller: &OzoneCaller) -> OzoneResult<()> {
    if caller.is_basic_admin || caller.role == Some(TeamRole::RoleAdmin) {
        return Ok(());
    }
    Err(OzoneError::Forbidden(
        "this operation requires tools.ozone.team.defs#roleAdmin".to_owned(),
    ))
}

/// Enforces the strict 4-tier Ozone RBAC matrix for `tools.ozone.moderation.emitEvent`.
pub fn check_event_permission(role: TeamRole, event: &ModEvent) -> OzoneResult<()> {
    match role {
        TeamRole::RoleAdmin | TeamRole::RoleModerator => Ok(()),
        TeamRole::RoleTriage => match event {
            ModEvent::Escalate(_)
            | ModEvent::Comment(_)
            | ModEvent::Tag(_)
            | ModEvent::PriorityScore(_)
            | ModEvent::Report(_) => Ok(()),
            _ => Err(OzoneError::Forbidden(
                "tools.ozone.team.defs#roleTriage is not permitted to emit this moderation action"
                    .to_owned(),
            )),
        },
        TeamRole::RoleVerifier => match event {
            ModEvent::Comment(_) | ModEvent::Tag(_) | ModEvent::Acknowledge(_) => Ok(()),
            _ => Err(OzoneError::Forbidden(
                "tools.ozone.team.defs#roleVerifier is not permitted to emit this moderation action"
                    .to_owned(),
            )),
        },
    }
}

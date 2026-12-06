//! Core `PdsService` orchestrating SQLite persistence, cryptography, MST commits,
//! firehose sequencing, crawl notifications, and programmatic Rust APIs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use atproto_core::cbor::AtBytes;
use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey, VerifyingKey};
use atproto_core::lexicon::app_bsky::actor::Preferences;
use atproto_core::lexicon::com_atproto::admin::{
    AccountView, AdminSubject, DeleteAccountInput as AdminDeleteAccountInput,
    DisableAccountInvitesInput, StatusAttr, UpdateSubjectStatusInput, UpdateSubjectStatusOutput,
};
use atproto_core::lexicon::com_atproto::identity::GetRecommendedDidCredentialsOutput;
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::com_atproto::repo::{
    ApplyWriteOp, ApplyWriteResult, ApplyWritesInput, ApplyWritesOutput, CommitMeta,
    CreateRecordInput, CreateRecordOutput, DeleteRecordInput, DeleteRecordOutput,
    DescribeRepoOutput, GetRecordOutput, ListMissingBlobsOutput, ListRecordsOutput,
    PutRecordInput, PutRecordOutput, RecordBlob, RecordEntry, UploadBlobOutput,
};
use atproto_core::lexicon::com_atproto::server::{
    AccountStatus, AppPassword, CheckAccountStatusOutput, CreateAccountInput, CreateAccountOutput,
    CreateAppPasswordInput, CreateInviteCodeInput, CreateInviteCodeOutput, CreateSessionInput,
    CreateSessionOutput, DescribeServerOutput, GetServiceAuthOutput, GetSessionOutput, InviteCode,
    ListAppPasswordsOutput, RefreshSessionOutput, RevokeAppPasswordInput,
};
use atproto_core::lexicon::com_atproto::sync::{
    AccountEvent, CommitEvent, GetLatestCommitOutput, GetRepoStatusOutput, IdentityEvent,
    ListBlobsOutput, ListReposOutput, RepoRef, SubscribeReposMessage, SyncEvent,
};
use atproto_core::repo::BlobRef;
use atproto_core::syntax::{
    AtIdentifier, AtUri, Datetime, Did, DidDocument, Handle, Nsid, RecordKey, Tid, TidGenerator,
};

use crate::config::PdsConfig;
use crate::crawlers::CrawlNotifier;
use crate::crypto_store::{
    build_account_did_document, decrypt_signing_key, encrypt_signing_key, generate_app_password,
    generate_invite_code, generate_plc_did, hash_password, verify_password,
};
use crate::error::{PdsError, PdsResult};
use crate::jwt::{
    SCOPE_ACCESS, SCOPE_APP_PASS, SCOPE_APP_PASS_PRIVILEGED, SessionTokenClaims,
    issue_access_jwt_with_jti, issue_refresh_jwt_with_jti, issue_service_auth_jwt,
    verify_access_jwt, verify_refresh_jwt,
};
use crate::proxy::{LocalRepoRecord, is_protected_method};
use crate::repo_ops::{
    RepoWriteSpec, apply_atomic_writes, build_empty_repo_commit, export_blocks_car,
    export_record_proof_car, export_repo_car, import_repo_car,
};
use crate::sequencer::{PdsSequencer, SequencedPdsEvent};
use crate::store::PdsStore;
use crate::store::accounts::AccountRow;

/// Public summary of a hosted PDS account returned by programmatic APIs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSummary {
    pub did: Did,
    pub handle: Handle,
    pub email: Option<String>,
    pub active: bool,
    pub status: Option<AccountStatus>,
    pub signing_key_multikey: String,
    pub created_at: Datetime,
}

impl From<&AccountRow> for AccountSummary {
    fn from(row: &AccountRow) -> Self {
        Self {
            did: row.did.clone(),
            handle: row.handle.clone(),
            email: row.email.clone(),
            active: row.active,
            status: row.status,
            signing_key_multikey: row.signing_key_multikey.clone(),
            created_at: row.created_at.clone(),
        }
    }
}

/// Input of `com.atproto.server.createInviteCodes`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInviteCodesInput {
    pub code_count: u64,
    pub use_count: u64,
    #[serde(default)]
    pub for_accounts: Option<Vec<Did>>,
}

/// Per-account invite code batch inside `CreateInviteCodesOutput`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInviteCodes {
    pub account: String,
    pub codes: Vec<String>,
}

/// Output of `com.atproto.server.createInviteCodes`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInviteCodesOutput {
    pub codes: Vec<AccountInviteCodes>,
}

/// Output of `com.atproto.server.getAccountInviteCodes`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountInviteCodesOutput {
    pub codes: Vec<InviteCode>,
}

/// Input of `com.atproto.server.reserveSigningKey`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveSigningKeyInput {
    #[serde(default)]
    pub did: Option<Did>,
}

/// Output of `com.atproto.server.reserveSigningKey`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveSigningKeyOutput {
    pub signing_key: String,
}

/// Input of `com.atproto.server.deleteAccount`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDeleteAccountInput {
    pub did: Did,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// Authenticated caller extracted from an Access JWT.
#[derive(Clone, Debug)]
pub struct AuthAccount {
    pub did: Did,
    pub scope: String,
    pub jti: String,
    pub app_password_name: Option<String>,
}

/// Production AT Protocol Personal Data Server handle.
#[derive(Clone)]
pub struct PdsService {
    inner: Arc<PdsServiceInner>,
}

struct PdsServiceInner {
    config: PdsConfig,
    store: PdsStore,
    sequencer: PdsSequencer,
    crawlers: CrawlNotifier,
    http_client: reqwest::Client,
    tid_gen: TidGenerator,
    /// Per-DID write mutex ensuring serialized MST commits and monotonic revisions per repo.
    repo_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl PdsService {
    /// Initializes a new [`PdsService`] backed by SQLite WAL storage and an in-process firehose sequencer.
    pub fn new(config: PdsConfig) -> Result<Self, PdsError> {
        let store = PdsStore::open(&config.db_path, config.blobstore_disk_location.clone())?;
        let sequencer = PdsSequencer::new(store.clone(), config.outbox_max_buffer_size);
        let http_client = reqwest::Client::builder()
            .user_agent(format!("atproto-pds/{}", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| PdsError::Internal(format!("HTTP client init failed: {e}")))?;
        let crawlers = CrawlNotifier::new(
            config.hostname.clone(),
            config.crawlers.clone(),
            config.dev_mode,
            http_client.clone(),
        );
        Ok(Self {
            inner: Arc::new(PdsServiceInner {
                config,
                store,
                sequencer,
                crawlers,
                http_client,
                tid_gen: TidGenerator::new(),
                repo_locks: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// Builds the complete Axum HTTP & WebSocket router for this PDS instance.
    pub fn router(&self) -> axum::Router {
        crate::http::build_router(self.clone())
    }

    /// Returns the immutable configuration for this PDS instance.
    pub fn config(&self) -> &PdsConfig {
        &self.inner.config
    }

    /// Returns the underlying SQLite storage handle.
    pub fn store(&self) -> &PdsStore {
        &self.inner.store
    }

    /// Returns the firehose sequencer handle.
    pub fn sequencer(&self) -> &PdsSequencer {
        &self.inner.sequencer
    }

    /// Returns the relay crawl notifier handle.
    pub fn crawlers(&self) -> &CrawlNotifier {
        &self.inner.crawlers
    }

    /// Returns the shared outbound reqwest HTTP client.
    pub fn http_client(&self) -> &reqwest::Client {
        &self.inner.http_client
    }

    /// Subscribes directly to the live sequenced firehose event stream (`atproto_relay`, M3, M4).
    pub fn subscribe_events(&self) -> broadcast::Receiver<SequencedPdsEvent> {
        self.inner.sequencer.subscribe()
    }

    /// Garbage-collects unreferenced temporary blobs older than `max_age_secs`.
    pub fn gc_unreferenced_blobs(&self, max_age_secs: u64) -> Result<usize, PdsError> {
        self.inner.store.gc_unreferenced_blobs(max_age_secs)
    }

    /// Prunes sequencer log rows with `seq < min_seq`.
    pub fn prune_sequencer_before(&self, min_seq: i64) -> Result<usize, PdsError> {
        self.inner.store.prune_sequencer_before(min_seq)
    }

    /// Looks up the W3C / ATProto DID Document of a locally hosted account.
    pub fn get_did_document(&self, did: &Did) -> Result<Option<DidDocument>, PdsError> {
        match self.inner.store.get_account_by_did(did)? {
            Some(row) => Ok(Some(row.did_document()?)),
            None => Ok(None),
        }
    }

    /// Looks up a locally hosted account summary by handle (case-insensitive).
    pub fn get_account_by_handle(&self, handle: &str) -> Result<Option<AccountSummary>, PdsError> {
        Ok(self
            .inner
            .store
            .get_account_by_handle(handle)?
            .as_ref()
            .map(AccountSummary::from))
    }

    fn repo_lock(&self, did: &Did) -> Arc<Mutex<()>> {
        let mut map = self
            .inner
            .repo_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(did.as_str().to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

impl PdsService {
    /// Verifies a Bearer Access JWT (`typ: "at+jwt"`) and ensures its session is active and not revoked.
    pub fn authenticate_access_token(&self, token: &str) -> PdsResult<AuthAccount> {
        let claims = verify_access_jwt(
            token,
            &self.inner.config.service_did,
            &self.inner.config.jwt_secret,
        )?;
        let session = self
            .inner
            .store
            .get_session(&claims.jti)?
            .ok_or_else(|| PdsError::InvalidToken("unknown session".to_owned()))?;
        if session.revoked {
            return Err(PdsError::ExpiredToken("session has been revoked".to_owned()));
        }
        let did = Did::parse(&claims.sub)?;
        let acct = self
            .inner
            .store
            .get_account_by_did(&did)?
            .ok_or_else(|| PdsError::InvalidToken("account no longer exists".to_owned()))?;
        match acct.status {
            Some(AccountStatus::Takendown) => {
                return Err(PdsError::AccountTakedown(
                    "Account has been taken down".to_owned(),
                ));
            }
            Some(AccountStatus::Suspended) => {
                return Err(PdsError::InvalidToken("account is suspended".to_owned()));
            }
            Some(AccountStatus::Deleted) => {
                return Err(PdsError::InvalidToken("account has been deleted".to_owned()));
            }
            _ => {}
        }
        Ok(AuthAccount {
            did,
            scope: claims.scope,
            jti: claims.jti,
            app_password_name: session.app_password_name,
        })
    }

    /// Verifies a Bearer Refresh JWT (`typ: "refresh+jwt"`) and returns `(claims, session_row)`.
    pub fn authenticate_refresh_token(
        &self,
        token: &str,
    ) -> PdsResult<(SessionTokenClaims, crate::store::accounts::SessionRow)> {
        let claims = verify_refresh_jwt(
            token,
            &self.inner.config.service_did,
            &self.inner.config.jwt_secret,
        )?;
        let session = self
            .inner
            .store
            .get_session(&claims.jti)?
            .ok_or_else(|| PdsError::InvalidToken("unknown refresh session".to_owned()))?;
        if session.revoked {
            return Err(PdsError::ExpiredToken(
                "refresh token has already been used or revoked".to_owned(),
            ));
        }
        Ok((claims, session))
    }

    /// Implements `com.atproto.server.describeServer`.
    pub fn describe_server(&self) -> DescribeServerOutput {
        DescribeServerOutput {
            invite_code_required: Some(self.inner.config.invite_required),
            phone_verification_required: Some(false),
            available_user_domains: self.inner.config.available_user_domains.clone(),
            links: None,
            contact: None,
            did: self.inner.config.service_did.clone(),
        }
    }

    /// Returns `true` if `domain` is a strict subdomain of one of the PDS's configured
    /// `available_user_domains` (case-insensitive, trailing-dot normalized).
    pub fn is_domain_in_available_user_domains(&self, domain: &str) -> bool {
        let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if normalized.is_empty() {
            return false;
        }
        self.inner.config.available_user_domains.iter().any(|raw| {
            let suffix = raw.trim().trim_end_matches('.').to_ascii_lowercase();
            let dotted = if suffix.starts_with('.') {
                suffix
            } else {
                format!(".{suffix}")
            };
            dotted.len() > 1
                && normalized.ends_with(&dotted)
                && normalized.len() > dotted.len()
        })
    }

    /// Validates a normalized user handle against PDS ownership policy (`P1-5`):
    /// - Always rejects `handle.invalid` and bare `pds_hostname` squatting.
    /// - When `!dev_mode`, restricts user handles strictly to subdomains of `available_user_domains`.
    fn validate_handle_policy(&self, normalized: &Handle) -> PdsResult<()> {
        if normalized.is_invalid_handle() {
            return Err(PdsError::InvalidHandle(
                "cannot register reserved handle.invalid".to_owned(),
            ));
        }
        let h_str = normalized
            .as_str()
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let pds_host = self
            .inner
            .config
            .hostname
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !pds_host.is_empty() && h_str == pds_host {
            return Err(PdsError::InvalidHandle(format!(
                "cannot register PDS root hostname '{pds_host}' as a user handle"
            )));
        }
        if !self.inner.config.dev_mode && !self.is_domain_in_available_user_domains(&h_str) {
            return Err(PdsError::InvalidHandle(format!(
                "handle '{h_str}' is outside availableUserDomains on this PDS"
            )));
        }
        Ok(())
    }

    /// Internal account provisioning helper shared by HTTP `createAccount` and programmatic user/bot APIs.
    fn provision_account(
        &self,
        handle: Handle,
        requested_did: Option<Did>,
        email: Option<String>,
        password: &str,
        invite_code: Option<String>,
        enforce_invite: bool,
        user_id: Option<&str>,
    ) -> PdsResult<(AccountRow, DidDocument)> {
        let normalized_handle = handle.normalize();
        self.validate_handle_policy(&normalized_handle)?;
        if self
            .inner
            .store
            .get_account_by_handle(normalized_handle.as_str())?
            .is_some()
        {
            return Err(PdsError::HandleNotAvailable(format!(
                "handle '{}' is already taken",
                normalized_handle.as_str()
            )));
        }

        if enforce_invite && self.inner.config.invite_required {
            let code = invite_code.as_deref().ok_or_else(|| {
                PdsError::InvalidInviteCode("an invite code is required to create an account".to_owned())
            })?;
            self.inner.store.validate_invite_code(code)?;
        } else if let Some(code) = invite_code.as_deref() {
            self.inner.store.validate_invite_code(code)?;
        }

        let signing_key = SigningKey::generate(KeyCurve::K256)?;
        let pub_multikey = signing_key.verifying_key().to_multikey();
        let signing_key_enc = encrypt_signing_key(&signing_key, &self.inner.config.jwt_secret)?;
        let password_hash = hash_password(password)?;

        let did = match requested_did {
            Some(custom) => {
                custom.validate_blessed(self.inner.config.dev_mode)?;
                custom
            }
            None => generate_plc_did(
                &signing_key,
                self.inner.config.plc_rotation_key_hex.as_deref(),
                &normalized_handle,
                &self.inner.config.public_url,
            )?,
        };

        let did_doc = build_account_did_document(
            &did,
            &normalized_handle,
            &pub_multikey,
            &self.inner.config.public_url,
        );
        let did_doc_json = serde_json::to_string(&did_doc)?;
        let created_at = Datetime::now();

        self.inner.store.insert_account(
            &did,
            &normalized_handle,
            email.as_deref(),
            &password_hash,
            &signing_key_enc,
            &pub_multikey,
            &did_doc_json,
            invite_code.as_deref(),
            user_id,
            &created_at,
        )?;

        if let Some(code) = invite_code.as_deref() {
            self.inner
                .store
                .record_invite_code_use(code, &did, &created_at)?;
        }

        // Initialize empty MST + signed CommitV3 (prev: null).
        let init_rev = self.inner.tid_gen.next_tid();
        let (commit_cid, data_cid, init_blocks, init_car) =
            build_empty_repo_commit(&did, init_rev.clone(), &signing_key)?;
        self.inner
            .store
            .init_repo_root(&did, &init_rev, &commit_cid, &data_cid, &init_blocks)?;

        // Emit #identity -> #account -> #commit to the firehose sequencer.
        let now = Datetime::now();
        self.inner.sequencer.emit(
            did.clone(),
            None,
            Some(did_doc.clone()),
            now.clone(),
            |seq| {
                SubscribeReposMessage::Identity(IdentityEvent {
                    seq,
                    did: did.clone(),
                    time: now.clone(),
                    handle: Some(normalized_handle.clone()),
                })
            },
        )?;
        self.inner.sequencer.emit(
            did.clone(),
            None,
            Some(did_doc.clone()),
            now.clone(),
            |seq| {
                SubscribeReposMessage::Account(AccountEvent {
                    seq,
                    did: did.clone(),
                    time: now.clone(),
                    active: true,
                    status: None,
                })
            },
        )?;
        self.inner.sequencer.emit(
            did.clone(),
            Some(init_rev.clone()),
            Some(did_doc.clone()),
            now.clone(),
            |seq| {
                SubscribeReposMessage::Commit(CommitEvent {
                    seq,
                    rebase: false,
                    too_big: false,
                    repo: did.clone(),
                    commit: commit_cid,
                    rev: init_rev.clone(),
                    since: None,
                    blocks: AtBytes(init_car),
                    ops: Vec::new(),
                    blobs: Vec::new(),
                    prev_data: None,
                    time: now.clone(),
                })
            },
        )?;
        self.inner.crawlers.notify_of_update();

        let acct = self
            .inner
            .store
            .get_account_by_did(&did)?
            .ok_or_else(|| PdsError::Internal("newly inserted account missing".to_owned()))?;
        Ok((acct, did_doc))
    }

    fn issue_session_pair(
        &self,
        did: &Did,
        scope: &str,
        app_password_name: Option<&str>,
    ) -> PdsResult<(String, String)> {
        let pair_id = atproto_core::encoding::uuid_v4_string()?;
        let (access_jwt, access_jti, access_exp) = issue_access_jwt_with_jti(
            did,
            &self.inner.config.service_did,
            scope,
            format!("acc-{pair_id}"),
            &self.inner.config.jwt_secret,
        )?;
        let (refresh_jwt, refresh_jti, refresh_exp) = issue_refresh_jwt_with_jti(
            did,
            &self.inner.config.service_did,
            format!("ref-{pair_id}"),
            &self.inner.config.jwt_secret,
        )?;
        self.inner
            .store
            .insert_session(&access_jti, did, app_password_name, scope, access_exp)?;
        self.inner.store.insert_session(
            &refresh_jti,
            did,
            app_password_name,
            crate::jwt::SCOPE_REFRESH,
            refresh_exp,
        )?;
        Ok((access_jwt, refresh_jwt))
    }

    /// Implements `com.atproto.server.createAccount`.
    pub fn create_account(&self, input: CreateAccountInput) -> PdsResult<CreateAccountOutput> {
        input.validate()?;
        let password = match input.password {
            Some(p) if !p.is_empty() => p,
            _ => generate_app_password()?,
        };
        let (acct, did_doc) = self.provision_account(
            input.handle,
            input.did,
            input.email,
            &password,
            input.invite_code,
            true,
            None,
        )?;
        let (access_jwt, refresh_jwt) = self.issue_session_pair(&acct.did, SCOPE_ACCESS, None)?;
        Ok(CreateAccountOutput {
            access_jwt,
            refresh_jwt,
            handle: acct.handle,
            did: acct.did,
            did_doc: Some(serde_json::to_value(&did_doc)?),
        })
    }

    /// Programmatically ensures a hosted ATProto account exists for an application `user_id`.
    pub fn ensure_account_for_user(
        &self,
        user_id: &str,
        handle: &str,
        email: Option<&str>,
        password: Option<&str>,
    ) -> Result<AccountSummary, PdsError> {
        if let Some(existing) = self.inner.store.get_account_by_user_id(user_id)? {
            return Ok(AccountSummary::from(&existing));
        }
        let parsed_handle = Handle::parse(handle)?;
        let pwd = match password {
            Some(p) if !p.is_empty() => p.to_owned(),
            _ => generate_app_password()?,
        };
        let (acct, _) = self.provision_account(
            parsed_handle,
            None,
            email.map(ToOwned::to_owned),
            &pwd,
            None,
            false,
            Some(user_id),
        )?;
        Ok(AccountSummary::from(&acct))
    }

    /// Programmatically ensures a first-class ATProto AI Bot account exists for `bot_user_id`.
    pub fn ensure_account_for_bot(
        &self,
        bot_user_id: &str,
        owner_did: &Did,
        handle: &str,
    ) -> Result<AccountSummary, PdsError> {
        if let Some(link) = self.inner.store.get_bot_account_link(bot_user_id)?
            && let Some(acct) = self.inner.store.get_account_by_did(&link.did)?
        {
            return Ok(AccountSummary::from(&acct));
        }
        let parsed_handle = Handle::parse(handle)?;
        let pwd = generate_app_password()?;
        let (acct, _) = self.provision_account(
            parsed_handle,
            None,
            None,
            &pwd,
            None,
            false,
            None,
        )?;
        self.inner
            .store
            .insert_bot_account_link(bot_user_id, owner_did, &acct.did)?;
        Ok(AccountSummary::from(&acct))
    }
}

impl PdsService {
    /// Implements `com.atproto.server.createSession`.
    pub fn create_session(&self, input: CreateSessionInput) -> PdsResult<CreateSessionOutput> {
        input.validate()?;
        let acct = self
            .inner
            .store
            .get_account_by_identifier(&input.identifier)?
            .ok_or_else(|| PdsError::AuthRequired("invalid identifier or password".to_owned()))?;

        let (scope, app_password_name) = if verify_password(&input.password, &acct.password_hash) {
            (SCOPE_ACCESS, None)
        } else {
            let app_passwords = self.inner.store.list_app_passwords(&acct.did)?;
            let matched = app_passwords
                .into_iter()
                .find(|ap| verify_password(&input.password, &ap.password_hash));
            match matched {
                Some(ap) => {
                    let s = if ap.privileged {
                        SCOPE_APP_PASS_PRIVILEGED
                    } else {
                        SCOPE_APP_PASS
                    };
                    (s, Some(ap.name))
                }
                None => {
                    return Err(PdsError::AuthRequired(
                        "invalid identifier or password".to_owned(),
                    ));
                }
            }
        };

        if acct.status == Some(AccountStatus::Takendown) && input.allow_takendown != Some(true) {
            return Err(PdsError::AccountTakedown(
                "Account has been taken down".to_owned(),
            ));
        }

        let (access_jwt, refresh_jwt) =
            self.issue_session_pair(&acct.did, scope, app_password_name.as_deref())?;

        Ok(CreateSessionOutput {
            access_jwt,
            refresh_jwt,
            handle: acct.handle.clone(),
            did: acct.did.clone(),
            did_doc: Some(acct.did_doc_value()?),
            email: acct.email,
            email_confirmed: Some(acct.email_confirmed),
            email_auth_factor: Some(false),
            active: Some(acct.active),
            status: acct.status,
        })
    }

    /// Implements `com.atproto.server.refreshSession` with strict single-use `jti` rotation.
    pub fn refresh_session(&self, refresh_token: &str) -> PdsResult<RefreshSessionOutput> {
        let (claims, session) = self.authenticate_refresh_token(refresh_token)?;
        let did = Did::parse(&claims.sub)?;
        if !self.inner.store.revoke_session(&claims.jti)? {
            return Err(PdsError::ExpiredToken(
                "refresh token already consumed".to_owned(),
            ));
        }

        let acct = self
            .inner
            .store
            .get_account_by_did(&did)?
            .ok_or_else(|| PdsError::InvalidToken("account not found".to_owned()))?;
        match acct.status {
            Some(AccountStatus::Takendown) => {
                return Err(PdsError::AccountTakedown(
                    "Account has been taken down".to_owned(),
                ));
            }
            Some(AccountStatus::Suspended) => {
                return Err(PdsError::InvalidToken("account is suspended".to_owned()));
            }
            Some(AccountStatus::Deleted) => {
                return Err(PdsError::InvalidToken("account has been deleted".to_owned()));
            }
            _ => {}
        }

        let scope = if let Some(ref ap_name) = session.app_password_name {
            let aps = self.inner.store.list_app_passwords(&did)?;
            match aps.into_iter().find(|ap| &ap.name == ap_name) {
                Some(ap) if ap.privileged => SCOPE_APP_PASS_PRIVILEGED,
                Some(_) => SCOPE_APP_PASS,
                None => {
                    return Err(PdsError::ExpiredToken(
                        "app password has been revoked".to_owned(),
                    ));
                }
            }
        } else {
            SCOPE_ACCESS
        };

        let (access_jwt, refresh_jwt) =
            self.issue_session_pair(&acct.did, scope, session.app_password_name.as_deref())?;

        Ok(RefreshSessionOutput {
            access_jwt,
            refresh_jwt,
            handle: acct.handle.clone(),
            did: acct.did.clone(),
            did_doc: Some(acct.did_doc_value()?),
            active: Some(acct.active),
            status: acct.status,
        })
    }

    /// Implements `com.atproto.server.getSession`.
    pub fn get_session(&self, auth: &AuthAccount) -> PdsResult<GetSessionOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::InvalidToken("account not found".to_owned()))?;
        let did_doc = acct.did_doc_value()?;
        Ok(GetSessionOutput {
            handle: acct.handle,
            did: acct.did,
            email: acct.email,
            email_confirmed: Some(acct.email_confirmed),
            email_auth_factor: Some(false),
            did_doc: Some(did_doc),
            active: Some(acct.active),
            status: acct.status,
        })
    }

    /// Implements `com.atproto.server.deleteSession`.
    pub fn delete_session(&self, refresh_token: &str) -> PdsResult<()> {
        let (claims, _) = self.authenticate_refresh_token(refresh_token)?;
        self.inner.store.revoke_session(&claims.jti)?;
        if let Some(pair_id) = claims.jti.strip_prefix("ref-") {
            self.inner.store.revoke_session(&format!("acc-{pair_id}"))?;
        }
        tracing::debug!(did = %claims.sub, "revoked PDS session pair");
        Ok(())
    }

    /// Implements `com.atproto.server.createAppPassword` (requires full `com.atproto.access` scope).
    pub fn create_app_password(
        &self,
        auth: &AuthAccount,
        input: CreateAppPasswordInput,
    ) -> PdsResult<AppPassword> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot create other app passwords".to_owned(),
            ));
        }
        input.validate()?;
        let secret = generate_app_password()?;
        let hash = hash_password(&secret)?;
        let privileged = input.privileged.unwrap_or(false);
        let created_at = Datetime::now();
        self.inner.store.insert_app_password(
            &auth.did,
            &input.name,
            &hash,
            privileged,
            &created_at,
        )?;
        Ok(AppPassword {
            name: input.name,
            password: Some(secret),
            created_at,
            privileged: Some(privileged),
        })
    }

    /// Implements `com.atproto.server.listAppPasswords` (omits password secrets; requires `com.atproto.access`).
    pub fn list_app_passwords(&self, auth: &AuthAccount) -> PdsResult<ListAppPasswordsOutput> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot list app passwords".to_owned(),
            ));
        }
        let rows = self.inner.store.list_app_passwords(&auth.did)?;
        let passwords = rows
            .into_iter()
            .map(|r| AppPassword {
                name: r.name,
                password: None,
                created_at: r.created_at,
                privileged: Some(r.privileged),
            })
            .collect();
        Ok(ListAppPasswordsOutput { passwords })
    }

    /// Implements `com.atproto.server.revokeAppPassword` (requires `com.atproto.access` scope).
    pub fn revoke_app_password(
        &self,
        auth: &AuthAccount,
        input: RevokeAppPasswordInput,
    ) -> PdsResult<()> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot revoke app passwords".to_owned(),
            ));
        }
        self.inner
            .store
            .revoke_app_password(&auth.did, &input.name)?;
        Ok(())
    }

    /// Implements `com.atproto.server.getServiceAuth` with strict NSID `lxm` and `exp` enforcement.
    pub fn get_service_auth(
        &self,
        auth: &AuthAccount,
        aud: &str,
        exp: Option<i64>,
        lxm: Option<&str>,
    ) -> PdsResult<GetServiceAuthOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        Self::ensure_repo_active(&acct)?;

        let normalized_lxm = if let Some(method) = lxm {
            let norm = Nsid::parse(method)
                .map_err(|_| PdsError::InvalidRequest(format!("invalid lxm NSID '{method}'")))?
                .normalize();
            let norm_str = norm.as_str();
            if is_protected_method(norm_str) {
                return Err(PdsError::InvalidRequest(format!(
                    "cannot mint service auth token for protected method '{method}'"
                )));
            }
            if norm_str.starts_with("tools.ozone.") && auth.scope != SCOPE_ACCESS {
                return Err(PdsError::Forbidden(format!(
                    "app passwords cannot request service auth for Ozone method '{method}'"
                )));
            }
            if auth.scope == SCOPE_APP_PASS && is_privileged_lxm(norm_str) {
                return Err(PdsError::Forbidden(format!(
                    "non-privileged app password cannot request service auth for '{method}'"
                )));
            }
            Some(norm)
        } else if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords must specify lxm for service auth".to_owned(),
            ));
        } else {
            None
        };

        let signing_key = decrypt_signing_key(&acct.signing_key_enc, &self.inner.config.jwt_secret)?;
        let token = issue_service_auth_jwt(
            &auth.did,
            aud,
            normalized_lxm.as_ref().map(Nsid::as_str),
            exp,
            &signing_key,
        )?;
        Ok(GetServiceAuthOutput { token })
    }

    /// Loads an account's `#atproto` verifying key for signature verification.
    pub fn get_account_verifying_key(&self, did: &Did) -> PdsResult<VerifyingKey> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{did}' not found")))?;
        Ok(VerifyingKey::from_multikey(&acct.signing_key_multikey)?)
    }
}

fn is_privileged_lxm(method: &str) -> bool {
    let norm_owned = Nsid::parse(method).ok().map(|n| n.normalize());
    let m = norm_owned.as_ref().map_or(method, Nsid::as_str);
    m.starts_with("chat.bsky.")
        || m.starts_with("com.atproto.server.")
        || m.starts_with("com.atproto.admin.")
        || m.starts_with("com.atproto.identity.")
        || m.starts_with("tools.ozone.")
}

impl PdsService {
    /// Implements `com.atproto.server.checkAccountStatus`.
    pub fn check_account_status(&self, auth: &AuthAccount) -> PdsResult<CheckAccountStatusOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        let root = self
            .inner
            .store
            .get_repo_root(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{}' not found", auth.did)))?;
        let (repo_blocks, indexed_records, private_state_values, expected_blobs, imported_blobs) =
            self.inner.store.get_account_repo_counts(&auth.did)?;

        Ok(CheckAccountStatusOutput {
            activated: acct.active,
            valid_did: acct.did.is_blessed_method(),
            repo_commit: root.commit_cid,
            repo_rev: root.rev,
            repo_blocks,
            indexed_records,
            private_state_values,
            expected_blobs,
            imported_blobs,
        })
    }

    /// Implements `com.atproto.server.activateAccount` (requires full `com.atproto.access` scope).
    pub fn activate_account(&self, auth: &AuthAccount) -> PdsResult<()> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot activate account".to_owned(),
            ));
        }
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        if acct.status == Some(AccountStatus::Takendown) {
            return Err(PdsError::AccountTakedown(
                "cannot activate a takendown account".to_owned(),
            ));
        }
        self.inner
            .store
            .set_account_status(&auth.did, true, None, None)?;
        self.emit_account_event(&auth.did, true, None)?;
        Ok(())
    }

    /// Implements `com.atproto.server.deactivateAccount` (requires full `com.atproto.access` scope).
    pub fn deactivate_account(&self, auth: &AuthAccount) -> PdsResult<()> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot deactivate account".to_owned(),
            ));
        }
        let now = Datetime::now();
        self.inner.store.set_account_status(
            &auth.did,
            false,
            Some(AccountStatus::Deactivated),
            Some(&now),
        )?;
        self.emit_account_event(&auth.did, false, Some(AccountStatus::Deactivated))?;
        Ok(())
    }

    /// Implements `com.atproto.server.deleteAccount` (password-verified or admin-authorized).
    pub fn delete_account_with_password(
        &self,
        input: ServerDeleteAccountInput,
        is_admin: bool,
    ) -> PdsResult<()> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&input.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", input.did)))?;
        if !is_admin {
            let pwd = input.password.as_deref().ok_or_else(|| {
                PdsError::AuthRequired("password is required to delete account".to_owned())
            })?;
            if !verify_password(pwd, &acct.password_hash) {
                return Err(PdsError::AuthRequired("invalid password".to_owned()));
            }
        }
        self.delete_account_internal(&input.did)
    }

    /// Deletes an account unconditionally (used by both password-verified and admin delete) and emits `#account`.
    pub fn delete_account_internal(&self, did: &Did) -> PdsResult<()> {
        let deleted = self.inner.store.delete_account(did)?;
        if !deleted {
            return Err(PdsError::RepoNotFound(format!("account '{did}' not found")));
        }
        let now = Datetime::now();
        self.inner
            .sequencer
            .emit(did.clone(), None, None, now.clone(), |seq| {
                SubscribeReposMessage::Account(AccountEvent {
                    seq,
                    did: did.clone(),
                    time: now.clone(),
                    active: false,
                    status: Some(AccountStatus::Deleted),
                })
            })?;
        Ok(())
    }

    fn emit_account_event(
        &self,
        did: &Did,
        active: bool,
        status: Option<AccountStatus>,
    ) -> PdsResult<()> {
        let did_doc = self.get_did_document(did)?;
        let now = Datetime::now();
        self.inner
            .sequencer
            .emit(did.clone(), None, did_doc, now.clone(), |seq| {
                SubscribeReposMessage::Account(AccountEvent {
                    seq,
                    did: did.clone(),
                    time: now.clone(),
                    active,
                    status,
                })
            })?;
        Ok(())
    }

    /// Implements `com.atproto.server.createInviteCode` (Admin Basic auth).
    pub fn create_invite_code(
        &self,
        input: CreateInviteCodeInput,
    ) -> PdsResult<CreateInviteCodeOutput> {
        let code = generate_invite_code(&self.inner.config.hostname)?;
        let for_account = input
            .for_account
            .map(|d| d.as_str().to_owned())
            .unwrap_or_else(|| "admin".to_owned());
        let now = Datetime::now();
        self.inner
            .store
            .insert_invite_code(&code, input.use_count, &for_account, "admin", &now)?;
        Ok(CreateInviteCodeOutput { code })
    }

    /// Implements `com.atproto.server.createInviteCodes` (Admin Basic auth).
    pub fn create_invite_codes(
        &self,
        input: CreateInviteCodesInput,
    ) -> PdsResult<CreateInviteCodesOutput> {
        let accounts: Vec<String> = match input.for_accounts {
            Some(list) if !list.is_empty() => {
                list.into_iter().map(|d| d.as_str().to_owned()).collect()
            }
            _ => vec!["admin".to_owned()],
        };
        let now = Datetime::now();
        let mut out = Vec::with_capacity(accounts.len());
        for acct in accounts {
            let mut codes = Vec::with_capacity(input.code_count as usize);
            for _ in 0..input.code_count {
                let code = generate_invite_code(&self.inner.config.hostname)?;
                self.inner
                    .store
                    .insert_invite_code(&code, input.use_count, &acct, "admin", &now)?;
                codes.push(code);
            }
            out.push(AccountInviteCodes {
                account: acct,
                codes,
            });
        }
        Ok(CreateInviteCodesOutput { codes: out })
    }

    /// Implements `com.atproto.server.getAccountInviteCodes` (requires `com.atproto.access`).
    pub fn get_account_invite_codes(
        &self,
        auth: &AuthAccount,
        include_used: bool,
    ) -> PdsResult<GetAccountInviteCodesOutput> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot read account invite codes".to_owned(),
            ));
        }
        let codes = self
            .inner
            .store
            .list_invite_codes_for_account(&auth.did, include_used)?;
        Ok(GetAccountInviteCodesOutput { codes })
    }

    /// Implements `com.atproto.server.reserveSigningKey`.
    pub fn reserve_signing_key(&self) -> PdsResult<ReserveSigningKeyOutput> {
        let key = SigningKey::generate(KeyCurve::K256)?;
        let did_key = key.verifying_key().to_did_key();
        let enc = encrypt_signing_key(&key, &self.inner.config.jwt_secret)?;
        self.inner.store.insert_reserved_signing_key(&did_key, &enc)?;
        Ok(ReserveSigningKeyOutput {
            signing_key: did_key,
        })
    }

    /// Implements `com.atproto.moderation.createReport`.
    pub fn create_report(
        &self,
        auth: &AuthAccount,
        input: CreateReportInput,
    ) -> PdsResult<CreateReportOutput> {
        input.validate()?;
        self.inner.store.insert_moderation_report(
            input.reason_type,
            input.reason,
            input.subject,
            auth.did.clone(),
        )
    }

    /// Implements `com.atproto.admin.getAccountInfo`.
    pub fn admin_get_account_info(&self, did: &Did) -> PdsResult<AccountView> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{did}' not found")))?;
        let invited_by = match &acct.invite_code {
            Some(code) => self.inner.store.get_invite_code(code)?,
            None => None,
        };
        let invites = self
            .inner
            .store
            .list_invite_codes_for_account(did, true)?;
        Ok(AccountView {
            did: acct.did,
            handle: acct.handle,
            email: acct.email,
            related_records: None,
            indexed_at: acct.created_at,
            invited_by,
            invites: Some(invites),
            invites_disabled: Some(acct.invites_disabled),
            email_confirmed_at: None,
            invite_note: None,
            deactivated_at: acct.deactivated_at,
            threat_signatures: None,
        })
    }

    /// Implements `com.atproto.admin.updateSubjectStatus`.
    pub fn admin_update_subject_status(
        &self,
        input: UpdateSubjectStatusInput,
    ) -> PdsResult<UpdateSubjectStatusOutput> {
        if let AdminSubject::RepoRef { ref did } = input.subject {
            if let Some(ref td) = input.takedown {
                if td.applied {
                    self.inner.store.set_account_status(
                        did,
                        false,
                        Some(AccountStatus::Takendown),
                        None,
                    )?;
                    self.emit_account_event(did, false, Some(AccountStatus::Takendown))?;
                } else {
                    self.inner.store.set_account_status(did, true, None, None)?;
                    self.emit_account_event(did, true, None)?;
                }
            } else if let Some(ref deact) = input.deactivated {
                if deact.applied {
                    let now = Datetime::now();
                    self.inner.store.set_account_status(
                        did,
                        false,
                        Some(AccountStatus::Deactivated),
                        Some(&now),
                    )?;
                    self.emit_account_event(did, false, Some(AccountStatus::Deactivated))?;
                } else {
                    self.inner.store.set_account_status(did, true, None, None)?;
                    self.emit_account_event(did, true, None)?;
                }
            }
        }
        Ok(UpdateSubjectStatusOutput {
            subject: input.subject,
            takedown: input.takedown.or_else(|| {
                Some(StatusAttr {
                    applied: false,
                    reference: None,
                })
            }),
        })
    }

    /// Implements `com.atproto.admin.disableAccountInvites`.
    pub fn admin_disable_account_invites(
        &self,
        input: DisableAccountInvitesInput,
    ) -> PdsResult<()> {
        self.inner.store.disable_account_invites(&input.account)
    }

    /// Implements `com.atproto.admin.deleteAccount`.
    pub fn admin_delete_account(&self, input: AdminDeleteAccountInput) -> PdsResult<()> {
        self.delete_account_internal(&input.did)
    }
}

impl PdsService {
    /// Resolves an `AtIdentifier` (DID or Handle) to a locally hosted account row.
    pub fn resolve_local_account(&self, ident: &AtIdentifier) -> PdsResult<AccountRow> {
        let acct = match ident {
            AtIdentifier::Did(did) => self.inner.store.get_account_by_did(did)?,
            AtIdentifier::Handle(h) => self.inner.store.get_account_by_handle(h.as_str())?,
        };
        acct.ok_or_else(|| PdsError::RepoNotFound(format!("repository '{}' not found", ident)))
    }

    fn ensure_repo_active(acct: &AccountRow) -> PdsResult<()> {
        if !acct.active {
            return match acct.status {
                Some(AccountStatus::Takendown) => {
                    Err(PdsError::RepoTakendown(format!("repo '{}' is takendown", acct.did)))
                }
                Some(AccountStatus::Suspended) => {
                    Err(PdsError::RepoSuspended(format!("repo '{}' is suspended", acct.did)))
                }
                Some(AccountStatus::Deactivated) => {
                    Err(PdsError::RepoDeactivated(format!("repo '{}' is deactivated", acct.did)))
                }
                _ => Err(PdsError::RepoNotFound(format!("repo '{}' is inactive", acct.did))),
            };
        }
        Ok(())
    }

    fn commit_writes_for_did(
        &self,
        did: &Did,
        writes: Vec<RepoWriteSpec>,
        swap_commit: Option<CidV1>,
    ) -> PdsResult<(CommitMeta, Vec<ApplyWriteResult>)> {
        let lock = self.repo_lock(did);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        let signing_key = decrypt_signing_key(&acct.signing_key_enc, &self.inner.config.jwt_secret)?;
        let outcome = apply_atomic_writes(
            &self.inner.store,
            did,
            &signing_key,
            &self.inner.tid_gen,
            writes,
            swap_commit,
        )?;

        if outcome.mutated {
            let did_doc = acct.did_document().ok();
            let now = Datetime::now();
            self.inner.sequencer.emit(
                did.clone(),
                Some(outcome.rev.clone()),
                did_doc,
                now.clone(),
                |seq| {
                    SubscribeReposMessage::Commit(CommitEvent {
                        seq,
                        rebase: false,
                        too_big: false,
                        repo: did.clone(),
                        commit: outcome.commit_cid,
                        rev: outcome.rev.clone(),
                        since: outcome.since.clone(),
                        blocks: AtBytes(outcome.car_blocks.clone()),
                        ops: outcome.ops.clone(),
                        blobs: Vec::new(),
                        prev_data: outcome.prev_data,
                        time: now.clone(),
                    })
                },
            )?;
            self.inner.crawlers.notify_of_update();
        }

        Ok((
            CommitMeta {
                cid: outcome.commit_cid,
                rev: outcome.rev,
            },
            outcome.results,
        ))
    }

    /// Programmatically creates a record inside `did`'s repository (for `atproto_relay`, M3, M4).
    pub fn create_record_internal(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: Option<RecordKey>,
        record: serde_json::Value,
        validate: Option<bool>,
    ) -> Result<CreateRecordOutput, PdsError> {
        let (commit, mut results) = self.commit_writes_for_did(
            did,
            vec![RepoWriteSpec::Create {
                collection: collection.clone(),
                rkey,
                record,
                validate,
            }],
            None,
        )?;
        match results.pop() {
            Some(ApplyWriteResult::CreateResult {
                uri,
                cid,
                validation_status,
            }) => Ok(CreateRecordOutput {
                uri,
                cid,
                commit: Some(commit),
                validation_status,
            }),
            _ => Err(PdsError::Internal("unexpected create write result".to_owned())),
        }
    }

    /// Programmatically upserts a record inside `did`'s repository (for `atproto_relay`, M3, M4).
    pub fn put_record_internal(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: RecordKey,
        record: serde_json::Value,
        validate: Option<bool>,
    ) -> Result<PutRecordOutput, PdsError> {
        let (commit, mut results) = self.commit_writes_for_did(
            did,
            vec![RepoWriteSpec::Put {
                collection: collection.clone(),
                rkey,
                record,
                validate,
                swap_record: None,
            }],
            None,
        )?;
        match results.pop() {
            Some(
                ApplyWriteResult::CreateResult {
                    uri,
                    cid,
                    validation_status,
                }
                | ApplyWriteResult::UpdateResult {
                    uri,
                    cid,
                    validation_status,
                },
            ) => Ok(PutRecordOutput {
                uri,
                cid,
                commit: Some(commit),
                validation_status,
            }),
            _ => Err(PdsError::Internal("unexpected put write result".to_owned())),
        }
    }

    /// Programmatically deletes a record inside `did`'s repository (for `atproto_relay`, M3, M4).
    pub fn delete_record_internal(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: &RecordKey,
    ) -> Result<DeleteRecordOutput, PdsError> {
        let (commit, _) = self.commit_writes_for_did(
            did,
            vec![RepoWriteSpec::Delete {
                collection: collection.clone(),
                rkey: rkey.clone(),
                swap_record: None,
            }],
            None,
        )?;
        Ok(DeleteRecordOutput {
            commit: Some(commit),
        })
    }

    fn verify_repo_owner(&self, auth: &AuthAccount, repo: &AtIdentifier) -> PdsResult<Did> {
        let acct = self.resolve_local_account(repo)?;
        if acct.did != auth.did {
            return Err(PdsError::Forbidden(format!(
                "authenticated user '{}' cannot modify repository '{}'",
                auth.did, acct.did
            )));
        }
        Ok(acct.did)
    }

    /// Implements `com.atproto.repo.describeRepo`.
    pub fn describe_repo(&self, repo: &AtIdentifier) -> PdsResult<DescribeRepoOutput> {
        let acct = self.resolve_local_account(repo)?;
        let collections = self.inner.store.list_collections(&acct.did)?;
        let did_doc = acct.did_document()?;
        let handle_is_correct = did_doc.has_also_known_as_handle(&acct.handle);
        Ok(DescribeRepoOutput {
            handle: acct.handle,
            did: acct.did,
            did_doc: serde_json::to_value(&did_doc)?,
            collections,
            handle_is_correct,
        })
    }

    /// Implements `com.atproto.repo.createRecord`.
    pub fn create_record(
        &self,
        auth: &AuthAccount,
        input: CreateRecordInput,
    ) -> PdsResult<CreateRecordOutput> {
        let did = self.verify_repo_owner(auth, &input.repo)?;
        let (commit, mut results) = self.commit_writes_for_did(
            &did,
            vec![RepoWriteSpec::Create {
                collection: input.collection,
                rkey: input.rkey,
                record: input.record,
                validate: input.validate,
            }],
            input.swap_commit,
        )?;
        match results.pop() {
            Some(ApplyWriteResult::CreateResult {
                uri,
                cid,
                validation_status,
            }) => Ok(CreateRecordOutput {
                uri,
                cid,
                commit: Some(commit),
                validation_status,
            }),
            _ => Err(PdsError::Internal("unexpected create result".to_owned())),
        }
    }

    /// Implements `com.atproto.repo.putRecord`.
    pub fn put_record(
        &self,
        auth: &AuthAccount,
        input: PutRecordInput,
    ) -> PdsResult<PutRecordOutput> {
        let did = self.verify_repo_owner(auth, &input.repo)?;
        let (commit, mut results) = self.commit_writes_for_did(
            &did,
            vec![RepoWriteSpec::Put {
                collection: input.collection,
                rkey: input.rkey,
                record: input.record,
                validate: input.validate,
                swap_record: input.swap_record,
            }],
            input.swap_commit,
        )?;
        match results.pop() {
            Some(
                ApplyWriteResult::CreateResult {
                    uri,
                    cid,
                    validation_status,
                }
                | ApplyWriteResult::UpdateResult {
                    uri,
                    cid,
                    validation_status,
                },
            ) => Ok(PutRecordOutput {
                uri,
                cid,
                commit: Some(commit),
                validation_status,
            }),
            _ => Err(PdsError::Internal("unexpected put result".to_owned())),
        }
    }

    /// Implements `com.atproto.repo.deleteRecord`.
    pub fn delete_record(
        &self,
        auth: &AuthAccount,
        input: DeleteRecordInput,
    ) -> PdsResult<DeleteRecordOutput> {
        let did = self.verify_repo_owner(auth, &input.repo)?;
        let (commit, _) = self.commit_writes_for_did(
            &did,
            vec![RepoWriteSpec::Delete {
                collection: input.collection,
                rkey: input.rkey,
                swap_record: input.swap_record,
            }],
            input.swap_commit,
        )?;
        Ok(DeleteRecordOutput {
            commit: Some(commit),
        })
    }

    /// Implements `com.atproto.repo.applyWrites`.
    pub fn apply_writes(
        &self,
        auth: &AuthAccount,
        input: ApplyWritesInput,
    ) -> PdsResult<ApplyWritesOutput> {
        input.validate()?;
        let did = self.verify_repo_owner(auth, &input.repo)?;
        let validate = input.validate;
        let specs = input
            .writes
            .into_iter()
            .map(|op| match op {
                ApplyWriteOp::Create {
                    collection,
                    rkey,
                    value,
                } => RepoWriteSpec::Create {
                    collection,
                    rkey,
                    record: value,
                    validate,
                },
                ApplyWriteOp::Update {
                    collection,
                    rkey,
                    value,
                    swap_record,
                } => RepoWriteSpec::Put {
                    collection,
                    rkey,
                    record: value,
                    validate,
                    swap_record,
                },
                ApplyWriteOp::Delete { collection, rkey } => RepoWriteSpec::Delete {
                    collection,
                    rkey,
                    swap_record: None,
                },
            })
            .collect();
        let (commit, results) = self.commit_writes_for_did(&did, specs, input.swap_commit)?;
        Ok(ApplyWritesOutput {
            commit: Some(commit),
            results: Some(results),
        })
    }
}

impl PdsService {
    /// Implements `com.atproto.repo.getRecord`.
    pub fn get_record(
        &self,
        repo: &AtIdentifier,
        collection: &Nsid,
        rkey: &RecordKey,
        cid: Option<CidV1>,
    ) -> PdsResult<GetRecordOutput> {
        let acct = self.resolve_local_account(repo)?;
        Self::ensure_repo_active(&acct)?;
        let rec = self
            .inner
            .store
            .get_record(&acct.did, collection, rkey)?
            .ok_or_else(|| {
                PdsError::RecordNotFound(format!("record '{collection}/{rkey}' not found"))
            })?;
        if let Some(expected_cid) = cid
            && rec.cid != expected_cid
        {
            return Err(PdsError::RecordNotFound(format!(
                "record CID mismatch: expected {expected_cid}, found {}",
                rec.cid
            )));
        }
        let uri = AtUri::new(acct.did.into(), Some(rec.collection), Some(rec.rkey))?;
        Ok(GetRecordOutput {
            uri,
            cid: Some(rec.cid),
            value: rec.record_json,
        })
    }

    /// Implements `com.atproto.repo.listRecords`.
    pub fn list_records(
        &self,
        repo: &AtIdentifier,
        collection: &Nsid,
        limit: Option<usize>,
        cursor: Option<&str>,
        reverse: bool,
    ) -> PdsResult<ListRecordsOutput> {
        let acct = self.resolve_local_account(repo)?;
        Self::ensure_repo_active(&acct)?;
        let (rows, next_cursor) = self.inner.store.list_records(
            &acct.did,
            collection,
            limit.unwrap_or(50),
            cursor,
            reverse,
        )?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let uri = AtUri::new(row.did.into(), Some(row.collection), Some(row.rkey))?;
            records.push(RecordEntry {
                uri,
                cid: row.cid,
                value: row.record_json,
            });
        }
        Ok(ListRecordsOutput {
            cursor: next_cursor,
            records,
        })
    }

    /// Implements `com.atproto.repo.importRepo` (requires `com.atproto.access`) and emits `#sync`.
    pub fn import_repo(&self, auth: &AuthAccount, car_bytes: &[u8]) -> PdsResult<CommitMeta> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot import repository data".to_owned(),
            ));
        }
        let lock = self.repo_lock(&auth.did);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        let signing_key =
            decrypt_signing_key(&acct.signing_key_enc, &self.inner.config.jwt_secret)?;
        let (meta, sync_car) = import_repo_car(
            &self.inner.store,
            &auth.did,
            &signing_key,
            &self.inner.tid_gen,
            car_bytes,
        )?;
        let did_doc = acct.did_document().ok();
        let now = Datetime::now();
        self.inner.sequencer.emit(
            auth.did.clone(),
            Some(meta.rev.clone()),
            did_doc,
            now.clone(),
            |seq| {
                SubscribeReposMessage::Sync(SyncEvent {
                    seq,
                    did: auth.did.clone(),
                    blocks: AtBytes(sync_car.clone()),
                    rev: meta.rev.clone(),
                    time: now.clone(),
                })
            },
        )?;
        self.inner.crawlers.notify_of_update();
        Ok(meta)
    }

    /// Implements `com.atproto.repo.uploadBlob` (stores in temp storage until referenced by a record).
    pub fn upload_blob(
        &self,
        auth: &AuthAccount,
        mime_type: &str,
        bytes: &[u8],
    ) -> PdsResult<UploadBlobOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        Self::ensure_repo_active(&acct)?;
        if bytes.len() as u64 > self.inner.config.blob_upload_limit {
            return Err(PdsError::PayloadTooLarge(format!(
                "blob size {} exceeds PDS limit {}",
                bytes.len(),
                self.inner.config.blob_upload_limit
            )));
        }
        let raw_mime = mime_type
            .split(';')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream");
        let clean_mime = if raw_mime.eq_ignore_ascii_case("application/octet-stream") {
            sniff_media_mime(bytes).unwrap_or(raw_mime)
        } else {
            raw_mime
        };
        let blob_ref = BlobRef::from_bytes(bytes, clean_mime)?;
        self.inner
            .store
            .store_temp_blob(&auth.did, &blob_ref.ref_cid, clean_mime, bytes)?;
        Ok(UploadBlobOutput { blob: blob_ref })
    }

    /// Implements `com.atproto.repo.listMissingBlobs`.
    pub fn list_missing_blobs(
        &self,
        auth: &AuthAccount,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> PdsResult<ListMissingBlobsOutput> {
        let (rows, next_cursor) =
            self.inner
                .store
                .list_missing_blobs(&auth.did, limit.unwrap_or(500), cursor)?;
        let blobs = rows
            .into_iter()
            .map(|(cid, record_uri)| RecordBlob { cid, record_uri })
            .collect();
        Ok(ListMissingBlobsOutput {
            cursor: next_cursor,
            blobs,
        })
    }

    /// Implements `com.atproto.identity.resolveHandle`.
    pub fn resolve_handle(&self, handle: &str) -> PdsResult<Did> {
        let parsed = Handle::parse(handle)?;
        let acct = self
            .inner
            .store
            .get_account_by_handle(parsed.as_str())?
            .ok_or_else(|| {
                PdsError::InvalidRequest(format!("unable to resolve handle '{parsed}'"))
            })?;
        Ok(acct.did)
    }

    /// Implements `com.atproto.identity.updateHandle` (requires `com.atproto.access`) and emits `#identity`.
    pub fn update_handle(&self, auth: &AuthAccount, new_handle: Handle) -> PdsResult<()> {
        if auth.scope != SCOPE_ACCESS {
            return Err(PdsError::Forbidden(
                "app passwords cannot update account handle".to_owned(),
            ));
        }
        let normalized = new_handle.normalize();
        self.validate_handle_policy(&normalized)?;
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        let new_doc = build_account_did_document(
            &acct.did,
            &normalized,
            &acct.signing_key_multikey,
            &self.inner.config.public_url,
        );
        let new_doc_json = serde_json::to_string(&new_doc)?;
        self.inner
            .store
            .update_account_handle(&auth.did, &normalized, &new_doc_json)?;

        let now = Datetime::now();
        self.inner.sequencer.emit(
            auth.did.clone(),
            None,
            Some(new_doc),
            now.clone(),
            |seq| {
                SubscribeReposMessage::Identity(IdentityEvent {
                    seq,
                    did: auth.did.clone(),
                    time: now.clone(),
                    handle: Some(normalized.clone()),
                })
            },
        )?;
        Ok(())
    }

    /// Implements `com.atproto.identity.getRecommendedDidCredentials`.
    pub fn get_recommended_did_credentials(
        &self,
        auth: &AuthAccount,
    ) -> PdsResult<GetRecommendedDidCredentialsOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("account '{}' not found", auth.did)))?;
        let vk = VerifyingKey::from_multikey(&acct.signing_key_multikey)?;
        Ok(GetRecommendedDidCredentialsOutput {
            rotation_keys: Some(vec![vk.to_did_key()]),
            also_known_as: Some(vec![format!("at://{}", acct.handle.normalized_str())]),
            verification_methods: Some(serde_json::json!({
                "atproto": vk.to_did_key()
            })),
            services: Some(serde_json::json!({
                "atproto_pds": {
                    "type": "AtprotoPersonalDataServer",
                    "endpoint": self.inner.config.public_url.trim_end_matches('/')
                }
            })),
        })
    }

    /// Implements `app.bsky.actor.getPreferences`.
    pub fn get_preferences(&self, auth: &AuthAccount) -> PdsResult<Vec<Preferences>> {
        if let Some(prefs) = self.inner.store.get_stored_preferences(&auth.did)? {
            return Ok(prefs);
        }
        Ok(vec![Preferences::SavedFeedsPrefV2(
            atproto_core::lexicon::app_bsky::actor::SavedFeedsPrefV2 {
                items: vec![
                    atproto_core::lexicon::app_bsky::actor::SavedFeed {
                        id: "following".to_owned(),
                        feed_type: "timeline".to_owned(),
                        value: "following".to_owned(),
                        pinned: true,
                    },
                    atproto_core::lexicon::app_bsky::actor::SavedFeed {
                        id: "discover".to_owned(),
                        feed_type: "feed".to_owned(),
                        value: format!(
                            "at://{}/app.bsky.feed.generator/discover",
                            self.inner.config.service_did
                        ),
                        pinned: true,
                    },
                ],
            },
        )])
    }

    /// Implements `app.bsky.actor.putPreferences`.
    pub fn put_preferences(&self, auth: &AuthAccount, prefs: &[Preferences]) -> PdsResult<()> {
        for pref in prefs {
            pref.validate()?;
        }
        self.inner.store.put_preferences(&auth.did, prefs)
    }
}

impl PdsService {
    /// Implements `com.atproto.sync.getRepo` (CARv1).
    pub fn sync_get_repo(&self, did: &Did, since: Option<&Tid>) -> PdsResult<Vec<u8>> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        export_repo_car(&self.inner.store, did, since)
    }

    /// Implements `com.atproto.sync.getBlocks` (CARv1).
    pub fn sync_get_blocks(&self, did: &Did, cids: &[CidV1]) -> PdsResult<Vec<u8>> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        export_blocks_car(&self.inner.store, did, cids)
    }

    /// Implements `com.atproto.sync.getRecord` (CARv1 Merkle proof).
    pub fn sync_get_record(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: &RecordKey,
    ) -> PdsResult<Vec<u8>> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        export_record_proof_car(&self.inner.store, did, collection, rkey)
    }

    /// Implements `com.atproto.sync.getBlob` (rejects unreferenced temporary blobs!).
    pub fn sync_get_blob(&self, did: &Did, cid: &CidV1) -> PdsResult<(String, Vec<u8>)> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        let (blob, bytes) = self
            .inner
            .store
            .get_blob_with_bytes(did, cid)?
            .ok_or_else(|| PdsError::BlobNotFound(format!("blob {cid} not found")))?;
        if blob.ref_count <= 0 {
            return Err(PdsError::BlobNotFound(format!(
                "blob {cid} is not referenced by any committed record"
            )));
        }
        Ok((blob.mime_type, bytes))
    }

    /// Implements `com.atproto.sync.listBlobs` (returns ONLY referenced blobs).
    pub fn sync_list_blobs(
        &self,
        did: &Did,
        _since: Option<&Tid>,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> PdsResult<ListBlobsOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        let (cids, next_cursor) = self.inner.store.list_referenced_blobs(
            did,
            limit.unwrap_or(500),
            cursor,
        )?;
        Ok(ListBlobsOutput {
            cursor: next_cursor,
            cids,
        })
    }

    /// Implements `com.atproto.sync.listRepos`.
    pub fn sync_list_repos(
        &self,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> PdsResult<ListReposOutput> {
        let (rows, next_cursor) = self
            .inner
            .store
            .list_repos(limit.unwrap_or(500), cursor)?;
        let repos = rows
            .into_iter()
            .map(|r| RepoRef {
                did: r.did,
                head: r.commit_cid,
                rev: r.rev,
                active: Some(r.active),
                status: r.status,
            })
            .collect();
        Ok(ListReposOutput {
            cursor: next_cursor,
            repos,
        })
    }

    /// Implements `com.atproto.sync.getLatestCommit`.
    pub fn sync_get_latest_commit(&self, did: &Did) -> PdsResult<GetLatestCommitOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Self::ensure_repo_active(&acct)?;
        let root = self
            .inner
            .store
            .get_repo_root(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        Ok(GetLatestCommitOutput {
            cid: root.commit_cid,
            rev: root.rev,
        })
    }

    /// Implements `com.atproto.sync.getRepoStatus`.
    pub fn sync_get_repo_status(&self, did: &Did) -> PdsResult<GetRepoStatusOutput> {
        let acct = self
            .inner
            .store
            .get_account_by_did(did)?
            .ok_or_else(|| PdsError::RepoNotFound(format!("repo '{did}' not found")))?;
        let rev = self.inner.store.get_repo_root(did)?.map(|r| r.rev);
        Ok(GetRepoStatusOutput {
            did: acct.did,
            active: acct.active,
            status: acct.status,
            rev,
        })
    }

    /// Builds a [`crate::proxy::ProxyViewerContext`] with freshly minted ES256K service auth JWT
    /// and local repository records for Read-After-Write overlay.
    pub(crate) fn build_proxy_viewer_context(
        &self,
        auth: &AuthAccount,
        target_aud: &str,
        nsid: &str,
    ) -> PdsResult<crate::proxy::ProxyViewerContext> {
        let service_auth = self.get_service_auth(auth, target_aud, None, Some(nsid))?;
        let acct = self
            .inner
            .store
            .get_account_by_did(&auth.did)?
            .ok_or_else(|| PdsError::InvalidToken("account not found".to_owned()))?;
        let local_rev = self.inner.store.get_repo_root(&auth.did)?.map(|r| r.rev);
        let profile_col = Nsid::parse("app.bsky.actor.profile")?;
        let self_rkey = RecordKey::parse("self")?;
        let local_profile = self
            .inner
            .store
            .get_record(&auth.did, &profile_col, &self_rkey)?
            .map(|r| r.record_json);
        let all_recs = self.inner.store.list_all_records_for_did(&auth.did)?;
        let local_records = all_recs
            .into_iter()
            .map(|r| LocalRepoRecord {
                uri: format!("at://{}/{}/{}", r.did, r.collection, r.rkey),
                collection: r.collection,
                rkey: r.rkey,
                cid: r.cid,
                value: r.record_json,
                indexed_at: r.indexed_at.as_str().to_owned(),
            })
            .collect();
        Ok(crate::proxy::ProxyViewerContext {
            did: acct.did,
            handle: acct.handle,
            service_auth_jwt: service_auth.token,
            local_rev,
            local_profile,
            local_records,
        })
    }
}

fn sniff_media_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        Some("video/mp4")
    } else {
        None
    }
}

//! [`MemoryPort`] over the in-process mindcore SPOKE adapter.
//!
//! The port borrows the caller's guarded workspace pool and drives
//! `mindcore_runtime::spoke::MemoryAdapter` inside
//! `nexus_local_db::begin_immediate` transactions. Journal-staged writes follow
//! the three-step protocol: tx1 stages the intent and receipt, the publisher
//! installs the staged file effects, tx2 settles the intent and receipt.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::SpaceId;
use mindcore_base::ir::{
    MemoryGrantRow, MemoryJournalRow, MemoryProfileRow, MemoryProviderMetaRow, MemoryRepository,
    MemorySpaceRow,
};
use mindcore_runtime::spoke::{content_digest, MemoryAdapter, MemoryStage, Tx};
use mindcore_sqlite::SqliteMemoryRepository;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};
use spoke_operations::{MemoryPort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{
    MemoryCandidatesDismissRequest, MemoryCandidatesDismissResponse, MemoryCandidatesGetRequest,
    MemoryCandidatesGetResponse, MemoryCandidatesListRequest, MemoryCandidatesListResponse,
    MemoryCandidatesReviewRequest, MemoryCandidatesReviewResponse, MemoryCaptureRequest,
    MemoryCaptureResponse, MemoryDescribeRequest, MemoryDescribeResponse,
    MemoryExportsCreateRequest, MemoryExportsCreateResponse, MemoryExportsGetRequest,
    MemoryExportsGetResponse, MemoryGrantsGrantRequest, MemoryGrantsGrantResponse,
    MemoryGrantsListRequest, MemoryGrantsListResponse, MemoryGrantsRevokeRequest,
    MemoryGrantsRevokeResponse, MemoryImportsActivateRequest, MemoryImportsActivateResponse,
    MemoryImportsDiscardRequest, MemoryImportsDiscardResponse, MemoryImportsStageRequest,
    MemoryImportsStageResponse, MemoryProfileGetRequest, MemoryProfileGetResponse,
    MemoryProfileUpdateRequest, MemoryProfileUpdateResponse, MemoryRecallRequest,
    MemoryRecallResponse, MemoryReceiptsGetRequest, MemoryReceiptsGetResponse,
    MemoryRecordsCreateRequest, MemoryRecordsCreateResponse, MemoryRecordsDeleteRequest,
    MemoryRecordsDeleteResponse, MemoryRecordsGetRequest, MemoryRecordsGetResponse,
    MemoryRecordsListRequest, MemoryRecordsListResponse, MemoryRecordsPromoteRequest,
    MemoryRecordsPromoteResponse, MemoryRecordsUpdateRequest, MemoryRecordsUpdateResponse,
    MemoryReflectionsGenerateRequest, MemoryReflectionsGenerateResponse,
    MemoryReflectionsListRequest, MemoryReflectionsListResponse, MemoryReflectionsStateRequest,
    MemoryReflectionsStateResponse, MemorySpacesCreateRequest, MemorySpacesCreateResponse,
    MemorySpacesFreezeRequest, MemorySpacesFreezeResponse, MemorySpacesListRequest,
    MemorySpacesListResponse, MemorySpacesUnfreezeRequest, MemorySpacesUnfreezeResponse,
    MemorySubjectsEnsureRequest, MemorySubjectsEnsureResponse, MemorySubjectsFenceRequest,
    MemorySubjectsFenceResponse, MemorySubjectsGetRequest, MemorySubjectsGetResponse, Principal,
};
use sqlx::SqlitePool;

use crate::errors::MemoryError;
use crate::journal::{
    EffectPublisher, StagedFilePublisher, RECOVERY_BOUND, STATE_APPLIED, STATE_DEFERRED,
    STATE_PENDING, STATE_QUARANTINED,
};

/// The single local space provisioned for a Creator workspace.
pub const LOCAL_SPACE_ID: &str = "spc_local_default";
/// `authority_host_id` of the single authoritative local provider.
pub const LOCAL_AUTHORITY_HOST_ID: &str = "nexus-local";
/// §7.0.7 page bound: the caller's `limit` defaults to and may never exceed it.
pub const MAX_PAGE_SIZE_BOUND: NonZeroU64 = match NonZeroU64::new(100) {
    Some(bound) => bound,
    None => panic!("max_page_size must be positive"),
};

const DEFAULT_SPACE_DISPLAY_NAME: &str = "Local memory";
/// `memory_provider_meta` key prefix for the promotion-retry invalidation row.
const SOUL_INVALIDATION_KEY_PREFIX: &str = "soul_invalidation";
/// `memory_provider_meta` key prefix for the durable recovery cursor.
const RECOVERY_CURSOR_KEY_PREFIX: &str = "memory_recovery_cursor";

/// The Nexus-owned `MemoryPort` implementation backed by mindcore 0.6.2.
pub struct MindcoreMemoryPort {
    pool: SqlitePool,
    adapter: MemoryAdapter,
    publisher: Arc<dyn EffectPublisher>,
    writable: bool,
    recovery_needed: AtomicBool,
}

fn read_only(op: &'static str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: format!("{op}: memory port is read-only"),
        details: None,
    }
}

const fn internal(message: String) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message,
        details: None,
    }
}

const fn uncertain(message: String) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::OutcomeUncertain,
        message,
        details: None,
    }
}

fn decode<T: DeserializeOwned>(body: Value, op: &'static str) -> SpokeResult<T> {
    match serde_json::from_value(body) {
        Ok(value) => SpokeResult::Ok(value),
        Err(error) => SpokeResult::Reject(internal(format!("{op}: decode response: {error}"))),
    }
}

/// One caller-derived string as a front-matter scalar, matching mindcore's
/// `effects::yaml_str` so the predecessor digest is byte-identical.
fn yaml_str(value: &str) -> String {
    static YAML_WORDS: &[&str] = &[
        "y", "yes", "n", "no", "true", "false", "on", "off", "null", "none", "~",
    ];
    let bare = !value.is_empty()
        && value
            .chars()
            .next()
            .is_some_and(|head| head.is_ascii_alphabetic() || head == '_')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !YAML_WORDS.contains(&value.to_ascii_lowercase().as_str());
    if bare {
        value.to_string()
    } else {
        serde_json::to_string(value).expect("a string serializes")
    }
}

/// The profile projection mindcore's `effects::profile_effect` renders, used
/// to digest the previous projection before a replacement.
fn profile_projection(row: &MemoryProfileRow) -> String {
    let document = serde_json::to_string(&row.document).unwrap_or_else(|_| "{}".to_string());
    format!(
        "---\nspace_id: {}\nsubject_id: {}\nprofile_kind: {}\nupdated_by: {}\n\
         revision: {}\ncreated_at: {}\nupdated_at: {}\n---\n\n{document}\n",
        yaml_str(row.space_id.as_str()),
        yaml_str(row.subject_id.as_str()),
        yaml_str(&row.profile_kind),
        yaml_str(row.updated_by.as_str()),
        row.revision,
        row.created_at,
        row.updated_at
    )
}

fn transfer_refusal<T>(op: &'static str) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::CapabilityPortMissing,
        message: format!("{op} is not served by this provider build"),
        details: None,
    })
}

/// Begin a write transaction, encode the request, run one adapter op and finish
/// it through the staged helper. A read-only port refuses every write.
macro_rules! port_write {
    ($self:ident, $op:literal, $method:ident, $principal:ident, $request:ident) => {{
        $self.recover_if_needed().await;
        if !$self.writable {
            return SpokeResult::Reject(read_only($op));
        }
        let mut tx = match nexus_local_db::begin_immediate(&$self.pool).await {
            Ok(tx) => tx,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{}: begin: {error}", $op)));
            }
        };
        let raw = match serde_json::to_value(&$request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{}: encode request: {error}", $op)));
            }
        };
        let stage = $self.adapter.$method(&mut tx, $principal, raw).await;
        $self.staged($op, tx, stage).await
    }};
}

/// Begin a deferred read transaction, encode the request, run one adapter op
/// and finish it through the read helper.
macro_rules! port_read {
    ($self:ident, $op:literal, $method:ident, $principal:ident, $request:ident) => {{
        $self.recover_if_needed().await;
        let mut tx = match $self.pool.begin().await {
            Ok(tx) => tx,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{}: begin: {error}", $op)));
            }
        };
        let raw = match serde_json::to_value(&$request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{}: encode request: {error}", $op)));
            }
        };
        let stage = $self.adapter.$method(&mut tx, $principal, raw).await;
        $self.read($op, tx, stage).await
    }};
}

impl MindcoreMemoryPort {
    /// Open the port over the caller's guarded pool, provision the local space
    /// and its bootstrap `admin` grant, then run bounded journal recovery.
    ///
    /// `pool` must come from `nexus_local_db::open_pool` / `open_guarded_pool`
    /// (or an admitted pool); this constructor never builds one.
    ///
    /// # Errors
    /// The error from provisioning the local space and grant, or from the
    /// initial journal recovery pass.
    pub async fn open(
        pool: SqlitePool,
        creator_id: &str,
        file_root: PathBuf,
        writable: bool,
    ) -> Result<Self, MemoryError> {
        let publisher: Arc<dyn EffectPublisher> = Arc::new(StagedFilePublisher::new(file_root));
        Self::open_with_publisher(pool, creator_id, publisher, writable).await
    }

    /// As [`Self::open`] with an explicit effect publisher.
    ///
    /// # Errors
    /// The error from provisioning the local space and grant, or from the
    /// initial journal recovery pass.
    pub async fn open_with_publisher(
        pool: SqlitePool,
        creator_id: &str,
        publisher: Arc<dyn EffectPublisher>,
        writable: bool,
    ) -> Result<Self, MemoryError> {
        let port = Self {
            pool,
            adapter: MemoryAdapter::new(true),
            publisher,
            writable,
            recovery_needed: AtomicBool::new(false),
        };
        if writable {
            port.provision(creator_id).await?;
            let remaining = port.recover_journal().await;
            port.recovery_needed.store(remaining, Ordering::Release);
        }
        Ok(port)
    }

    /// The space this port serves.
    #[must_use]
    pub const fn space_id(&self) -> &str {
        LOCAL_SPACE_ID
    }

    /// Whether this port may write (`false` for a read-only open).
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        self.writable
    }

    /// The advertised §7.0.7 page bound.
    #[must_use]
    pub const fn page_size(&self) -> NonZeroU64 {
        MAX_PAGE_SIZE_BOUND
    }

    /// Borrow the port's effect publisher.
    #[must_use]
    pub fn publisher(&self) -> Arc<dyn EffectPublisher> {
        Arc::clone(&self.publisher)
    }

    /// Mark journal recovery needed after a publication or settlement failure
    /// left an unsettled `memory_journal` row.
    pub fn mark_recovery_needed(&self) {
        if self.writable {
            self.recovery_needed.store(true, Ordering::Release);
        }
    }

    /// Re-drive pending journal recovery when an earlier publication or
    /// settlement failed, matching `MemoryPort` entry behavior.
    pub async fn run_recovery_if_needed(&self) {
        if self.writable {
            self.recover_if_needed().await;
        }
    }

    /// §7.0.6 provisioning: ensure the local space row and the creator's
    /// `admin` grant exist, keyed on their deterministic ids.
    async fn provision(&self, creator_id: &str) -> Result<(), MemoryError> {
        let at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let grant_id = format!("grt_bootstrap_{creator_id}");
        let provision_error = |error: &dyn std::fmt::Display| {
            MemoryError::Journal(format!("memory provision: {error}"))
        };
        let mut tx = nexus_local_db::begin_immediate(&self.pool)
            .await
            .map_err(|error| provision_error(&error))?;
        let space = SpaceId::new(LOCAL_SPACE_ID);
        let repository = SqliteMemoryRepository;
        if repository
            .space(&mut tx, &space)
            .await
            .map_err(|error| provision_error(&error))?
            .is_none()
        {
            let row = MemorySpaceRow {
                space_id: space.clone(),
                display_name: Some(DEFAULT_SPACE_DISPLAY_NAME.to_string()),
                authority_host_id: LOCAL_AUTHORITY_HOST_ID.to_string(),
                authority_generation: 1,
                status: "active".to_string(),
                revision: Number::from(1),
                created_at: at.clone(),
                pending_receipts: 0,
            };
            repository
                .insert_space(&mut tx, &row)
                .await
                .map_err(|error| provision_error(&error))?;
        }
        if repository
            .grant(&mut tx, &space, &grant_id)
            .await
            .map_err(|error| provision_error(&error))?
            .is_none()
        {
            let row = MemoryGrantRow {
                grant_id: grant_id.clone(),
                space_id: space,
                subject_id: None,
                principal_id: CallerId::new(creator_id),
                capabilities: vec!["admin".to_string()],
                context_ids: Vec::new(),
                shared_access: false,
                expires_at: None,
                revoked_at: None,
                revision: Number::from(1),
                created_at: at,
                extensions: Map::new(),
            };
            repository
                .insert_grant(&mut tx, &row)
                .await
                .map_err(|error| provision_error(&error))?;
        }
        tx.commit()
            .await
            .map_err(|error| MemoryError::Journal(format!("memory provision commit: {error}")))
    }

    /// Re-drive journal recovery on the next operation when an earlier
    /// publication or settlement left an intent unsettled.
    async fn recover_if_needed(&self) {
        if self.recovery_needed.swap(false, Ordering::AcqRel) {
            let remaining = self.recover_journal().await;
            if remaining {
                self.recovery_needed.store(true, Ordering::Release);
            }
        }
    }

    /// `memory_provider_meta` key of one record's promotion-retry row.
    fn soul_invalidation_key(&self, record_id: &str) -> String {
        format!(
            "{SOUL_INVALIDATION_KEY_PREFIX}:{}:{record_id}",
            self.space_id()
        )
    }

    /// Remember the binding a committed promotion must invalidate, so a retry
    /// after an interrupted invalidation still clears that scope (R4-F3).
    ///
    /// # Errors
    /// The error from starting the write transaction, writing the metadata row,
    /// or committing it.
    pub async fn record_soul_invalidation(
        &self,
        record_id: &str,
        binding_id: &str,
    ) -> Result<(), MemoryError> {
        let key = self.soul_invalidation_key(record_id);
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut tx = nexus_local_db::begin_immediate(&self.pool)
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation begin: {error}")))?;
        SqliteMemoryRepository
            .put_provider_meta(
                &mut tx,
                &MemoryProviderMetaRow {
                    key,
                    value: binding_id.to_string(),
                    updated_at: now,
                },
            )
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation write: {error}")))?;
        tx.commit()
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation commit: {error}")))
    }

    /// The binding an interrupted promotion invalidation still owes, if any.
    ///
    /// # Errors
    /// The error from starting the read transaction or reading the metadata row.
    pub async fn soul_invalidation_binding(
        &self,
        record_id: &str,
    ) -> Result<Option<String>, MemoryError> {
        let key = self.soul_invalidation_key(record_id);
        let space = SpaceId::new(LOCAL_SPACE_ID);
        let mut tx =
            self.pool.begin().await.map_err(|error| {
                MemoryError::Journal(format!("soul invalidation read: {error}"))
            })?;
        let row = SqliteMemoryRepository
            .provider_meta(&mut tx, &space, &key)
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation read: {error}")))?;
        Ok(row.map(|row| row.value))
    }

    /// Clear the promotion-retry row once its invalidation ran.
    ///
    /// # Errors
    /// The error from starting the write transaction, deleting the metadata row,
    /// or committing it.
    pub async fn clear_soul_invalidation(&self, record_id: &str) -> Result<(), MemoryError> {
        let key = self.soul_invalidation_key(record_id);
        let space = SpaceId::new(LOCAL_SPACE_ID);
        let mut tx = nexus_local_db::begin_immediate(&self.pool)
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation clear: {error}")))?;
        SqliteMemoryRepository
            .delete_provider_meta(&mut tx, &space, &key)
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation clear: {error}")))?;
        tx.commit()
            .await
            .map_err(|error| MemoryError::Journal(format!("soul invalidation clear: {error}")))
    }

    /// Replace one unsettled intent's lifecycle state under its observed state.
    async fn set_intent_state(&self, intent: &MemoryJournalRow, state: &str) -> Result<(), String> {
        let mut row = intent.clone();
        row.state = state.to_string();
        row.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut tx = nexus_local_db::begin_immediate(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        let updated = SqliteMemoryRepository
            .update_journal_intent(&mut tx, &row, &intent.state)
            .await
            .map_err(|error| error.to_string())?;
        if !updated {
            return Err("journal intent moved before its recovery state was recorded".to_string());
        }
        tx.commit().await.map_err(|error| error.to_string())
    }

    /// Settle one published intent: reset a deferred intent to `pending` (the
    /// only state `settle_journal` accepts), then commit the settlement.
    async fn settle_intent(
        &self,
        space: &SpaceId,
        intent: &MemoryJournalRow,
    ) -> Result<(), String> {
        if intent.state != STATE_PENDING {
            self.set_intent_state(intent, STATE_PENDING).await?;
        }
        let mut tx = nexus_local_db::begin_immediate(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        match self
            .adapter
            .settle_journal(&mut tx, space, &intent.receipt_id)
            .await
        {
            SpokeResult::Ok(_) => tx.commit().await.map_err(|error| error.to_string()),
            SpokeResult::Reject(reject) => Err(reject.message),
        }
    }

    /// One bounded recovery pass over unsettled journal intents, rotating a
    /// durable cursor across passes so a persistently failing head cannot
    /// starve the tail. Quarantined intents are terminal and skipped; a
    /// quarantining or failing target records its state and is retried or
    /// skipped on a later pass. Returns whether work remains unsettled.
    #[allow(clippy::too_many_lines)]
    async fn recover_journal(&self) -> bool {
        let space = SpaceId::new(LOCAL_SPACE_ID.to_string());
        let repository = SqliteMemoryRepository;
        let cursor_key = format!("{RECOVERY_CURSOR_KEY_PREFIX}:{LOCAL_SPACE_ID}");
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return true;
            }
        };
        let cursor: i64 = match repository.provider_meta(&mut tx, &space, &cursor_key).await {
            Ok(Some(row)) => row.value.parse().unwrap_or(0),
            Ok(None) => 0,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return true;
            }
        };
        let rows: Vec<(i64, String)> = match sqlx::query_as(
            "SELECT seq, receipt_id FROM memory_journal \
             WHERE space_id = ? AND state NOT IN ('applied', 'quarantined') AND seq > ? \
             ORDER BY seq LIMIT ?",
        )
        .bind(space.as_str())
        .bind(cursor)
        .bind(RECOVERY_BOUND)
        .fetch_all(&mut *tx)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return true;
            }
        };
        let rows = if rows.is_empty() && cursor > 0 {
            match sqlx::query_as(
                "SELECT seq, receipt_id FROM memory_journal \
                 WHERE space_id = ? AND state NOT IN ('applied', 'quarantined') \
                 ORDER BY seq LIMIT ?",
            )
            .bind(space.as_str())
            .bind(RECOVERY_BOUND)
            .fetch_all(&mut *tx)
            .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(?error, "memory journal recovery scan skipped");
                    return true;
                }
            }
        } else {
            rows
        };
        if rows.is_empty() {
            return false;
        }
        let mut intents = Vec::with_capacity(rows.len());
        for (_, receipt_id) in &rows {
            match repository.journal_by_receipt(&mut tx, receipt_id).await {
                Ok(Some(intent))
                    if intent.state != STATE_APPLIED && intent.state != STATE_QUARANTINED =>
                {
                    intents.push(intent);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%receipt_id, ?error, "memory journal intent unreadable");
                }
            }
        }
        let last_seq = rows.last().map_or(cursor, |(seq, _)| *seq);
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        if let Err(error) = repository
            .put_provider_meta(
                &mut tx,
                &MemoryProviderMetaRow {
                    key: cursor_key,
                    value: last_seq.to_string(),
                    updated_at: now,
                },
            )
            .await
        {
            tracing::warn!(?error, "memory journal recovery cursor not saved");
        }
        if let Err(error) = tx.commit().await {
            tracing::warn!(?error, "memory journal recovery scan commit failed");
            return true;
        }
        let mut work_remains = false;
        for intent in intents {
            match self
                .publisher
                .recover(&intent.receipt_id, &intent.targets)
                .await
            {
                Ok(()) => {
                    if let Err(error) = self.settle_intent(&space, &intent).await {
                        tracing::warn!(%intent.receipt_id, %error, "memory journal settle skipped");
                        work_remains = true;
                    }
                }
                Err(MemoryError::Quarantined(reason)) => {
                    tracing::warn!(%intent.receipt_id, %reason, "memory journal intent quarantined");
                    if let Err(error) = self.set_intent_state(&intent, STATE_QUARANTINED).await {
                        tracing::warn!(
                            %intent.receipt_id,
                            %error,
                            "memory journal quarantine state not saved"
                        );
                        work_remains = true;
                    }
                }
                Err(error) => {
                    tracing::warn!(%intent.receipt_id, %error, "memory journal recovery deferred");
                    if let Err(state_error) = self.set_intent_state(&intent, STATE_DEFERRED).await {
                        tracing::warn!(
                            %intent.receipt_id,
                            %state_error,
                            "memory journal deferred state not saved"
                        );
                    }
                    work_remains = true;
                }
            }
        }
        if work_remains {
            return true;
        }
        let remaining = sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM memory_journal \
             WHERE space_id = ? AND state NOT IN ('applied', 'quarantined') LIMIT 1",
        )
        .bind(space.as_str())
        .fetch_optional(&self.pool)
        .await;
        match remaining {
            Ok(None) => false,
            Ok(Some(_)) => true,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                true
            }
        }
    }

    /// Commit a read op's `Ready` stage and decode its pinned response.
    async fn read<T: DeserializeOwned>(
        &self,
        op: &'static str,
        tx: Tx<'_>,
        stage: SpokeResult<MemoryStage>,
    ) -> SpokeResult<T> {
        match stage {
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            SpokeResult::Ok(MemoryStage::Ready(body)) => match tx.commit().await {
                Ok(()) => decode(body, op),
                Err(error) => {
                    SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")))
                }
            },
            SpokeResult::Ok(_) => {
                SpokeResult::Reject(internal(format!("{op}: unexpected staged outcome")))
            }
        }
    }

    /// Finish one staged write: `Ready` commits as-is; `JournalPending` reads
    /// the staged targets before settlement scrubs them, commits tx1, publishes
    /// the files, then settles the intent and receipt in tx2.
    async fn staged<T: DeserializeOwned>(
        &self,
        op: &'static str,
        tx: Tx<'_>,
        stage: SpokeResult<MemoryStage>,
    ) -> SpokeResult<T> {
        self.staged_with_prior(op, tx, stage, None).await
    }

    /// [`Self::staged`] with an optional predecessor digest patched into any
    /// profile effect mindcore emitted without one.
    #[allow(clippy::too_many_lines)]
    async fn staged_with_prior<T: DeserializeOwned>(
        &self,
        op: &'static str,
        mut tx: Tx<'_>,
        stage: SpokeResult<MemoryStage>,
        prior: Option<String>,
    ) -> SpokeResult<T> {
        let (space, receipt_id) = match stage {
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            SpokeResult::Ok(MemoryStage::Ready(body)) => {
                return match tx.commit().await {
                    Ok(()) => decode(body, op),
                    Err(error) => {
                        SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")))
                    }
                };
            }
            SpokeResult::Ok(MemoryStage::JournalPending { space, receipt_id }) => {
                (space, receipt_id)
            }
            SpokeResult::Ok(MemoryStage::ReflectionPending(_)) => {
                return SpokeResult::Reject(internal(format!("{op}: unexpected reflection lease")));
            }
        };
        let mut intent = match SqliteMemoryRepository
            .journal_by_receipt(&mut tx, &receipt_id)
            .await
        {
            Ok(Some(intent)) => intent,
            Ok(None) => {
                return SpokeResult::Reject(internal(format!(
                    "{op}: journal intent {receipt_id} missing"
                )));
            }
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "{op}: read journal intent: {error}"
                )));
            }
        };
        if let Some(prior) = prior {
            let mut patched = false;
            for effect in &mut intent.targets {
                let is_profile = effect
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| path.starts_with("profiles/"));
                if is_profile && effect.get("prior").is_none_or(Value::is_null) {
                    if let Some(object) = effect.as_object_mut() {
                        object.insert("prior".to_string(), Value::String(prior.clone()));
                        patched = true;
                    }
                }
            }
            // Persist the patched predecessor digest in tx1 so recovery reads
            // the same targets the publisher receives (W-2).
            if patched {
                intent.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
                match SqliteMemoryRepository
                    .update_journal_intent(&mut tx, &intent, STATE_PENDING)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        return SpokeResult::Reject(uncertain(format!(
                            "{op}: journal intent moved before publication"
                        )));
                    }
                    Err(error) => {
                        return SpokeResult::Reject(internal(format!(
                            "{op}: persist journal targets: {error}"
                        )));
                    }
                }
            }
        }
        let effects = intent.targets;
        if let Err(error) = tx.commit().await {
            return SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")));
        }
        if let Err(error) = self.publisher.publish(&receipt_id, &effects).await {
            tracing::warn!(%receipt_id, %error, "memory file publication failed");
            self.recovery_needed.store(true, Ordering::Release);
            return SpokeResult::Reject(uncertain(format!("{op}: publication failed: {error}")));
        }
        let mut tx2 = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx2) => tx2,
            Err(error) => {
                self.recovery_needed.store(true, Ordering::Release);
                return SpokeResult::Reject(uncertain(format!(
                    "{op}: settle begin failed: {error}"
                )));
            }
        };
        let body = match self
            .adapter
            .settle_journal(&mut tx2, &space, &receipt_id)
            .await
        {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => {
                self.recovery_needed.store(true, Ordering::Release);
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = tx2.commit().await {
            self.recovery_needed.store(true, Ordering::Release);
            return SpokeResult::Reject(uncertain(format!("{op}: settle commit failed: {error}")));
        }
        decode(body, op)
    }
}

#[async_trait]
impl MemoryPort for MindcoreMemoryPort {
    async fn describe(
        &self,
        principal: &Principal,
        request: MemoryDescribeRequest,
    ) -> SpokeResult<MemoryDescribeResponse> {
        port_read!(self, "memory.describe", describe, principal, request)
    }

    async fn list_spaces(
        &self,
        principal: &Principal,
        request: MemorySpacesListRequest,
    ) -> SpokeResult<MemorySpacesListResponse> {
        port_read!(self, "memory.spaces.list", list_spaces, principal, request)
    }

    async fn create_space(
        &self,
        principal: &Principal,
        request: MemorySpacesCreateRequest,
    ) -> SpokeResult<MemorySpacesCreateResponse> {
        port_write!(
            self,
            "memory.spaces.create",
            create_space,
            principal,
            request
        )
    }

    async fn freeze_space(
        &self,
        principal: &Principal,
        request: MemorySpacesFreezeRequest,
    ) -> SpokeResult<MemorySpacesFreezeResponse> {
        port_write!(
            self,
            "memory.spaces.freeze",
            freeze_space,
            principal,
            request
        )
    }

    async fn unfreeze_space(
        &self,
        principal: &Principal,
        request: MemorySpacesUnfreezeRequest,
    ) -> SpokeResult<MemorySpacesUnfreezeResponse> {
        port_write!(
            self,
            "memory.spaces.unfreeze",
            unfreeze_space,
            principal,
            request
        )
    }

    async fn ensure_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsEnsureRequest,
    ) -> SpokeResult<MemorySubjectsEnsureResponse> {
        port_write!(
            self,
            "memory.subjects.ensure",
            ensure_subject,
            principal,
            request
        )
    }

    async fn get_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsGetRequest,
    ) -> SpokeResult<MemorySubjectsGetResponse> {
        port_read!(self, "memory.subjects.get", get_subject, principal, request)
    }

    async fn fence_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsFenceRequest,
    ) -> SpokeResult<MemorySubjectsFenceResponse> {
        port_write!(
            self,
            "memory.subjects.fence",
            fence_subject,
            principal,
            request
        )
    }

    async fn list_grants(
        &self,
        principal: &Principal,
        request: MemoryGrantsListRequest,
    ) -> SpokeResult<MemoryGrantsListResponse> {
        port_read!(self, "memory.grants.list", list_grants, principal, request)
    }

    async fn grant(
        &self,
        principal: &Principal,
        request: MemoryGrantsGrantRequest,
    ) -> SpokeResult<MemoryGrantsGrantResponse> {
        port_write!(self, "memory.grants.grant", grant, principal, request)
    }

    async fn revoke_grant(
        &self,
        principal: &Principal,
        request: MemoryGrantsRevokeRequest,
    ) -> SpokeResult<MemoryGrantsRevokeResponse> {
        port_write!(
            self,
            "memory.grants.revoke",
            revoke_grant,
            principal,
            request
        )
    }

    async fn capture(
        &self,
        principal: &Principal,
        request: MemoryCaptureRequest,
    ) -> SpokeResult<MemoryCaptureResponse> {
        port_write!(self, "memory.capture", capture, principal, request)
    }

    async fn list_candidates(
        &self,
        principal: &Principal,
        request: MemoryCandidatesListRequest,
    ) -> SpokeResult<MemoryCandidatesListResponse> {
        port_read!(
            self,
            "memory.candidates.list",
            list_candidates,
            principal,
            request
        )
    }

    async fn get_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesGetRequest,
    ) -> SpokeResult<MemoryCandidatesGetResponse> {
        port_read!(
            self,
            "memory.candidates.get",
            get_candidate,
            principal,
            request
        )
    }

    async fn dismiss_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesDismissRequest,
    ) -> SpokeResult<MemoryCandidatesDismissResponse> {
        port_write!(
            self,
            "memory.candidates.dismiss",
            dismiss_candidate,
            principal,
            request
        )
    }

    async fn review_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesReviewRequest,
    ) -> SpokeResult<MemoryCandidatesReviewResponse> {
        port_write!(
            self,
            "memory.candidates.review",
            review_candidate,
            principal,
            request
        )
    }

    async fn create_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsCreateRequest,
    ) -> SpokeResult<MemoryRecordsCreateResponse> {
        port_write!(
            self,
            "memory.records.create",
            create_record,
            principal,
            request
        )
    }

    async fn get_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsGetRequest,
    ) -> SpokeResult<MemoryRecordsGetResponse> {
        port_read!(self, "memory.records.get", get_record, principal, request)
    }

    async fn update_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsUpdateRequest,
    ) -> SpokeResult<MemoryRecordsUpdateResponse> {
        port_write!(
            self,
            "memory.records.update",
            update_record,
            principal,
            request
        )
    }

    async fn delete_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsDeleteRequest,
    ) -> SpokeResult<MemoryRecordsDeleteResponse> {
        port_write!(
            self,
            "memory.records.delete",
            delete_record,
            principal,
            request
        )
    }

    async fn list_records(
        &self,
        principal: &Principal,
        request: MemoryRecordsListRequest,
    ) -> SpokeResult<MemoryRecordsListResponse> {
        port_read!(
            self,
            "memory.records.list",
            list_records,
            principal,
            request
        )
    }

    async fn promote_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsPromoteRequest,
    ) -> SpokeResult<MemoryRecordsPromoteResponse> {
        port_write!(
            self,
            "memory.records.promote",
            promote_record,
            principal,
            request
        )
    }

    async fn recall(
        &self,
        principal: &Principal,
        request: MemoryRecallRequest,
    ) -> SpokeResult<MemoryRecallResponse> {
        port_read!(self, "memory.recall", recall, principal, request)
    }

    async fn get_profile(
        &self,
        principal: &Principal,
        request: MemoryProfileGetRequest,
    ) -> SpokeResult<MemoryProfileGetResponse> {
        port_read!(self, "memory.profile.get", get_profile, principal, request)
    }

    async fn update_profile(
        &self,
        principal: &Principal,
        request: MemoryProfileUpdateRequest,
    ) -> SpokeResult<MemoryProfileUpdateResponse> {
        let op = "memory.profile.update";
        self.recover_if_needed().await;
        if !self.writable {
            return SpokeResult::Reject(read_only(op));
        }
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => return SpokeResult::Reject(internal(format!("{op}: begin: {error}"))),
        };
        let raw = match serde_json::to_value(&request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{op}: encode request: {error}")));
            }
        };
        let space = SpaceId::new(request.space_id.to_string());
        let subject_id = request.subject_id.to_string();
        let profile_kind = request.profile_kind.to_string();
        let existing = match SqliteMemoryRepository
            .list_profiles(&mut tx, &space, &subject_id, &[profile_kind])
            .await
        {
            Ok(rows) => rows.into_iter().next(),
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "{op}: read existing profile: {error}"
                )));
            }
        };
        let prior = match existing {
            Some(row) => match content_digest(&profile_projection(&row)) {
                Ok(digest) => Some(digest),
                Err(message) => {
                    return SpokeResult::Reject(internal(format!(
                        "{op}: prior profile digest: {message}"
                    )));
                }
            },
            None => None,
        };
        let stage = self.adapter.update_profile(&mut tx, principal, raw).await;
        self.staged_with_prior(op, tx, stage, prior).await
    }

    async fn get_reflection_state(
        &self,
        principal: &Principal,
        request: MemoryReflectionsStateRequest,
    ) -> SpokeResult<MemoryReflectionsStateResponse> {
        port_read!(
            self,
            "memory.reflections.state",
            get_reflection_state,
            principal,
            request
        )
    }

    async fn list_reflections(
        &self,
        principal: &Principal,
        request: MemoryReflectionsListRequest,
    ) -> SpokeResult<MemoryReflectionsListResponse> {
        port_read!(
            self,
            "memory.reflections.list",
            list_reflections,
            principal,
            request
        )
    }

    async fn generate_reflection(
        &self,
        principal: &Principal,
        request: MemoryReflectionsGenerateRequest,
    ) -> SpokeResult<MemoryReflectionsGenerateResponse> {
        let op = "memory.reflections.generate";
        self.recover_if_needed().await;
        if !self.writable {
            return SpokeResult::Reject(read_only(op));
        }
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => return SpokeResult::Reject(internal(format!("{op}: begin: {error}"))),
        };
        let raw = match serde_json::to_value(&request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{op}: encode request: {error}")));
            }
        };
        let stage = self
            .adapter
            .generate_reflection(&mut tx, principal, raw)
            .await;
        let work = match stage {
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            SpokeResult::Ok(MemoryStage::Ready(body)) => {
                return match tx.commit().await {
                    Ok(()) => decode(body, op),
                    Err(error) => {
                        SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")))
                    }
                };
            }
            SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
            SpokeResult::Ok(MemoryStage::JournalPending { .. }) => {
                return SpokeResult::Reject(internal(format!("{op}: unexpected journal stage")));
            }
        };
        if let Err(error) = tx.commit().await {
            return SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")));
        }
        let effect = work.compose();
        let mut tx2 = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx2) => tx2,
            Err(error) => {
                return SpokeResult::Reject(uncertain(format!(
                    "{op}: complete begin failed: {error}"
                )));
            }
        };
        let body = match self.adapter.complete_reflection(&mut tx2, effect).await {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Err(error) = tx2.commit().await {
            return SpokeResult::Reject(uncertain(format!(
                "{op}: complete commit failed: {error}"
            )));
        }
        decode(body, op)
    }

    async fn get_receipt(
        &self,
        principal: &Principal,
        request: MemoryReceiptsGetRequest,
    ) -> SpokeResult<MemoryReceiptsGetResponse> {
        port_read!(self, "memory.receipts.get", get_receipt, principal, request)
    }

    async fn create_export(
        &self,
        _principal: &Principal,
        _request: MemoryExportsCreateRequest,
    ) -> SpokeResult<MemoryExportsCreateResponse> {
        transfer_refusal("memory.exports.create")
    }

    async fn get_export(
        &self,
        _principal: &Principal,
        _request: MemoryExportsGetRequest,
    ) -> SpokeResult<MemoryExportsGetResponse> {
        transfer_refusal("memory.exports.get")
    }

    async fn stage_import(
        &self,
        _principal: &Principal,
        _request: MemoryImportsStageRequest,
    ) -> SpokeResult<MemoryImportsStageResponse> {
        transfer_refusal("memory.imports.stage")
    }

    async fn activate_import(
        &self,
        _principal: &Principal,
        _request: MemoryImportsActivateRequest,
    ) -> SpokeResult<MemoryImportsActivateResponse> {
        transfer_refusal("memory.imports.activate")
    }

    async fn discard_import(
        &self,
        _principal: &Principal,
        _request: MemoryImportsDiscardRequest,
    ) -> SpokeResult<MemoryImportsDiscardResponse> {
        transfer_refusal("memory.imports.discard")
    }
}

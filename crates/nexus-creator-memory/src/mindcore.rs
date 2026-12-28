//! [`MemoryPort`] over the in-process mindcore SPOKE adapter.
//!
//! The port borrows the caller's guarded workspace pool and drives
//! `mindcore_runtime::spoke::MemoryAdapter` inside
//! `nexus_local_db::begin_immediate` transactions. Journal-staged writes follow
//! the three-step protocol: tx1 stages the intent and receipt, the publisher
//! installs the staged file effects, tx2 settles the intent and receipt.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::SpaceId;
use mindcore_base::ir::{
    MemoryGrantRow, MemoryProfileRow, MemoryRepository, MemorySpaceRow,
};
use mindcore_runtime::spoke::{content_digest, MemoryAdapter, MemoryStage, Tx};
use mindcore_sqlite::SqliteMemoryRepository;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};
use spoke_operations::{MemoryPort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::*;
use sqlx::SqlitePool;

use crate::errors::MemoryError;
use crate::journal::{EffectPublisher, StagedFilePublisher, RECOVERY_BOUND};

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

/// The Nexus-owned `MemoryPort` implementation backed by mindcore 0.4.0.
pub struct MindcoreMemoryPort {
    pool: SqlitePool,
    adapter: MemoryAdapter,
    publisher: Arc<dyn EffectPublisher>,
    writable: bool,
}

fn internal(message: String) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message,
        details: None,
    }
}

fn uncertain(message: String) -> SpokeReject {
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
/// it through the read or staged helper.
macro_rules! port_op {
    ($self:ident, $op:literal, $method:ident, $principal:ident, $request:ident, $finish:ident) => {{
        let mut tx = match nexus_local_db::begin_immediate(&$self.pool).await {
            Ok(tx) => tx,
            Err(error) => {
                return SpokeResult::Reject(internal(format!("{}: begin: {error}", $op)));
            }
        };
        let raw = match serde_json::to_value(&$request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "{}: encode request: {error}",
                    $op
                )));
            }
        };
        let stage = $self.adapter.$method(&mut tx, $principal, raw).await;
        $self.$finish($op, tx, stage).await
    }};
}

impl MindcoreMemoryPort {
    /// Open the port over the caller's guarded pool, provision the local space
    /// and its bootstrap `admin` grant, then run bounded journal recovery.
    ///
    /// `pool` must come from `nexus_local_db::open_pool` / `open_guarded_pool`
    /// (or an admitted pool); this constructor never builds one.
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
        };
        if writable {
            port.provision(creator_id).await?;
            port.recover_journal().await;
        }
        Ok(port)
    }

    /// The space this port serves.
    #[must_use]
    pub fn space_id(&self) -> &str {
        LOCAL_SPACE_ID
    }

    /// Whether this port may write (`false` for a read-only open).
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        self.writable
    }

    /// The advertised §7.0.7 page bound.
    #[must_use]
    pub fn page_size(&self) -> NonZeroU64 {
        MAX_PAGE_SIZE_BOUND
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

    /// One bounded recovery pass over unsettled journal intents: re-drive the
    /// file publication from the crash-consistent disk state, then settle the
    /// intent and its pending receipt.
    async fn recover_journal(&self) {
        let space = SpaceId::new(LOCAL_SPACE_ID.to_string());
        let repository = SqliteMemoryRepository;
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return;
            }
        };
        let unsettled = match repository
            .has_unsettled_intent_in_space(&mut tx, &space)
            .await
        {
            Ok(unsettled) => unsettled,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return;
            }
        };
        if !unsettled {
            return;
        }
        let receipts = match repository.receipt_summaries(&mut tx, &space).await {
            Ok(receipts) => receipts,
            Err(error) => {
                tracing::warn!(?error, "memory journal recovery scan skipped");
                return;
            }
        };
        let mut intents = Vec::new();
        for receipt in receipts
            .into_iter()
            .filter(|receipt| receipt.status == "pending")
        {
            match repository
                .journal_by_receipt(&mut tx, &receipt.receipt_id)
                .await
            {
                Ok(Some(intent)) if intent.state != "applied" => intents.push(intent),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%receipt.receipt_id, ?error, "memory journal intent unreadable");
                }
            }
        }
        drop(tx);
        intents.sort_by_key(|intent| (intent.state == "quarantined", intent.seq));
        intents.truncate(usize::try_from(RECOVERY_BOUND).unwrap_or(usize::MAX));
        for intent in intents {
            if let Err(error) = self
                .publisher
                .recover(&intent.receipt_id, &intent.targets)
                .await
            {
                tracing::warn!(%intent.receipt_id, %error, "memory journal recovery skipped");
                continue;
            }
            let settled = async {
                let mut tx = nexus_local_db::begin_immediate(&self.pool)
                    .await
                    .map_err(|error| error.to_string())?;
                match self
                    .adapter
                    .settle_journal(&mut tx, &space, &intent.receipt_id)
                    .await
                {
                    SpokeResult::Ok(_) => tx.commit().await.map_err(|error| error.to_string()),
                    SpokeResult::Reject(reject) => Err(reject.message),
                }
            }
            .await;
            if let Err(error) = settled {
                tracing::warn!(%intent.receipt_id, %error, "memory journal settle skipped");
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
                return SpokeResult::Reject(internal(format!(
                    "{op}: unexpected reflection lease"
                )));
            }
        };
        let mut effects = match SqliteMemoryRepository
            .journal_by_receipt(&mut tx, &receipt_id)
            .await
        {
            Ok(Some(intent)) => intent.targets,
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
            for effect in &mut effects {
                let is_profile = effect
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| path.starts_with("profiles/"));
                if is_profile
                    && effect
                        .get("prior")
                        .is_none_or(Value::is_null)
                {
                    if let Some(object) = effect.as_object_mut() {
                        object.insert("prior".to_string(), Value::String(prior.clone()));
                    }
                }
            }
        }
        if let Err(error) = tx.commit().await {
            return SpokeResult::Reject(uncertain(format!("{op}: commit failed: {error}")));
        }
        if let Err(error) = self.publisher.publish(&receipt_id, &effects).await {
            tracing::warn!(%receipt_id, %error, "memory file publication failed");
            return SpokeResult::Reject(uncertain(format!(
                "{op}: publication failed: {error}"
            )));
        }
        let mut tx2 = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx2) => tx2,
            Err(error) => {
                return SpokeResult::Reject(uncertain(format!(
                    "{op}: settle begin failed: {error}"
                )));
            }
        };
        let body = match self.adapter.settle_journal(&mut tx2, &space, &receipt_id).await {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Err(error) = tx2.commit().await {
            return SpokeResult::Reject(uncertain(format!(
                "{op}: settle commit failed: {error}"
            )));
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
        port_op!(self, "memory.describe", describe, principal, request, read)
    }

    async fn list_spaces(
        &self,
        principal: &Principal,
        request: MemorySpacesListRequest,
    ) -> SpokeResult<MemorySpacesListResponse> {
        port_op!(self, "memory.spaces.list", list_spaces, principal, request, read)
    }

    async fn create_space(
        &self,
        principal: &Principal,
        request: MemorySpacesCreateRequest,
    ) -> SpokeResult<MemorySpacesCreateResponse> {
        port_op!(self, "memory.spaces.create", create_space, principal, request, staged)
    }

    async fn freeze_space(
        &self,
        principal: &Principal,
        request: MemorySpacesFreezeRequest,
    ) -> SpokeResult<MemorySpacesFreezeResponse> {
        port_op!(self, "memory.spaces.freeze", freeze_space, principal, request, staged)
    }

    async fn unfreeze_space(
        &self,
        principal: &Principal,
        request: MemorySpacesUnfreezeRequest,
    ) -> SpokeResult<MemorySpacesUnfreezeResponse> {
        port_op!(self, "memory.spaces.unfreeze", unfreeze_space, principal, request, staged)
    }

    async fn ensure_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsEnsureRequest,
    ) -> SpokeResult<MemorySubjectsEnsureResponse> {
        port_op!(self, "memory.subjects.ensure", ensure_subject, principal, request, staged)
    }

    async fn get_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsGetRequest,
    ) -> SpokeResult<MemorySubjectsGetResponse> {
        port_op!(self, "memory.subjects.get", get_subject, principal, request, read)
    }

    async fn fence_subject(
        &self,
        principal: &Principal,
        request: MemorySubjectsFenceRequest,
    ) -> SpokeResult<MemorySubjectsFenceResponse> {
        port_op!(self, "memory.subjects.fence", fence_subject, principal, request, staged)
    }

    async fn list_grants(
        &self,
        principal: &Principal,
        request: MemoryGrantsListRequest,
    ) -> SpokeResult<MemoryGrantsListResponse> {
        port_op!(self, "memory.grants.list", list_grants, principal, request, read)
    }

    async fn grant(
        &self,
        principal: &Principal,
        request: MemoryGrantsGrantRequest,
    ) -> SpokeResult<MemoryGrantsGrantResponse> {
        port_op!(self, "memory.grants.grant", grant, principal, request, staged)
    }

    async fn revoke_grant(
        &self,
        principal: &Principal,
        request: MemoryGrantsRevokeRequest,
    ) -> SpokeResult<MemoryGrantsRevokeResponse> {
        port_op!(self, "memory.grants.revoke", revoke_grant, principal, request, staged)
    }

    async fn capture(
        &self,
        principal: &Principal,
        request: MemoryCaptureRequest,
    ) -> SpokeResult<MemoryCaptureResponse> {
        port_op!(self, "memory.capture", capture, principal, request, staged)
    }

    async fn list_candidates(
        &self,
        principal: &Principal,
        request: MemoryCandidatesListRequest,
    ) -> SpokeResult<MemoryCandidatesListResponse> {
        port_op!(self, "memory.candidates.list", list_candidates, principal, request, read)
    }

    async fn get_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesGetRequest,
    ) -> SpokeResult<MemoryCandidatesGetResponse> {
        port_op!(self, "memory.candidates.get", get_candidate, principal, request, read)
    }

    async fn dismiss_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesDismissRequest,
    ) -> SpokeResult<MemoryCandidatesDismissResponse> {
        port_op!(self, "memory.candidates.dismiss", dismiss_candidate, principal, request, staged)
    }

    async fn review_candidate(
        &self,
        principal: &Principal,
        request: MemoryCandidatesReviewRequest,
    ) -> SpokeResult<MemoryCandidatesReviewResponse> {
        port_op!(self, "memory.candidates.review", review_candidate, principal, request, staged)
    }

    async fn create_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsCreateRequest,
    ) -> SpokeResult<MemoryRecordsCreateResponse> {
        port_op!(self, "memory.records.create", create_record, principal, request, staged)
    }

    async fn get_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsGetRequest,
    ) -> SpokeResult<MemoryRecordsGetResponse> {
        port_op!(self, "memory.records.get", get_record, principal, request, read)
    }

    async fn update_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsUpdateRequest,
    ) -> SpokeResult<MemoryRecordsUpdateResponse> {
        port_op!(self, "memory.records.update", update_record, principal, request, staged)
    }

    async fn delete_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsDeleteRequest,
    ) -> SpokeResult<MemoryRecordsDeleteResponse> {
        port_op!(self, "memory.records.delete", delete_record, principal, request, staged)
    }

    async fn list_records(
        &self,
        principal: &Principal,
        request: MemoryRecordsListRequest,
    ) -> SpokeResult<MemoryRecordsListResponse> {
        port_op!(self, "memory.records.list", list_records, principal, request, read)
    }

    async fn promote_record(
        &self,
        principal: &Principal,
        request: MemoryRecordsPromoteRequest,
    ) -> SpokeResult<MemoryRecordsPromoteResponse> {
        port_op!(self, "memory.records.promote", promote_record, principal, request, staged)
    }

    async fn recall(
        &self,
        principal: &Principal,
        request: MemoryRecallRequest,
    ) -> SpokeResult<MemoryRecallResponse> {
        port_op!(self, "memory.recall", recall, principal, request, read)
    }

    async fn get_profile(
        &self,
        principal: &Principal,
        request: MemoryProfileGetRequest,
    ) -> SpokeResult<MemoryProfileGetResponse> {
        port_op!(self, "memory.profile.get", get_profile, principal, request, read)
    }

    async fn update_profile(
        &self,
        principal: &Principal,
        request: MemoryProfileUpdateRequest,
    ) -> SpokeResult<MemoryProfileUpdateResponse> {
        let op = "memory.profile.update";
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => return SpokeResult::Reject(internal(format!("{op}: begin: {error}"))),
        };
        let raw = match serde_json::to_value(&request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "{op}: encode request: {error}"
                )));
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
        port_op!(self, "memory.reflections.state", get_reflection_state, principal, request, read)
    }

    async fn list_reflections(
        &self,
        principal: &Principal,
        request: MemoryReflectionsListRequest,
    ) -> SpokeResult<MemoryReflectionsListResponse> {
        port_op!(self, "memory.reflections.list", list_reflections, principal, request, read)
    }

    async fn generate_reflection(
        &self,
        principal: &Principal,
        request: MemoryReflectionsGenerateRequest,
    ) -> SpokeResult<MemoryReflectionsGenerateResponse> {
        let op = "memory.reflections.generate";
        let mut tx = match nexus_local_db::begin_immediate(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => return SpokeResult::Reject(internal(format!("{op}: begin: {error}"))),
        };
        let raw = match serde_json::to_value(&request) {
            Ok(raw) => raw,
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "{op}: encode request: {error}"
                )));
            }
        };
        let stage = self.adapter.generate_reflection(&mut tx, principal, raw).await;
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
                return SpokeResult::Reject(internal(format!(
                    "{op}: unexpected journal stage"
                )));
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
        port_op!(self, "memory.receipts.get", get_receipt, principal, request, read)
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

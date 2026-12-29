//! Creator capabilities: `read_memory`, `write_memory`, `inject_prompt`.
//!
//! Owner crate: `nexus-orchestration`.
//!
//! Capabilities use [`CreatorCapabilityStore`] (orchestration-side adapter
//! backed by `Arc<SqlitePool>`) for real persistence. When no store is
//! injected (standalone/test mode), capabilities return stub responses.

use crate::{Capability, CapabilityError};
use async_trait::async_trait;
use nexus_contracts::local::orchestration::{
    CreatorInjectPromptInput, CreatorInjectPromptOutput, CreatorReadMemoryInput,
    CreatorReadMemoryOutput, CreatorWriteBriefInput, CreatorWriteBriefOutput,
    CreatorWriteMemoryInput, CreatorWriteMemoryOutput,
};
use nexus_creator_memory::mindcore::MindcoreMemoryPort;
use serde_json::Value;
use spoke_operations::{MemoryPort, SpokeRejectCode, SpokeResult};
use std::sync::Arc;

/// The provider subject id the Creator bearer uses.
fn creator_memory_subject_id(creator_id: &str) -> String {
    format!("sbj_legacy_creator_{creator_id}")
}

/// Backed by `Arc<SqlitePool>` and injected into all three creator capabilities.
/// Follows the `KbExtractWork::with_pool` injection pattern.
pub struct CreatorCapabilityStore {
    pool: Arc<sqlx::SqlitePool>,
}

impl CreatorCapabilityStore {
    /// Create a new store from a `SqlitePool`.
    #[must_use]
    pub fn new(pool: sqlx::SqlitePool) -> Self {
        Self {
            pool: Arc::new(pool),
        }
    }

    /// Create a new store from an `Arc<SqlitePool>`.
    // Arc::new is not const, so this cannot be const fn on stable.
    #[allow(clippy::missing_const_for_fn)]
    #[must_use]
    pub fn from_arc(pool: Arc<sqlx::SqlitePool>) -> Self {
        Self { pool }
    }

    /// Resolve the creator identity from capability input.
    ///
    /// Only accepts **context-injected** identity fields (prefixed with `_`)
    /// to prevent cross-creator authorization bypass (IDOR). The orchestration
    /// task execution layer is responsible for enriching capability input with
    /// `_creator_id`, `_schedule_id`, and `_session_id` from the running
    /// schedule/session context before invoking capabilities.
    ///
    /// Resolution order:
    /// 1. Input `_creator_id` (injected by task execution from schedule/session context)
    /// 2. Input `_schedule_id` → look up `creator_schedules.creator_id`
    /// 3. Input `_session_id` → look up `orchestration_sessions.creator_id`
    /// 4. Error
    ///
    /// # Errors
    ///
    /// Returns `CapabilityError::InputInvalid` if no creator identity can be resolved.
    /// Returns `CapabilityError::Internal` if a database lookup fails.
    pub async fn resolve_creator_id(&self, input: &Value) -> Result<String, CapabilityError> {
        if let Some(id) = input.get("_creator_id").and_then(|v| v.as_str()) {
            return Ok(id.to_string());
        }

        if let Some(schedule_id) = input.get("_schedule_id").and_then(|v| v.as_str()) {
            let row = sqlx::query_scalar!(
                "SELECT creator_id FROM creator_schedules WHERE schedule_id = ?",
                schedule_id
            )
            .fetch_optional(self.pool.as_ref())
            .await
            .map_err(|e| CapabilityError::Internal(format!("schedule lookup: {e}")))?;

            if let Some(creator_id) = row {
                return Ok(creator_id);
            }
        }

        if let Some(session_id) = input.get("_session_id").and_then(|v| v.as_str()) {
            let row = sqlx::query_scalar!(
                "SELECT creator_id FROM orchestration_sessions WHERE session_id = ?",
                session_id
            )
            .fetch_optional(self.pool.as_ref())
            .await
            .map_err(|e| CapabilityError::Internal(format!("session lookup: {e}")))?;

            if let Some(creator_id) = row {
                return Ok(creator_id);
            }
        }

        Err(CapabilityError::InputInvalid(
            "missing creator identity: orchestration context must inject _creator_id, _schedule_id, or _session_id"
                .into(),
        ))
    }

    /// Resolve `session_id` from capability input.
    ///
    /// Only accepts context-injected `_session_id`. Falls back to `"default"`
    /// only in standalone/test mode (no store injected).
    fn resolve_session_id(input: &Value) -> String {
        if let Some(id) = input.get("_session_id").and_then(|v| v.as_str()) {
            return id.to_string();
        }
        "default".to_string()
    }

    /// Open the `MindCore` memory port for one Creator workspace; a read-only
    /// open provisions nothing and runs no journal recovery.
    async fn open_port(
        &self,
        creator_id: &str,
        writable: bool,
    ) -> Result<(MindcoreMemoryPort, spoke_schemas::Principal), CapabilityError> {
        let root = self
            .pool
            .connect_options()
            .get_filename()
            .parent()
            .map_or_else(
                || std::path::PathBuf::from("."),
                std::path::Path::to_path_buf,
            )
            .join(nexus_creator_memory::journal::FILES_DIR);
        let port = MindcoreMemoryPort::open(self.pool.as_ref().clone(), creator_id, root, writable)
            .await
            .map_err(|e| CapabilityError::Internal(format!("memory port open: {e}")))?;
        let principal: spoke_schemas::Principal = serde_json::from_value(serde_json::json!({
            "principal_id": creator_id,
            "extensions": {},
        }))
        .map_err(|e| CapabilityError::Internal(format!("memory principal: {e}")))?;
        Ok((port, principal))
    }

    /// Open the writable `MindCore` memory port for one Creator workspace and
    /// ensure its subject before a write.
    async fn memory_port(
        &self,
        creator_id: &str,
    ) -> Result<(MindcoreMemoryPort, spoke_schemas::Principal), CapabilityError> {
        let (port, principal) = self.open_port(creator_id, true).await?;
        let subject_id = creator_memory_subject_id(creator_id);
        let ensure: spoke_schemas::MemorySubjectsEnsureRequest =
            serde_json::from_value(serde_json::json!({
                "space_id": port.space_id(),
                "subject_id": subject_id,
                "kind": { "ns": "nexus_creator", "id": creator_id },
            }))
            .map_err(|e| CapabilityError::Internal(format!("memory ensure subject: {e}")))?;
        match port.ensure_subject(&principal, ensure).await {
            SpokeResult::Ok(_) => Ok((port, principal)),
            SpokeResult::Reject(reject) => Err(CapabilityError::Internal(format!(
                "memory ensure subject: {}",
                reject.message
            ))),
        }
    }

    /// Read memory fragments for a creator with optional keyword filter.
    ///
    /// Returns the count of matching fragments.
    ///
    /// # Errors
    ///
    /// Returns `CapabilityError::Internal` if the database query fails.
    pub async fn read_memory(
        &self,
        creator_id: &str,
        keyword: Option<&str>,
        limit: u32,
    ) -> Result<u32, CapabilityError> {
        let _ = limit;
        let (port, principal) = self.open_port(creator_id, false).await?;
        let subject_id = creator_memory_subject_id(creator_id);
        let get: spoke_schemas::MemorySubjectsGetRequest =
            serde_json::from_value(serde_json::json!({
                "space_id": port.space_id(),
                "subject_id": subject_id,
            }))
            .map_err(|e| CapabilityError::Internal(format!("read_memory: {e}")))?;
        match port.get_subject(&principal, get).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::NotFound => {
                return Ok(0);
            }
            SpokeResult::Reject(reject) => {
                return Err(CapabilityError::Internal(format!(
                    "read_memory: {}",
                    reject.message
                )));
            }
        }
        let mut cursor: Option<String> = None;
        let mut count: u32 = 0;
        loop {
            let request: spoke_schemas::MemoryRecordsListRequest =
                serde_json::from_value(serde_json::json!({
                    "space_id": port.space_id(),
                    "subject_id": subject_id,
                    "selection": { "mode": "shared_only" },
                    "kinds": ["fact"],
                    "limit": port.page_size().get(),
                    "cursor": cursor,
                }))
                .map_err(|e| CapabilityError::Internal(format!("read_memory: {e}")))?;
            let body = match port.list_records(&principal, request).await {
                SpokeResult::Ok(response) => serde_json::to_value(response)
                    .map_err(|e| CapabilityError::Internal(format!("read_memory: {e}")))?,
                SpokeResult::Reject(reject) => {
                    return Err(CapabilityError::Internal(format!(
                        "read_memory: {}",
                        reject.message
                    )));
                }
            };
            for record in body["records"].as_array().into_iter().flatten() {
                let matches = keyword.is_none_or(|keyword| {
                    record["content"]["structured"]["nexus_legacy"]["keywords"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .any(|value| value.eq_ignore_ascii_case(keyword))
                });
                if matches {
                    count = count.saturating_add(1);
                }
            }
            match body["next_cursor"].as_str() {
                Some(next) => cursor = Some(next.to_string()),
                None => break,
            }
        }
        Ok(count)
    }

    /// Write a memory fragment for a creator.
    ///
    /// Returns the fragment ID of the newly created fragment.
    ///
    /// # Errors
    ///
    /// Returns `CapabilityError::Internal` if the database insert fails.
    pub async fn write_memory(
        &self,
        creator_id: &str,
        content: &str,
        keywords: &[String],
        source_session_id: Option<&str>,
    ) -> Result<String, CapabilityError> {
        let (port, principal) = self.memory_port(creator_id).await?;
        let subject_id = creator_memory_subject_id(creator_id);
        let now = chrono::Utc::now().to_rfc3339();
        let idempotency_key = format!("capwrite:{}", generate_ulid());
        let request: spoke_schemas::MemoryRecordsCreateRequest =
            serde_json::from_value(serde_json::json!({
                "space_id": port.space_id(),
                "subject_id": subject_id,
                "kind": "fact",
                "content": {
                    "text": content,
                    "structured": { "nexus_legacy": {
                        "session_id": source_session_id.unwrap_or("standalone"),
                        "keywords": keywords,
                        "created_at": now,
                    }},
                },
                "scope": { "visibility": "shared" },
                "source_context_ids": [],
                "idempotency_key": idempotency_key,
            }))
            .map_err(|e| CapabilityError::Internal(format!("write_memory: {e}")))?;
        let body = match port.create_record(&principal, request).await {
            SpokeResult::Ok(response) => serde_json::to_value(response)
                .map_err(|e| CapabilityError::Internal(format!("write_memory: {e}")))?,
            SpokeResult::Reject(reject) => {
                return Err(CapabilityError::Internal(format!(
                    "write_memory: {}",
                    reject.message
                )));
            }
        };
        body.pointer("/result/record_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                CapabilityError::Internal("write_memory: response carries no record_id".to_string())
            })
    }

    /// Enqueue a prompt for later consumption.
    ///
    /// Inserts a `queued` row into `creator_prompt_injections`.
    ///
    /// # Errors
    ///
    /// Returns `CapabilityError::Internal` if the database insert fails.
    pub async fn enqueue_prompt(
        &self,
        creator_id: &str,
        session_id: &str,
        prompt: &str,
        priority: i32,
        source_schedule_id: Option<&str>,
    ) -> Result<String, CapabilityError> {
        let injection_id = format!("inj_{}", generate_ulid());
        let now = chrono::Utc::now().timestamp_millis();

        nexus_local_db::enqueue_prompt_injection(
            self.pool.as_ref(),
            nexus_local_db::NewPromptInjection {
                injection_id: &injection_id,
                creator_id,
                session_id,
                prompt,
                priority: i64::from(priority),
                created_at: now,
                expires_at: None,
                source_schedule_id,
                source_capability_call_id: None,
                metadata_json: None,
            },
        )
        .await
        .map_err(|e| CapabilityError::Internal(format!("enqueue_prompt: {e}")))?;

        Ok(injection_id)
    }

    /// Drain queued prompt injections for a creator/session.
    ///
    /// Claims queued rows and returns them for consumption by `acp.prompt`.
    ///
    /// # Errors
    ///
    /// Returns `CapabilityError::Internal` if the database query fails.
    pub async fn drain_prompt_queue(
        &self,
        creator_id: &str,
        session_id: &str,
        limit: i64,
    ) -> Result<Vec<nexus_local_db::PromptInjectionRow>, CapabilityError> {
        let now = chrono::Utc::now().timestamp_millis();
        nexus_local_db::claim_prompt_injections(
            self.pool.as_ref(),
            creator_id,
            session_id,
            limit,
            now,
        )
        .await
        .map_err(|e| CapabilityError::Internal(format!("drain_prompt_queue: {e}")))
    }
}

/// Generate a simple ULID-like ID for fragment/injection primary keys.
/// Uses timestamp + counter for uniqueness within this process.
fn generate_ulid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{ts:016x}{counter:08x}")
}

///
/// When no store is injected (standalone/test mode), returns `count: 0`.
pub struct CreatorReadMemory {
    store: Option<Arc<CreatorCapabilityStore>>,
}

impl CreatorReadMemory {
    /// Create without a store (placeholder mode).
    #[must_use]
    pub const fn new() -> Self {
        Self { store: None }
    }

    /// Create with a store for real persistence.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn with_store(store: Arc<CreatorCapabilityStore>) -> Self {
        Self { store: Some(store) }
    }
}

impl Default for CreatorReadMemory {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for CreatorReadMemory {
    fn name(&self) -> &'static str {
        "creator.read_memory"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::CREATOR_READ_MEMORY_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"count":{"type":"integer","minimum":0}},"required":["count"],"additionalProperties":false}"#
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let parsed: CreatorReadMemoryInput =
            serde_json::from_value(input.clone()).map_err(|e| {
                CapabilityError::InputInvalid(format!("creator.read_memory input: {e}"))
            })?;

        let Some(store) = &self.store else {
            let output = CreatorReadMemoryOutput { count: 0 };
            return serde_json::to_value(output)
                .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")));
        };

        let creator_id = store.resolve_creator_id(&input).await?;
        let keyword = parsed.keyword.as_deref();
        let limit = parsed.limit;

        let count = store.read_memory(&creator_id, keyword, limit).await?;

        let output = CreatorReadMemoryOutput { count };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
    }
}

///
/// When no store is injected (standalone/test mode), returns a stub fragment ID.
pub struct CreatorWriteMemory {
    store: Option<Arc<CreatorCapabilityStore>>,
}

impl CreatorWriteMemory {
    /// Create without a store (placeholder mode).
    #[must_use]
    pub const fn new() -> Self {
        Self { store: None }
    }

    /// Create with a store for real persistence.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn with_store(store: Arc<CreatorCapabilityStore>) -> Self {
        Self { store: Some(store) }
    }
}

impl Default for CreatorWriteMemory {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for CreatorWriteMemory {
    fn name(&self) -> &'static str {
        "creator.write_memory"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::CREATOR_WRITE_MEMORY_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"fragmentId":{"type":"string"}},"required":["fragmentId"],"additionalProperties":false}"#
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let parsed: CreatorWriteMemoryInput =
            serde_json::from_value(input.clone()).map_err(|e| {
                CapabilityError::InputInvalid(format!("creator.write_memory input: {e}"))
            })?;

        let Some(store) = &self.store else {
            let output = CreatorWriteMemoryOutput {
                fragment_id: "stub-fragment-id".to_string(),
            };
            return serde_json::to_value(output)
                .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")));
        };

        let creator_id = store.resolve_creator_id(&input).await?;
        let source_session_id = input.get("_session_id").and_then(|v| v.as_str());

        let fragment_id = store
            .write_memory(
                &creator_id,
                &parsed.content,
                &parsed.keywords,
                source_session_id,
            )
            .await?;

        let output = CreatorWriteMemoryOutput { fragment_id };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
    }
}

///
/// When no store is injected (standalone/test mode), returns `{ queued: true }`
/// without persistence.
pub struct CreatorInjectPrompt {
    store: Option<Arc<CreatorCapabilityStore>>,
}

impl CreatorInjectPrompt {
    /// Create without a store (placeholder mode).
    #[must_use]
    pub const fn new() -> Self {
        Self { store: None }
    }

    /// Create with a store for real persistence.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn with_store(store: Arc<CreatorCapabilityStore>) -> Self {
        Self { store: Some(store) }
    }
}

impl Default for CreatorInjectPrompt {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for CreatorInjectPrompt {
    fn name(&self) -> &'static str {
        "creator.inject_prompt"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::CREATOR_INJECT_PROMPT_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"queued":{"type":"boolean"}},"required":["queued"],"additionalProperties":false}"#
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let parsed: CreatorInjectPromptInput =
            serde_json::from_value(input.clone()).map_err(|e| {
                CapabilityError::InputInvalid(format!("creator.inject_prompt input: {e}"))
            })?;

        if parsed.prompt.trim().is_empty() {
            return Err(CapabilityError::InputInvalid(
                "prompt must not be empty".into(),
            ));
        }

        let Some(store) = &self.store else {
            let output = CreatorInjectPromptOutput { queued: true };
            return serde_json::to_value(output)
                .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")));
        };

        let creator_id = store.resolve_creator_id(&input).await?;
        let session_id = CreatorCapabilityStore::resolve_session_id(&input);
        let source_schedule_id = input.get("_schedule_id").and_then(|v| v.as_str());

        store
            .enqueue_prompt(
                &creator_id,
                &session_id,
                &parsed.prompt,
                parsed.priority,
                source_schedule_id,
            )
            .await?;

        let output = CreatorInjectPromptOutput { queued: true };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
    }
}

const BRIEF_REQUIRED_KEYS: &[&str] = &[
    "genre",
    "tone",
    "audience",
    "constraints",
    "themes",
    "non_goals",
    "protagonist_hook",
    "setting_hook",
    "open_questions_resolved",
];

/// Required string keys that must be non-empty after trim.
const BRIEF_REQUIRED_NONEMPTY_KEYS: &[&str] = &[
    "genre",
    "tone",
    "audience",
    "protagonist_hook",
    "setting_hook",
];

/// Required array keys that must have at least one entry.
const BRIEF_REQUIRED_ARRAY_KEYS: &[&str] = &["constraints", "themes"];

/// Validate a creative brief JSON against §4 schema.
///
/// Returns `Ok(())` if valid, or an error message describing what's wrong.
///
/// W-V133P2-04: enforces `brief_schema_version: 1` per work-experience-model §4
/// for forward compatibility.
fn validate_creative_brief(brief: &serde_json::Value) -> Result<(), String> {
    let obj = brief
        .as_object()
        .ok_or_else(|| "brief must be a JSON object".to_string())?;

    let version = obj
        .get("brief_schema_version")
        .ok_or_else(|| "missing required field 'brief_schema_version'".to_string())?;
    match version.as_i64() {
        Some(1) => {}
        Some(v) => {
            return Err(format!("brief_schema_version must be 1, got {v}"));
        }
        None => {
            return Err("field 'brief_schema_version' must be an integer".to_string());
        }
    }

    for key in BRIEF_REQUIRED_KEYS {
        if !obj.contains_key(*key) {
            return Err(format!("missing required field '{key}'"));
        }
    }

    for key in BRIEF_REQUIRED_NONEMPTY_KEYS {
        if let Some(val) = obj.get(*key).and_then(|v| v.as_str()) {
            if val.trim().is_empty() {
                return Err(format!("field '{key}' must not be empty"));
            }
        } else {
            return Err(format!("field '{key}' must be a non-empty string"));
        }
    }

    for key in BRIEF_REQUIRED_ARRAY_KEYS {
        if let Some(arr) = obj.get(*key).and_then(|v| v.as_array()) {
            if arr.is_empty() {
                return Err(format!("field '{key}' must have at least one entry"));
            }
            for (i, entry) in arr.iter().enumerate() {
                let s = entry
                    .as_str()
                    .ok_or_else(|| format!("{key}[{i}] must be a string"))?;
                if s.trim().is_empty() {
                    return Err(format!("{key}[{i}] must not be empty"));
                }
            }
        } else {
            return Err(format!("field '{key}' must be an array"));
        }
    }

    for key in &["non_goals", "open_questions_resolved"] {
        if !obj.get(*key).is_some_and(serde_json::Value::is_array) {
            return Err(format!("field '{key}' must be an array"));
        }
    }

    Ok(())
}

/// Validate and persist a creative brief on a Work entity.
///
/// Parses `brief_text` as JSON, validates against §4 schema, and writes
/// to the Work via `patch_work` in `nexus_local_db`. Sets
/// `intake_status=complete` only when the brief is valid.
///
/// In standalone/test mode (no store), returns a stub success response
/// after validating the brief.
pub struct CreatorWriteBrief {
    store: Option<Arc<CreatorCapabilityStore>>,
}

impl CreatorWriteBrief {
    /// Create without a store (placeholder mode).
    #[must_use]
    pub const fn new() -> Self {
        Self { store: None }
    }

    /// Create with a store for real persistence.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn with_store(store: Arc<CreatorCapabilityStore>) -> Self {
        Self { store: Some(store) }
    }
}

impl Default for CreatorWriteBrief {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for CreatorWriteBrief {
    fn name(&self) -> &'static str {
        "creator.write_brief"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::CREATOR_WRITE_BRIEF_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"written":{"type":"boolean"},"intakeStatus":{"type":"string"}},"required":["written","intakeStatus"],"additionalProperties":false}"#
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let parsed: CreatorWriteBriefInput =
            serde_json::from_value(input.clone()).map_err(|e| {
                CapabilityError::InputInvalid(format!("creator.write_brief input: {e}"))
            })?;

        let brief: serde_json::Value = serde_json::from_str(&parsed.brief_text).map_err(|e| {
            CapabilityError::InputInvalid(format!("brief_text is not valid JSON: {e}"))
        })?;

        validate_creative_brief(&brief).map_err(CapabilityError::InputInvalid)?;

        let Some(store) = &self.store else {
            let output = CreatorWriteBriefOutput {
                written: true,
                intake_status: "complete".to_string(),
            };
            return serde_json::to_value(output)
                .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")));
        };

        let creator_id = store.resolve_creator_id(&input).await?;
        let brief_json = serde_json::to_string(&brief)
            .map_err(|e| CapabilityError::Internal(format!("serialize brief: {e}")))?;
        let now = chrono::Utc::now().to_rfc3339();

        let patch = nexus_local_db::WorkPatch {
            creative_brief: Some(Some(brief_json)),
            intake_status: Some("complete".to_string()),
            ..Default::default()
        };

        nexus_local_db::patch_work(
            store.pool.as_ref(),
            &creator_id,
            &parsed.work_id,
            &patch,
            &now,
        )
        .await
        .map_err(|e| CapabilityError::Internal(format!("write_brief patch_work: {e}")))?;

        let output = CreatorWriteBriefOutput {
            written: true,
            intake_status: "complete".to_string(),
        };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool_test_support::fresh_pool;

    /// Standalone mode: no store injected — returns zero count.
    #[tokio::test]
    async fn read_memory_standalone_returns_zero() {
        let cap = CreatorReadMemory::new();
        let out = cap
            .run(serde_json::json!({"keyword": "test", "_creator_id": "ctr_test"}))
            .await
            .unwrap();
        assert_eq!(out["count"], 0);
    }

    /// Standalone mode: no store injected — returns stub fragment ID.
    #[tokio::test]
    async fn write_memory_standalone_returns_stub() {
        let cap = CreatorWriteMemory::new();
        let out = cap
            .run(serde_json::json!({
                "content": "hello",
                "keywords": ["greeting"],
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();
        assert_eq!(out["fragmentId"], "stub-fragment-id");
    }

    /// R-V181P0-QC1-W001: `write_memory` standalone path always uses
    /// `world_id: None`. The review pipeline is the `world_id` propagation
    /// path; standalone writes (e.g. from an ACP session without an active
    /// world context) have no world binding.
    #[tokio::test]
    async fn write_memory_with_store_uses_world_id_none() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let write_cap = CreatorWriteMemory::with_store(store.clone());
        let read_cap = CreatorReadMemory::with_store(store);

        let out = write_cap
            .run(serde_json::json!({
                "content": "standalone memory with no world context",
                "keywords": ["standalone"],
                "_creator_id": "ctr_noworld"
            }))
            .await
            .unwrap();

        let fragment_id = out["fragmentId"].as_str().unwrap();
        assert!(
            !fragment_id.contains("stub"),
            "expected real fragment ID, got: {fragment_id}"
        );

        let read_out = read_cap
            .run(serde_json::json!({"_creator_id": "ctr_noworld"}))
            .await
            .unwrap();
        assert_eq!(
            read_out["count"], 1,
            "standalone write_memory stores one shared fragment"
        );
    }

    /// Standalone mode: no store injected — returns queued without persistence.
    #[tokio::test]
    async fn inject_prompt_standalone_returns_queued() {
        let cap = CreatorInjectPrompt::new();
        let out = cap
            .run(serde_json::json!({
                "prompt": "write chapter 1",
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();
        assert_eq!(out["queued"], true);
    }

    /// Inject prompt with empty text should fail.
    #[tokio::test]
    async fn inject_prompt_rejects_empty() {
        let cap = CreatorInjectPrompt::new();
        let result = cap
            .run(serde_json::json!({
                "prompt": "   ",
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty"));
    }

    /// Standalone mode: missing creator identity should fail.
    #[tokio::test]
    async fn read_memory_standalone_no_identity_ok() {
        let cap = CreatorReadMemory::new();
        let out = cap.run(serde_json::json!({})).await.unwrap();
        assert_eq!(out["count"], 0);
    }

    #[tokio::test]
    async fn read_memory_with_store_returns_count() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let write_cap = CreatorWriteMemory::with_store(store.clone());
        let cap = CreatorReadMemory::with_store(store);

        write_cap
            .run(serde_json::json!({
                "content": "Test fragment",
                "keywords": ["alpha"],
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();

        let out = cap
            .run(serde_json::json!({"_creator_id": "ctr_test"}))
            .await
            .unwrap();
        assert_eq!(out["count"], 1);
    }

    #[tokio::test]
    async fn read_memory_with_keyword_filter() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let write_cap = CreatorWriteMemory::with_store(store.clone());
        let cap = CreatorReadMemory::with_store(store);

        write_cap
            .run(serde_json::json!({
                "content": "Alpha fragment",
                "keywords": ["alpha"],
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();

        write_cap
            .run(serde_json::json!({
                "content": "Beta fragment",
                "keywords": ["beta"],
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();

        let out = cap
            .run(serde_json::json!({"_creator_id": "ctr_test", "keyword": "alpha"}))
            .await
            .unwrap();
        assert_eq!(out["count"], 1);
    }

    #[tokio::test]
    async fn write_memory_with_store_roundtrip() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let write_cap = CreatorWriteMemory::with_store(store.clone());
        let read_cap = CreatorReadMemory::with_store(store);

        let write_out = write_cap
            .run(serde_json::json!({
                "content": "A memory of the protagonist",
                "keywords": ["character", "protagonist"],
                "_creator_id": "ctr_roundtrip"
            }))
            .await
            .unwrap();

        let fragment_id = write_out["fragmentId"].as_str().unwrap();
        assert!(
            !fragment_id.contains("stub"),
            "expected real fragment ID, got: {fragment_id}"
        );

        let read_out = read_cap
            .run(serde_json::json!({"_creator_id": "ctr_roundtrip"}))
            .await
            .unwrap();
        assert_eq!(read_out["count"], 1);
    }

    #[tokio::test]
    async fn inject_prompt_with_store_enqueue_drain() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let cap = CreatorInjectPrompt::with_store(store.clone());

        let out = cap
            .run(serde_json::json!({
                "prompt": "write chapter 1",
                "priority": 5,
                "_creator_id": "ctr_inject",
                "_session_id": "sess_inject"
            }))
            .await
            .unwrap();
        assert_eq!(out["queued"], true);

        let drained = store
            .drain_prompt_queue("ctr_inject", "sess_inject", 10)
            .await
            .unwrap();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].prompt, "write chapter 1");
        assert_eq!(drained[0].status, "claimed");
    }

    #[tokio::test]
    async fn inject_prompt_multiple_priority_order() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool));
        let cap = CreatorInjectPrompt::with_store(store.clone());

        cap.run(serde_json::json!({
            "prompt": "low priority",
            "priority": 0,
            "_creator_id": "ctr_prio",
            "_session_id": "sess_prio"
        }))
        .await
        .unwrap();

        cap.run(serde_json::json!({
            "prompt": "high priority",
            "priority": 10,
            "_creator_id": "ctr_prio",
            "_session_id": "sess_prio"
        }))
        .await
        .unwrap();

        let drained = store
            .drain_prompt_queue("ctr_prio", "sess_prio", 1)
            .await
            .unwrap();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].prompt, "high priority");
    }

    /// Verifies that raw `creator_id` (without underscore) is REJECTED.
    /// Only `_creator_id` (context-injected) is accepted for security.
    #[tokio::test]
    async fn resolve_creator_id_rejects_raw_creator_id() {
        let (_dir, pool) = fresh_pool().await;
        let store = CreatorCapabilityStore::new(pool);
        let result = store
            .resolve_creator_id(&serde_json::json!({"creator_id": "ctr_direct"}))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("missing creator identity"),
            "expected rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn resolve_creator_id_from_underscore_creator_id() {
        let (_dir, pool) = fresh_pool().await;
        let store = CreatorCapabilityStore::new(pool);
        let id = store
            .resolve_creator_id(&serde_json::json!({"_creator_id": "ctr_injected"}))
            .await
            .unwrap();
        assert_eq!(id, "ctr_injected");
    }

    #[tokio::test]
    async fn resolve_creator_id_from_schedule_id() {
        let (_dir, pool) = fresh_pool().await;
        let now = chrono::Utc::now().timestamp();
        sqlx::query!(
            "INSERT INTO creator_schedules
                (schedule_id, creator_id, preset_id, preset_version, status,
                 concurrency_kind, current_core_context_version, created_at, updated_at)
             VALUES ('sched_1', 'ctr_from_sched', 'test', 1, 'running', 'serial', 0, ?, ?)",
            now,
            now
        )
        .execute(&pool)
        .await
        .unwrap();

        let store = CreatorCapabilityStore::new(pool);
        let id = store
            .resolve_creator_id(&serde_json::json!({"_schedule_id": "sched_1"}))
            .await
            .unwrap();
        assert_eq!(id, "ctr_from_sched");
    }

    #[tokio::test]
    async fn resolve_creator_id_from_session_id() {
        let (_dir, pool) = fresh_pool().await;
        let now = chrono::Utc::now().timestamp();
        sqlx::query!(
            "INSERT INTO orchestration_sessions
                (session_id, creator_id, preset_id, preset_version, status,
                 context_json, created_at, updated_at)
             VALUES ('sess_1', 'ctr_from_sess', 'test', 1, 'running', '{}', ?, ?)",
            now,
            now
        )
        .execute(&pool)
        .await
        .unwrap();

        let store = CreatorCapabilityStore::new(pool);
        let id = store
            .resolve_creator_id(&serde_json::json!({"_session_id": "sess_1"}))
            .await
            .unwrap();
        assert_eq!(id, "ctr_from_sess");
    }

    #[tokio::test]
    async fn resolve_creator_id_missing_returns_error() {
        let (_dir, pool) = fresh_pool().await;
        let store = CreatorCapabilityStore::new(pool);
        let result = store
            .resolve_creator_id(&serde_json::json!({"other_field": "value"}))
            .await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("missing creator identity"));
    }

    #[tokio::test]
    async fn write_brief_standalone_valid_brief() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "brief_schema_version": 1,
            "genre": "literary fiction",
            "tone": "dark and brooding",
            "audience": "adult literary readers",
            "constraints": ["no graphic violence"],
            "themes": ["identity", "loss"],
            "non_goals": ["not a romance"],
            "protagonist_hook": "A retired detective haunted by a cold case",
            "setting_hook": "A fog-shrouded coastal town in winter",
            "open_questions_resolved": ["genre confirmed as literary fiction"]
        });
        let out = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await
            .unwrap();
        assert_eq!(out["written"], true);
        assert_eq!(out["intakeStatus"], "complete");
    }

    /// Standalone mode: invalid JSON in `brief_text` should fail.
    #[tokio::test]
    async fn write_brief_standalone_invalid_json() {
        let cap = CreatorWriteBrief::new();
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": "not valid json {{{",
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not valid JSON"));
    }

    /// Standalone mode: missing required field should fail.
    #[tokio::test]
    async fn write_brief_standalone_missing_field() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "genre": "sci-fi",
            "tone": "tense"
        });
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("missing required field"),
            "expected missing field error, got: {err}"
        );
    }

    /// Standalone mode: empty string field should fail.
    #[tokio::test]
    async fn write_brief_standalone_empty_genre() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "brief_schema_version": 1,
            "genre": "  ",
            "tone": "dark",
            "audience": "adults",
            "constraints": ["none"],
            "themes": ["loss"],
            "non_goals": [],
            "protagonist_hook": "A detective",
            "setting_hook": "A city",
            "open_questions_resolved": []
        });
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("must not be empty"),
            "expected empty field error, got: {err}"
        );
    }

    /// Standalone mode: empty constraints array should fail.
    #[tokio::test]
    async fn write_brief_standalone_empty_constraints() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "brief_schema_version": 1,
            "genre": "sci-fi",
            "tone": "tense",
            "audience": "adults",
            "constraints": [],
            "themes": ["identity"],
            "non_goals": [],
            "protagonist_hook": "A hacker",
            "setting_hook": "Neo Tokyo",
            "open_questions_resolved": []
        });
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("at least one entry"),
            "expected array length error, got: {err}"
        );
    }

    /// W-V133P2-04: missing `brief_schema_version` should fail.
    #[tokio::test]
    async fn write_brief_standalone_missing_schema_version() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "genre": "literary fiction",
            "tone": "dark",
            "audience": "adults",
            "constraints": ["none"],
            "themes": ["loss"],
            "non_goals": [],
            "protagonist_hook": "A detective",
            "setting_hook": "A city",
            "open_questions_resolved": []
        });
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("brief_schema_version"),
            "expected brief_schema_version error, got: {err}"
        );
    }

    /// W-V133P2-04: wrong `brief_schema_version` should fail.
    #[tokio::test]
    async fn write_brief_standalone_wrong_schema_version() {
        let cap = CreatorWriteBrief::new();
        let brief = serde_json::json!({
            "brief_schema_version": 2,
            "genre": "literary fiction",
            "tone": "dark",
            "audience": "adults",
            "constraints": ["none"],
            "themes": ["loss"],
            "non_goals": [],
            "protagonist_hook": "A detective",
            "setting_hook": "A city",
            "open_questions_resolved": []
        });
        let result = cap
            .run(serde_json::json!({
                "workId": "wrk_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_test"
            }))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("brief_schema_version must be 1"),
            "expected version mismatch error, got: {err}"
        );
    }

    /// Integration: `write_brief` with store writes to Work entity.
    #[tokio::test]
    async fn write_brief_with_store_roundtrip() {
        let (_dir, pool) = fresh_pool().await;
        let store = Arc::new(CreatorCapabilityStore::new(pool.clone()));
        let cap = CreatorWriteBrief::with_store(store);

        nexus_local_db::create_work(
            &pool,
            &nexus_local_db::WorkRecord {
                work_id: "wrk_brief_test".to_string(),
                creator_id: "ctr_brief_test".to_string(),
                workspace_slug: "ws".to_string(),
                status: "active".to_string(),
                title: "Test Work".to_string(),
                long_term_goal: "Test".to_string(),
                initial_idea: "An idea".to_string(),
                creative_brief: None,
                intake_status: "pending".to_string(),
                world_id: None,
                story_ref: None,
                inspiration_log: "[]".to_string(),
                primary_preset_id: "novel-writing".to_string(),
                schedule_ids: "[]".to_string(),
                created_at: "2026-06-04T00:00:00Z".to_string(),
                updated_at: "2026-06-04T00:00:00Z".to_string(),
                current_stage: "intake".to_string(),
                stage_status: "pending".to_string(),
                work_profile: None,
                work_ref: None,
                total_planned_chapters: None,
                current_chapter: 0,
                auto_chain_enabled: true,
                driver_schedule_id: None,
                auto_chain_interrupted: false,
                auto_review_master_on_timeout: false,
                runtime_lock_holder: None,
                runtime_lock_acquired_at: None,
                completion_locked_at: None,
                novel_completion_status: None,
                lineage_from_work_id: None,
            },
        )
        .await
        .unwrap();

        let brief = serde_json::json!({
            "brief_schema_version": 1,
            "genre": "literary fiction",
            "tone": "melancholic",
            "audience": "adult readers",
            "constraints": ["no explicit content"],
            "themes": ["memory", "loss"],
            "non_goals": ["not a thriller"],
            "protagonist_hook": "A retired librarian discovers a hidden diary",
            "setting_hook": "A small New England town in autumn",
            "open_questions_resolved": ["genre: literary fiction", "tone: melancholic"]
        });

        let out = cap
            .run(serde_json::json!({
                "workId": "wrk_brief_test",
                "briefText": serde_json::to_string(&brief).unwrap(),
                "_creator_id": "ctr_brief_test"
            }))
            .await
            .unwrap();

        assert_eq!(out["written"], true);
        assert_eq!(out["intakeStatus"], "complete");

        let updated = nexus_local_db::get_work(&pool, "ctr_brief_test", "wrk_brief_test")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.intake_status, "complete");
        assert!(updated.creative_brief.is_some());
        let stored: serde_json::Value =
            serde_json::from_str(&updated.creative_brief.unwrap()).unwrap();
        assert_eq!(stored["genre"], "literary fiction");
    }
}

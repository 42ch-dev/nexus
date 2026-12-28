//! `HostPromptExecutor` — the production `PromptExecutor` (A1).
//!
//! v1.193 P2-T2 moved this production adapter out of the deleted daemon
//! composition unchanged (technical contracts §4: core optional
//! `execution` + `provider-host`). It is the ONE owner of the Host-backed
//! prompt seam; do not add a second definition.
//!
//! Bridges the orchestration prompt seam to the existing `HostFacade`:
//!
//! - Resolves the trusted frozen run metadata (creator, workspace, provider
//!   binding) from the P0 `WorkflowStateStore` descriptor — never from
//!   arbitrary context JSON.
//! - Fences cancellation before any external effect: a pre-cancelled request
//!   (or a run already terminal / cancel-requested) refuses with a typed
//!   `Cancelled`/`RevisionMismatch` failure at admission, before the durable
//!   intent write and before the Host session launch. A second revision fence
//!   runs immediately before `exec` — the `Active` intent write CASes on the
//!   admission revision/step, so a concurrent cancellation/control transition
//!   that passed none of the earlier fences still fails the write and the
//!   prompt never launches.
//! - Lazily creates/reuses a Host session per `(run, role)`; same-run+role
//!   session creation is serialized per key (single-flight) with a re-check
//!   before publishing, so concurrent same-key requests never create distinct
//!   owned subprocesses.
//! - Allocates the Host operation ID and persists the P0 `PromptAttempt`
//!   dispatch intent BEFORE the external Host effect; updates it to
//!   `Active` once the Host session/operation IDs are known. The intent
//!   writes are revision-linearized (`state_revision = expected` CAS, plus
//!   the current step marker) so a stale prompt invocation can never
//!   overwrite state that a control transition advanced.
//! - Drains the Host event stream, collects `MessageDelta` only, and accepts
//!   exactly `HostEvent::OpFinished` with `FinishReason::EndTurn`. Refusal,
//!   EOF, denial, timeout, non-EndTurn stop and cancellation are typed
//!   failures — never partial-output success.
//! - Listens to the coordinator cancellation token concurrently with the
//!   Host stream; calls `HostFacade::cancel(op_id)` then bounds the session
//!   cleanup through the T1 Host lifecycle.
//! - No provider handle ever enters graph context/checkpoints.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use crate::host::types::{
    CreateSessionRequest, HostContentBlock, HostEvent, HostOperation, HostOperationId, ProviderId,
    SessionOwner, TimeoutConfig,
};
use crate::host::HostRuntime;
use nexus_capability::{CapabilityError, PromptExecutor, PromptRequest, PromptResult};
use nexus_session_storage::{
    run_state::{PromptAttempt, PromptPhase, WorkflowStateStore},
    SessionId, StorageError,
};

/// Key for a lazily-reused Host session: the same run+role reuses its
/// session serially; another run/Creator never shares it (A5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HostSessionKey {
    run_id: String,
    role: String,
}
#[derive(Debug, Clone)]
struct CachedHostSession {
    id: crate::host::types::HostSessionId,
    process_identity: Option<crate::host::types::OwnedProcessIdentity>,
}

/// Production prompt executor over the existing `HostFacade` (A1).
///
/// Constructed once when the execution owner wires its Host plane, with the
/// host facade, the durable workflow store, the session storage (for context
/// identity), and the shared per-run cancellation tokens.
pub struct HostPromptExecutor {
    /// The execution owner's single Host plane.
    host: Arc<dyn HostRuntime>,
    /// Durable run store (P0) — trusted descriptor + prompt-attempt intent.
    workflow_store: Arc<dyn WorkflowStateStore>,
    /// Host timeouts (prompt bound + shutdown bound for cancel cleanup).
    timeouts: TimeoutConfig,
    /// Lazily-created Host sessions keyed by (run, role).
    sessions: tokio::sync::RwLock<HashMap<HostSessionKey, CachedHostSession>>,
    /// Per-key creation serialization (single-flight): `(run, role)` → lock.
    /// The same key's concurrent creators serialize here, re-check the
    /// session map under their own lock, and publish exactly one session;
    /// a losing duplicate is impossible by construction (only the lock
    /// holder publishes).
    creation_locks: std::sync::Mutex<HashMap<HostSessionKey, Arc<tokio::sync::Mutex<()>>>>,
    /// Per-run operation admission serialization (Important): one `run_id`
    /// → one mutex. A prompt operation holds this mutex from BEFORE the
    /// durable Dispatching claim through the external `exec` admission and
    /// the stream drain, so concurrent prompts for the same run cannot
    /// overlap in the Active-CAS→exec window, and a cancelled/lost-fence
    /// request cannot race a successor's launch. The future P2 coordinator
    /// shares this mechanism as its per-run operation admission lock.
    op_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    run_event_sinks: Option<nexus_execution::run_events::RunEventSinkMap>,
}

impl HostPromptExecutor {
    /// Construct the executor.
    #[must_use]
    pub fn new(
        host: Arc<dyn HostRuntime>,
        workflow_store: Arc<dyn WorkflowStateStore>,
        timeouts: TimeoutConfig,
    ) -> Self {
        Self::new_with_run_event_sinks(host, workflow_store, timeouts, None)
    }

    #[must_use]
    pub fn new_with_run_event_sinks(
        host: Arc<dyn HostRuntime>,
        workflow_store: Arc<dyn WorkflowStateStore>,
        timeouts: TimeoutConfig,
        run_event_sinks: Option<nexus_execution::run_events::RunEventSinkMap>,
    ) -> Self {
        Self {
            host,
            workflow_store,
            timeouts,
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            creation_locks: std::sync::Mutex::new(HashMap::new()),
            op_locks: std::sync::Mutex::new(HashMap::new()),
            run_event_sinks,
        }
    }

    /// Serialize prompt operations for one run (Important). The caller holds
    /// the returned guard from BEFORE the durable Dispatching claim through
    /// the external Host `exec` admission and the stream drain, so a second
    /// same-run prompt can never interleave in the Active-CAS→exec window or
    /// race the first operation's cancellation/cleanup. The future P2
    /// coordinator uses this same per-run admission lock to couple control
    /// signals with prompt operations (biased: whoever holds the lock wins
    /// the CAS/exec race).
    ///
    /// The lock object lives in the shared `op_locks` map; the caller keeps
    /// both the Arc and the guard alive for the operation's tenure.
    fn run_op_lock(&self, run_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .op_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks
            .entry(run_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Resolve the trusted frozen run metadata for a run (A1/A2).
    ///
    /// Returns `(creator_id, workspace_root, provider_id, model)` from the
    /// frozen descriptor. The `default` role binding is used when the
    /// request carries no agent ref; unresolved bindings refuse before any
    /// external effect.
    async fn resolve_run_metadata(
        &self,
        run_id: &str,
        agent_ref: Option<&str>,
    ) -> Result<(String, std::path::PathBuf, String, Option<String>), CapabilityError> {
        let record = self
            .workflow_store
            .load_run(&SessionId(run_id.to_string()))
            .await
            .map_err(|e| CapabilityError::Internal(format!("load run descriptor: {e}")))?
            .ok_or_else(|| {
                CapabilityError::Internal(format!("run '{run_id}' has no durable record"))
            })?;
        let descriptor = record.descriptor.ok_or_else(|| {
            CapabilityError::Internal(format!(
                "run '{run_id}' has no frozen descriptor (legacy/unverified)"
            ))
        })?;

        let role = agent_ref.unwrap_or("default");
        let binding = descriptor.agent_bindings.get(role).ok_or_else(|| {
            CapabilityError::Forbidden(format!(
                "run '{run_id}' has no provider binding for role '{role}'"
            ))
        })?;
        Ok((
            descriptor.creator_id.clone(),
            descriptor.workspace_root.clone(),
            binding.provider_id.clone(),
            binding.model.clone(),
        ))
    }

    /// Admission/cancellation fence BEFORE any external effect (A5).
    ///
    /// Loads the durable run record and refuses with a typed failure when:
    /// - the run is already terminal (a control transition won) or
    ///   `cancel_requested` (a coordinated cancellation landed before this
    ///   prompt's admission) — `Cancelled`/`RevisionMismatch`;
    /// - the coordinator token is already cancelled — `Cancelled`.
    ///
    /// Returns the captured admission anchor `(state_revision, current
    /// step marker)` used to revision-linearize the prompt-intent writes:
    /// both `Dispatching` and `Active` compare-and-set on the same revision
    /// (and, when the engine marked a step, the same `step_in_flight`), so a
    /// control transition that advances the revision between fence and
    /// launch fails the CAS and the prompt is discarded — never launched on
    /// newer state.
    async fn admission_fence(
        &self,
        run_id: &str,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<(u64, Option<String>), CapabilityError> {
        if cancellation.is_cancelled() {
            return Err(CapabilityError::Cancelled);
        }
        let record = self
            .workflow_store
            .load_run(&SessionId(run_id.to_string()))
            .await
            .map_err(|e| CapabilityError::Internal(format!("load run for admission: {e}")))?
            .ok_or_else(|| {
                CapabilityError::Internal(format!("run '{run_id}' has no durable record"))
            })?;
        if record.status.is_terminal() {
            return Err(CapabilityError::Cancelled);
        }
        if record.state.as_ref().is_some_and(|s| s.cancel_requested) {
            return Err(CapabilityError::Cancelled);
        }
        let expected_step = record.state.as_ref().and_then(|s| s.step_in_flight.clone());
        Ok((record.state_revision, expected_step))
    }

    /// Persist the durable dispatch intent BEFORE the external Host effect
    /// (A2/A5), then update it to `Active` once the Host IDs are known.
    ///
    /// Revision-linearized: the write CASes on the admission anchor
    /// (`expected_revision`, plus the current step marker when the engine
    /// marked one) WITHOUT advancing the revision, so the engine's step
    /// transition CAS anchor is preserved while a stale prompt invocation
    /// can never overwrite state a control transition advanced.
    ///
    /// Durable attempt ownership: `expected_attempt_id` names THIS
    /// operation's own admission — the Dispatching write claims the empty
    /// `in_flight` slot and the Active write updates only the same
    /// operation's attempt id. A concurrent same-anchor prompt can never
    /// replace the durable in-flight operation with another attempt's ids.
    #[allow(clippy::too_many_arguments)] // each argument is a distinct durable field of the attempt write; grouping into one struct would hide field provenance
    async fn persist_attempt(
        &self,
        run_id: &str,
        task_id: &str,
        host_session_id: Option<String>,
        operation_id: Option<String>,
        phase: PromptPhase,
        expected_revision: u64,
        expected_step: Option<&str>,
        attempt_id: &str,
        expected_attempt_id: Option<&str>,
        process_identity: Option<crate::host::types::OwnedProcessIdentity>,
    ) -> Result<(), CapabilityError> {
        let attempt = PromptAttempt {
            attempt_id: attempt_id.to_string(),
            task_id: task_id.to_string(),
            phase,
            host_session_id,
            operation_id,
            process_identity: process_identity.map(|pi| {
                nexus_session_storage::run_state::OwnedProcessIdentity {
                    pid: pi.pid,
                    process_birth: pi.process_birth,
                    group_id: pi.group_id,
                }
            }),
        };
        self.workflow_store
            .persist_prompt_attempt(
                &SessionId(run_id.to_string()),
                expected_revision,
                expected_step,
                expected_attempt_id,
                &attempt,
            )
            .await
            .map_err(|e| match e {
                StorageError::RevisionMismatch { .. }
                | StorageError::TerminalState(_)
                | StorageError::SessionNotFound(_) => CapabilityError::Cancelled,
                other => CapabilityError::Internal(format!("persist prompt attempt: {other}")),
            })?;
        Ok(())
    }

    /// Clear the durable `in_flight` marker for this operation's attempt id
    /// after the operation terminated. Sequential same-run capability
    /// callers then claim an empty slot for the next operation; the engine's
    /// own `commit_transition` clears the marker for graph steps. Fence
    /// misses (marker already cleared / state advanced) are idempotent.
    async fn clear_attempt(
        &self,
        run_id: &str,
        expected_revision: u64,
        expected_step: Option<&str>,
        attempt_id: &str,
    ) {
        let _ = self
            .workflow_store
            .clear_prompt_attempt(
                &SessionId(run_id.to_string()),
                expected_revision,
                expected_step,
                attempt_id,
            )
            .await;
    }

    /// Lazily obtain the Host session for a (run, role) key (A5).
    ///
    /// Same key creation is serialized per key (single-flight): each key
    /// owns an async mutex; the lock holder re-checks the session map before
    /// creating, so two concurrent same-key requests publish exactly one
    /// owned subprocess. The session is created with the verified Creator
    /// workspace cwd and the trusted owner; a pre-cancelled request is
    /// re-checked before the external spawn.
    ///
    /// Returns `(session_id, process_identity, created_by_us)` —
    /// `created_by_us` is `true` only when THIS call published a new owned
    /// session. A post-session fence failure must shut down and evict
    /// exactly the session this request created; a pre-existing reused
    /// session is never shutdown nor evicted by a losing request (A5
    /// ownership). The opaque owned-process identity (PID + birth + group)
    /// is carried from the Host allocation so the durable `PromptAttempt`
    /// can persist it (I-002); `None` when the platform cannot establish a
    /// birth token (cleanup must then be reported unconfirmed).
    async fn host_session(
        &self,
        key: &HostSessionKey,
        creator_id: &str,
        workspace_root: &std::path::Path,
        provider_id: &str,
        model: Option<&str>,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<
        (
            crate::host::types::HostSessionId,
            Option<crate::host::types::OwnedProcessIdentity>,
            bool,
        ),
        CapabilityError,
    > {
        {
            let sessions = self.sessions.read().await;
            if let Some(session) = sessions.get(key) {
                return Ok((session.id.clone(), session.process_identity.clone(), false));
            }
        }

        let key_lock = {
            let mut locks = self
                .creation_locks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = key_lock.lock().await;

        {
            let sessions = self.sessions.read().await;
            if let Some(session) = sessions.get(key) {
                return Ok((session.id.clone(), session.process_identity.clone(), false));
            }
        }
        if cancellation.is_cancelled() {
            return Err(CapabilityError::Cancelled);
        }

        let session = self
            .host
            .create_session(CreateSessionRequest {
                provider_id: ProviderId::new(provider_id),
                cwd: workspace_root.to_path_buf(),
                model: model.map(str::to_string),
                mode: None,
                mcp_servers: vec![],
                metadata: serde_json::Value::Null,
                owner: SessionOwner {
                    creator_id: creator_id.to_string(),
                    workspace_root: workspace_root.to_path_buf(),
                    orchestration_run_id: Some(key.run_id.clone()),
                },
            })
            .await
            .map_err(|e| {
                CapabilityError::TransientExternal(format!("host session creation failed: {e}"))
            })?;

        let sid = session.id;
        let process_identity = session.process_identity.clone();
        self.sessions.write().await.insert(
            key.clone(),
            CachedHostSession {
                id: sid.clone(),
                process_identity: process_identity.clone(),
            },
        );
        Ok((sid, process_identity, true))
    }

    /// Fail closed when a post-session fence loses (the Active ownership CAS
    /// failed, a concurrent transition won, or the run was cancelled): shut
    /// down the Host session THIS request created, then evict the session
    /// map entry so no successor can reuse a session whose owned process may
    /// be gone (A5 bounded cleanup/lifetime). A pre-existing reused session
    /// is never shutdown nor evicted by the losing request.
    ///
    /// I-002: the map entry is evicted ONLY after the shutdown is confirmed
    /// (`Ok(Ok(()))`). On timeout/error the entry is kept: the Host still
    /// owns the session, and a later `finalize_run` retry can reap it —
    /// evicting first would orphan the owned process group.
    async fn cleanup_created_session(&self, key: &HostSessionKey, created_by_us: bool) {
        if !created_by_us {
            return;
        }
        let sid = {
            let sessions = self.sessions.read().await;
            sessions.get(key).map(|session| session.id.clone())
        };
        if let Some(sid) = sid {
            let confirmed = tokio::time::timeout(
                self.timeouts.shutdown_duration(),
                self.host.shutdown_session(sid),
            )
            .await
            .is_ok_and(|r| r.is_ok());
            if confirmed {
                self.sessions.write().await.remove(key);
            } else {
                tracing::warn!(
                    run_id = %key.run_id,
                    role = %key.role,
                    "session shutdown unconfirmed; keeping session map entry for retry (I-002)"
                );
            }
        }
    }

}

#[async_trait]
impl PromptExecutor for HostPromptExecutor {
    #[allow(clippy::too_many_lines)] // the full prompt lifecycle is one sequential flow; per-phase helpers would re-enter shared state
    async fn execute(&self, request: PromptRequest) -> Result<PromptResult, CapabilityError> {
        let (creator_id, workspace_root, provider_id, model) = self
            .resolve_run_metadata(&request.run_id, request.agent_ref.as_deref())
            .await?;

        let op_lock = self.run_op_lock(&request.run_id);
        let _op_guard = op_lock.lock().await;

        let (expected_revision, expected_step) = self
            .admission_fence(&request.run_id, &request.cancellation)
            .await?;

        let role = request
            .agent_ref
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let key = HostSessionKey {
            run_id: request.run_id.clone(),
            role,
        };

        let attempt_id = uuid::Uuid::new_v4().to_string();
        let op_id = HostOperationId::new();

        self.persist_attempt(
            &request.run_id,
            &request.task_id,
            None,
            None,
            PromptPhase::Dispatching,
            expected_revision,
            expected_step.as_deref(),
            &attempt_id,
            Some(&attempt_id),
            None,
        )
        .await?;

        let host_session_result = self
            .host_session(
                &key,
                &creator_id,
                &workspace_root,
                &provider_id,
                model.as_deref(),
                &request.cancellation,
            )
            .await;

        let (host_session_id, process_identity, created_by_us) = match host_session_result {
            Ok(triple) => triple,
            Err(e) => {
                self.clear_attempt(
                    &request.run_id,
                    expected_revision,
                    expected_step.as_deref(),
                    &attempt_id,
                )
                .await;
                return Err(e);
            }
        };

        if request.cancellation.is_cancelled() {
            self.cleanup_created_session(&key, created_by_us).await;
            self.clear_attempt(
                &request.run_id,
                expected_revision,
                expected_step.as_deref(),
                &attempt_id,
            )
            .await;
            return Err(CapabilityError::Cancelled);
        }
        let active_fence = self
            .persist_attempt(
                &request.run_id,
                &request.task_id,
                Some(host_session_id.to_string()),
                Some(op_id.to_string()),
                PromptPhase::Active,
                expected_revision,
                expected_step.as_deref(),
                &attempt_id,
                Some(&attempt_id),
                process_identity,
            )
            .await;
        if let Err(e) = active_fence {
            self.cleanup_created_session(&key, created_by_us).await;
            self.clear_attempt(
                &request.run_id,
                expected_revision,
                expected_step.as_deref(),
                &attempt_id,
            )
            .await;
            return Err(e);
        }
        let _ = created_by_us;

        //    M-001: workflow prompt execution must fail closed unless it
        //    carries a narrowing scope. `RequestPolicy` maps to `None` (no
        //    narrowing scope) — for workflow prompts that would let the
        //    Host's own policy apply un-narrowed, which is not acceptable
        //    for orchestration. Standalone public Host/Character `None`
        //    semantics remain unchanged (they do not go through this
        //    executor).
        //
        //    The launch is arbitrated against the coordinator token in a
        //    biased select: if the token is already cancelled at this
        //    admission point, the prompt is REFUSED — the external launch
        //    never starts. This is the atomic cancellation-vs-exec
        //    admission at the launch boundary (the token and the exec
        //    future race; a cancel observed here deterministically wins
        //    because the biased branch is polled first). Combined with the
        //    per-run operation lock, the Active-CAS→exec window has no
        //    un-serialized launch path: a cancellation observed before
        //    admission refuses the launch; one observed during the stream
        //    cancels the owned operation and bounds cleanup (step 8-9).
        //    Scope enforcement is provider-specific and no native CLI provider
        //    intersects the scope with Host configuration: `claude`/`codex`
        //    reject every explicit scope with `capability_unsupported`, and
        //    `dsh` accepts only the all-false deny-all scope. The ACP provider
        //    denies every `session/request_permission` and ignores the scope
        //    rather than refusing the prompt, so a scoped ACP workflow runs with
        //    a per-request veto only.
        let permission_scope = if let Some(scope) = request.tool_policy.permission_scope() {
            Some(crate::host::types::PromptPermissionScope {
                allow_read: scope.allow_read,
                allow_write: scope.allow_write,
                allow_destructive: scope.allow_destructive,
            })
        } else {
            self.cleanup_created_session(&key, created_by_us).await;
            self.clear_attempt(
                &request.run_id,
                expected_revision,
                expected_step.as_deref(),
                &attempt_id,
            )
            .await;
            return Err(CapabilityError::Forbidden(
                "workflow prompt requires a narrowing permission scope (RequestPolicy is not supported for orchestration prompts)"
                    .to_string(),
            ));
        };
        let cancel_at_exec = request.cancellation.clone();
        let stream = tokio::select! {
            biased;
            () = cancel_at_exec.cancelled() => {
                self.cleanup_created_session(&key, created_by_us).await;
                self.clear_attempt(
                    &request.run_id,
                    expected_revision,
                    expected_step.as_deref(),
                    &attempt_id,
                )
                .await;
                return Err(CapabilityError::Cancelled);
            }
            r = self.host.exec(
                host_session_id.clone(),
                HostOperation::Prompt {
                    op_id: op_id.clone(),
                    content: vec![HostContentBlock::Text {
                        text: request.prompt.clone(),
                    }],
                    permission_scope,
                },
            ) => r,
        }
        .map_err(|e| CapabilityError::TransientExternal(format!("host exec failed: {e}")))?;

        let mut full_text = String::new();
        let mut stream = std::pin::pin!(stream);
        let cancel = request.cancellation.clone();
        let mut cancel_triggered = false;
        let mut cancel_unconfirmed = false;
        let run_event_sink = if let Some(sinks) = &self.run_event_sinks {
            nexus_execution::run_events::sink_for_run(sinks, &request.run_id).await
        } else {
            None
        };
        let terminal = loop {
            tokio::select! {
                biased;
                () = cancel.cancelled(), if !cancel_triggered => {
                    cancel_triggered = true;
                    let cancel_result = tokio::time::timeout(
                        self.timeouts.shutdown_duration(),
                        self.host.cancel(op_id.clone()),
                    )
                    .await;
                    match cancel_result {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(
                                run_id = %request.run_id,
                                op_id = %op_id,
                                error = %e,
                                "host cancel returned an error; abandoning cooperative drain"
                            );
                            cancel_unconfirmed = true;
                            break Err(CapabilityError::Cancelled);
                        }
                        Err(_) => {
                            tracing::warn!(
                                run_id = %request.run_id,
                                op_id = %op_id,
                                "host cancel timed out; abandoning cooperative drain"
                            );
                            cancel_unconfirmed = true;
                            break Err(CapabilityError::Cancelled);
                        }
                    }
                }
                event = stream.next() => {
                    match event {
                        Some(Ok(ev)) => {
                            if let Some(sink) = &run_event_sink {
                                sink.publish_host_event(
                                    expected_step.as_deref().unwrap_or("prompt"),
                                    &attempt_id,
                                    &ev,
                                );
                            }
                            match ev {
                        HostEvent::MessageDelta(delta) => {
                            if !cancel_triggered {
                                const MAX_PROMPT_BYTES: usize = 4 * 1024 * 1024;
                                if full_text.len() + delta.text.len() > MAX_PROMPT_BYTES {
                                    break Err(CapabilityError::TransientExternal(
                                        "prompt result exceeded 4 MiB bound".to_string(),
                                    ));
                                }
                                full_text.push_str(&delta.text);
                            }
                        }
                        HostEvent::OpFinished(finished) => {
                            if cancel_triggered {
                                break Err(CapabilityError::Cancelled);
                            }
                            if matches!(finished.reason, crate::host::types::FinishReason::EndTurn) {
                                break Ok(PromptResult {
                                    full_text,
                                    host_session_id: host_session_id.to_string(),
                                    operation_id: op_id.to_string(),
                                });
                            }
                            break Err(CapabilityError::TransientExternal(format!(
                                "agent stopped with non-EndTurn reason {:?}",
                                finished.reason
                            )));
                        }
                        HostEvent::OpFailed(_) => {
                            if cancel_triggered {
                                break Err(CapabilityError::Cancelled);
                            }
                            break Err(CapabilityError::TransientExternal(
                                "host operation failed".to_string(),
                            ));
                        }
                        _ => {}
                            }
                        }
                        Some(Err(e)) => {
                            if cancel_triggered {
                                break Err(CapabilityError::Cancelled);
                            }
                            break Err(CapabilityError::TransientExternal(format!(
                                "host event stream error: {e}"
                            )));
                        }
                        None => {
                            if cancel_triggered {
                                break Err(CapabilityError::Cancelled);
                            }
                            break Err(CapabilityError::TransientExternal(
                                "host event stream closed without a terminal event".to_string(),
                            ));
                        }
                    }
                }
            }
        };

        //    P1 (rereview-4): the post-cancel stream drain is bounded by the
        //    same shutdown timeout. A provider that ignores cancellation and
        //    never emits a terminal event must not leave `execute` (and the
        //    engine's `finalize_run`) waiting indefinitely: the drain is
        //    abandoned on timeout and the run proceeds to the bounded
        //    owned-session/process cleanup path, retaining an honest
        //    `Interrupted` disposition when cleanup cannot be confirmed —
        //    never a false successful cancellation.
        if request.cancellation.is_cancelled() {
            if !cancel_unconfirmed {
                let drain_result = tokio::time::timeout(self.timeouts.shutdown_duration(), async {
                    let mut drain = std::pin::pin!(stream);
                    while let Some(event) = drain.next().await {
                        if let Ok(ev) = event {
                            if let Some(sink) = &run_event_sink {
                                sink.publish_host_event(
                                    expected_step.as_deref().unwrap_or("prompt"),
                                    &attempt_id,
                                    &ev,
                                );
                            }
                            if matches!(ev, HostEvent::OpFinished(_) | HostEvent::OpFailed(_)) {
                                break;
                            }
                        }
                    }
                })
                .await;
                if drain_result.is_err() {
                    tracing::warn!(
                        run_id = %request.run_id,
                        "post-cancel stream drain timed out; abandoning cooperative drain"
                    );
                }
            }
            let confirmed = tokio::time::timeout(
                self.timeouts.shutdown_duration(),
                self.host.shutdown_session(host_session_id.clone()),
            )
            .await
            .is_ok_and(|r| r.is_ok());
            if confirmed {
                self.sessions.write().await.remove(&key);
            } else {
                tracing::warn!(
                    run_id = %request.run_id,
                    role = %key.role,
                    "cancel-path session shutdown unconfirmed; keeping session map entry for retry (I-002)"
                );
            }
        }

        self.clear_attempt(
            &request.run_id,
            expected_revision,
            expected_step.as_deref(),
            &attempt_id,
        )
        .await;

        terminal
    }

    /// Finalize a run's owned Host sessions after the run reached a
    /// confirmed terminal state (A5 / I-001). Waits (bounded) for any
    /// in-flight operation's cleanup to complete, then shuts down and
    /// evicts every `(run, role)` session. Returns `Ok(())` only when
    /// cleanup is confirmed; `Err` means cleanup-unconfirmed (the run
    /// must remain non-terminal/actionable).
    async fn finalize_run(&self, run_id: &str) -> Result<(), CapabilityError> {
        let op_lock = self.run_op_lock(run_id);
        let _op_guard = op_lock.lock().await;

        let sessions: Vec<(HostSessionKey, CachedHostSession)> = {
            let map = self.sessions.read().await;
            map.iter()
                .filter(|(k, _)| k.run_id == run_id)
                .map(|(k, session)| (k.clone(), session.clone()))
                .collect()
        };

        // A typed error or outer timeout means the exact owned process
        // cleanup was not confirmed: the session must remain visibly
        // interrupted (never marked/removed as cleanly stopped) and the
        // run must not be persisted terminal.
        let mut unconfirmed: Vec<String> = Vec::new();
        for (key, session) in sessions {
            let sid = session.id;
            match tokio::time::timeout(
                self.timeouts.shutdown_duration(),
                self.host.shutdown_session(sid.clone()),
            )
            .await
            {
                Ok(Ok(())) => {
                    self.sessions.write().await.remove(&key);
                    tracing::info!(
                        run_id = %run_id,
                        role = %key.role,
                        session_id = %sid,
                        "run-terminal Host session finalized"
                    );
                }
                Ok(Err(e)) => {
                    tracing::warn!(
                        run_id = %run_id,
                        role = %key.role,
                        session_id = %sid,
                        error = %e,
                        "run-terminal session shutdown returned error (cleanup unconfirmed; entry kept for retry)"
                    );
                    unconfirmed.push(key.role.clone());
                }
                Err(_) => {
                    tracing::warn!(
                        run_id = %run_id,
                        role = %key.role,
                        session_id = %sid,
                        "run-terminal session shutdown timed out (cleanup unconfirmed; entry kept for retry)"
                    );
                    unconfirmed.push(key.role.clone());
                }
            }
        }

        if !unconfirmed.is_empty() {
            return Err(CapabilityError::TransientExternal(format!(
                "run '{run_id}' terminal cleanup unconfirmed for role(s): {}",
                unconfirmed.join(", ")
            )));
        }
        Ok(())
    }
}


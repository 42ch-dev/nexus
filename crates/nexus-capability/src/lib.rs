//! Capability port/error contract plus the registry, builtins and
//! admission/scan/watch machinery (moved from `nexus-orchestration` in v249 C2).

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

/// Errors produced by capability execution.
#[derive(Error, Debug)]
pub enum CapabilityError {
    #[error("invalid input: {0}")]
    InputInvalid(String),
    #[error("transient external error: {0}")]
    TransientExternal(String),
    #[error("permanent external error: {0}")]
    PermanentExternal(String),
    #[error("worker unavailable")]
    WorkerUnavailable,
    #[error("ACP session lost")]
    AcpSessionLost,
    #[error("cancelled")]
    Cancelled,
    #[error("run cancellation unavailable: {0}")]
    CancellationUnavailable(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// The operation is refused because the environment cannot support it at
    /// all (e.g. a no-replace publication on a filesystem without hard links).
    /// Distinct from [`Self::Forbidden`] (a policy/target refusal) and
    /// [`Self::Internal`] (unexpected failure): retrying cannot help.
    #[error("not supported: {0}")]
    NotSupported(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// Resolve a run's coordinator cancellation token from the shared per-run
/// map (A1).
///
/// **Fail-closed**: a run with no registered token returns
/// [`CapabilityError::CancellationUnavailable`]. Callers MUST never mint a
/// fresh token — a token that no coordinator knows about can never be
/// cancelled, so the prompt would execute without a cancellation path.
/// Registration happens at run admission (engine start/spawn/recovery paths);
/// the future P2 coordinator shares this map and the per-run admission lock.
///
/// # Errors
/// Returns [`CapabilityError::CancellationUnavailable`] when `session_id` has
/// no registered coordinator token, or [`CapabilityError::Internal`] when the
/// shared map lock is poisoned.
#[allow(clippy::implicit_hasher)] // DefaultHasher session-cancel map; hashing is not hot on this lookup path
pub fn resolve_session_cancellation(
    session_cancels: &std::sync::RwLock<
        std::collections::HashMap<String, tokio_util::sync::CancellationToken>,
    >,
    session_id: &str,
) -> Result<tokio_util::sync::CancellationToken, CapabilityError> {
    let map = session_cancels
        .read()
        .map_err(|e| CapabilityError::Internal(format!("session cancels lock: {e}")))?;
    map.get(session_id).cloned().ok_or_else(|| {
        CapabilityError::CancellationUnavailable(format!(
            "no coordinator cancellation token registered for run '{session_id}'"
        ))
    })
}

// PromptExecutor — injected production prompt seam (A1)

/// Tool permission policy for a prompt operation (A1).
///
/// Orchestration maps its existing policy to a narrowing [`PromptPermissionScope`]
/// passed with the Host operation. Enforcement is provider-specific and no Host
/// configuration intersection exists: `claude`/`codex` reject every explicit
/// scope with `capability_unsupported`, `dsh` accepts only the all-false scope
/// (mapped to its sealed deny-all recipe) and rejects partially permissive
/// scopes, and ACP ignores the scope while denying every permission request.
/// `AutoGrantAll` produces an explicit all-true scope, which native CLI
/// providers reject today; only `None` runs their default behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    /// All tools auto-granted (V1.0 behavior).
    AutoGrantAll,
    /// Reads allowed, writes require upcall.
    AutoGrantReadOnly,
    /// No tools allowed.
    DenyAll,
    /// Every tool triggers upcall.
    RequestPolicy,
}

impl std::str::FromStr for ToolPolicy {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "auto_grant_all" => Ok(Self::AutoGrantAll),
            "deny_all" => Ok(Self::DenyAll),
            "request_policy" => Ok(Self::RequestPolicy),
            _ => Ok(Self::AutoGrantReadOnly), // safe default
        }
    }
}

impl ToolPolicy {
    /// Serialize to the string form used in IPC.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AutoGrantAll => "auto_grant_all",
            Self::AutoGrantReadOnly => "auto_grant_read_only",
            Self::DenyAll => "deny_all",
            Self::RequestPolicy => "request_policy",
        }
    }

    /// Map this orchestration policy to the narrowing Host permission scope (A1).
    ///
    /// The scope can never elevate Host configuration, and no provider
    /// intersects it with Host configuration. `claude`/`codex` reject every
    /// explicit scope with `capability_unsupported`; `dsh` accepts only the
    /// all-false deny-all scope; ACP ignores the scope. `None` preserves the
    /// standalone Host/Character policy and never means unrestricted.
    #[must_use]
    pub const fn permission_scope(&self) -> Option<PromptPermissionScope> {
        match self {
            Self::AutoGrantAll => Some(PromptPermissionScope {
                allow_read: true,
                allow_write: true,
                allow_destructive: true,
            }),
            Self::AutoGrantReadOnly => Some(PromptPermissionScope {
                allow_read: true,
                allow_write: false,
                allow_destructive: false,
            }),
            Self::DenyAll => Some(PromptPermissionScope {
                allow_read: false,
                allow_write: false,
                allow_destructive: false,
            }),
            Self::RequestPolicy => None,
        }
    }
}

/// Narrowing permission scope for a Host prompt operation (A1).
///
/// Enforcement is provider-specific and is never an intersection with Host
/// configuration. `claude`/`codex` reject every explicit scope with
/// `capability_unsupported`; `dsh` accepts only the all-false scope (its sealed
/// deny-all recipe) and rejects partially permissive scopes; ACP denies every
/// `session/request_permission` and ignores the scope rather than refusing the
/// prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptPermissionScope {
    /// Read-only tools allowed.
    pub allow_read: bool,
    /// Write tools allowed.
    pub allow_write: bool,
    /// Destructive tools allowed.
    pub allow_destructive: bool,
}

/// Typed prompt request (A1).
#[derive(Debug, Clone)]
pub struct PromptRequest {
    /// Trusted run identity.
    pub run_id: String,
    /// Task id the prompt belongs to.
    pub task_id: String,
    /// Optional agent role reference.
    pub agent_ref: Option<String>,
    /// The prompt text.
    pub prompt: String,
    /// Tool policy for this prompt.
    pub tool_policy: ToolPolicy,
    /// Coordinator cancellation token.
    pub cancellation: tokio_util::sync::CancellationToken,
}

/// Typed prompt result (A1).
///
/// Non-EndTurn stop reasons are errors, never success fields.
#[derive(Debug, Clone)]
pub struct PromptResult {
    /// Full message text collected from `MessageDelta` events.
    pub full_text: String,
    /// Host session id the prompt executed on.
    pub host_session_id: String,
    /// Host operation id that produced the result.
    pub operation_id: String,
}

/// Provider trait for production prompt execution (A1).
///
/// Implemented by the daemon-owned `HostPromptExecutor` over the existing
/// `HostFacade`. `nexus-orchestration` stays Host-agnostic: SDK/provider
/// types never enter graph tasks. When absent, capabilities operate in
/// standalone/test mode with clear error messages.
#[async_trait]
pub trait PromptExecutor: Send + Sync {
    /// Execute one prompt through the Host plane.
    ///
    /// Returns the typed result on success, or a [`CapabilityError`] on
    /// refusal/EOF/denial/timeout/cancellation — never a partial-output
    /// success.
    async fn execute(&self, request: PromptRequest) -> Result<PromptResult, CapabilityError>;

    /// Finalize a run's owned Host sessions after the run reached a
    /// confirmed terminal state (A5). Waits (bounded) for any in-flight
    /// operation's cleanup to complete, then shuts down and evicts every
    /// `(run, role)` session. Returns `Ok(())` only when cleanup is
    /// confirmed; `Err` means cleanup-unconfirmed (the run must remain
    /// non-terminal/actionable). Default no-op for non-Host executors.
    async fn finalize_run(&self, _run_id: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
}

/// Provider trait for daemon-side `nexus.*` tool dispatch (DF-47 production wiring).
///
/// A host composition supplies an implementation through
/// `RunnerDeps::daemon_tool_dispatch` / `CapabilityRuntimeDeps::daemon_tool_dispatch`;
/// the core tool execution owner is `CapabilityRegistry::dispatch` in
/// `nexus-core`. Injected into `HostToolCallTask` so the orchestration engine
/// can invoke `nexus.*` tools on a schedule tick in-process.
///
/// Design: `agent-nexus-tool-bridge.md` §7.4, V1.42 P3.
#[async_trait]
pub trait DaemonToolDispatch: Send + Sync {
    /// Dispatch a `nexus.*` tool call through the daemon's unified registry.
    ///
    /// `session_id` is the server-owned engine session id of the invoking run
    /// (read from the graph context `_session_id`), never a wire request field.
    /// Returns the tool result JSON on success, or a `CapabilityError` on failure.
    async fn dispatch_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        request_id: &str,
        session_id: Option<&str>,
    ) -> Result<serde_json::Value, CapabilityError>;
}

/// One staged artifact byte write in a [`WorkspaceExecutor::commit_work_artifact_batch`].
#[derive(Debug, Clone)]
pub struct WorkArtifactBatchEntry {
    /// Artifact path below `Works/<work_ref>/`.
    pub rel_child: String,
    /// Bytes to commit.
    pub content: String,
    /// Whether this write may replace an existing file.
    ///
    /// `false` publishes only when the target does not exist yet, so a file
    /// that appeared after staging is refused instead of overwritten.
    pub replace: bool,
}

/// How long a cancellation may wait for in-flight publication workers before it
/// settles with what has landed so far.
///
/// The wait is bounded so `Drop` never blocks indefinitely; a worker that
/// outlives it has its temp cleanup left best-effort.
pub const PUBLICATION_SETTLEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// State shared by a batch's publications and its caller.
struct BatchProgressState {
    /// Artifacts whose bytes are in place. Held across a publication's rename
    /// and its landed record, so cancellation cannot land between the two.
    landed: std::sync::Mutex<usize>,
    /// The same count, published the moment a publication records it and before
    /// the gate is released, so a settlement that cannot take the gate still
    /// reads every earlier landing instead of losing the confirmed prefix.
    confirmed: std::sync::atomic::AtomicUsize,
    /// Set by the caller's cancellation, read by an in-flight publication.
    cancelled: std::sync::atomic::AtomicBool,
    /// Wakes a suspended publication when cancellation arrives. The blocking
    /// publication waits on it instead of polling.
    cancel_gate: (std::sync::Mutex<bool>, std::sync::Condvar),
    /// Publication workers registered before they were handed to a blocking
    /// pool. Cancellation waits for this to drain, so a queued worker cannot
    /// outlive the settlement and leave its own temp behind.
    in_flight: std::sync::Mutex<usize>,
    idle: std::sync::Condvar,
}

/// Live progress of one running batch: how many artifacts landed, and whether
/// the caller has cancelled.
///
/// One lock makes a cancelled caller and an in-flight publication agree: the
/// publication either completes — recording its landing before the lock is
/// released — or is refused before it renames anything. A caller that cancels
/// therefore never observes a renamed-but-unrecorded write. The returned landed
/// count stays the authoritative result of a completed batch; this receipt
/// covers the case where there is no result.
pub struct WorkArtifactBatchProgress {
    state: std::sync::Arc<BatchProgressState>,
}

impl std::fmt::Debug for WorkArtifactBatchProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkArtifactBatchProgress")
            .field("landed", &self.observed())
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl Clone for WorkArtifactBatchProgress {
    fn clone(&self) -> Self {
        Self {
            state: std::sync::Arc::clone(&self.state),
        }
    }
}

impl Default for WorkArtifactBatchProgress {
    fn default() -> Self {
        Self {
            state: std::sync::Arc::new(BatchProgressState {
                landed: std::sync::Mutex::new(0),
                confirmed: std::sync::atomic::AtomicUsize::new(0),
                cancelled: std::sync::atomic::AtomicBool::new(false),
                cancel_gate: (std::sync::Mutex::new(false), std::sync::Condvar::new()),
                in_flight: std::sync::Mutex::new(0),
                idle: std::sync::Condvar::new(),
            }),
        }
    }
}

/// A publication refused because its batch was cancelled before it could run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArtifactBatchCancelled;

/// Tracks one registered publication worker; dropping it settles the
/// registration and wakes a waiting cancellation.
pub struct PublicationRegistration {
    state: std::sync::Arc<BatchProgressState>,
}

impl Drop for PublicationRegistration {
    fn drop(&mut self) {
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *in_flight = in_flight.saturating_sub(1);
        if *in_flight == 0 {
            self.state.idle.notify_all();
        }
    }
}

impl WorkArtifactBatchProgress {
    /// A receipt reporting no landed artifact and no cancellation yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Report that `landed` artifacts are now in place.
    ///
    /// Monotonic: a late or repeated report never lowers the count, so a reader
    /// running concurrently with the batch only ever moves forward.
    pub fn record(&self, landed: usize) {
        let mut current = self.lock_landed();
        *current = (*current).max(landed);
        self.state
            .confirmed
            .store(*current, std::sync::atomic::Ordering::Release);
        drop(current);
        // A bounded settlement may be waiting for this gate to release.
        self.state.idle.notify_all();
    }

    /// The number of artifacts observed as landed so far.
    #[must_use]
    pub fn observed(&self) -> usize {
        let landed = self.lock_landed();
        let observed = *landed;
        drop(landed);
        observed
    }

    /// Whether the caller has cancelled this batch.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.state
            .cancelled
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Run `commit` as one publication step.
    ///
    /// Refused before it runs when the batch is cancelled. Otherwise `commit`
    /// runs while the share lock is held, and its `landed` answer is recorded
    /// before the lock is released, so cancellation cannot slip between the
    /// publication and its record.
    ///
    /// # Errors
    /// [`WorkArtifactBatchCancelled`] when the batch was cancelled before this
    /// publication started; `commit` does not run in that case.
    #[allow(clippy::significant_drop_tightening)]
    pub fn publish<T>(
        &self,
        commit: impl FnOnce() -> (T, bool),
        on_cancel: impl FnOnce(),
    ) -> Result<T, WorkArtifactBatchCancelled> {
        // Acquire the gate first: a cancellation that wins this race sets the
        // flag and waits on the lock, so it either observes this publication as
        // landed or this call refuses before renaming anything.
        let mut landed = self.lock_landed();
        if self.is_cancelled() {
            // Cleanup runs inside the gate: the canceller cannot settle and
            // roll back directory state until it is done.
            on_cancel();
            return Err(WorkArtifactBatchCancelled);
        }
        let (value, did_land) = commit();
        if did_land {
            *landed += 1;
            self.state
                .confirmed
                .store(*landed, std::sync::atomic::Ordering::Release);
        }
        drop(landed);
        // A bounded settlement may be waiting for this gate to release.
        self.state.idle.notify_all();
        Ok(value)
    }

    /// Deliver the cancellation signal without waiting for any worker.
    ///
    /// The flag is set first, then the cancel gate is notified, so a worker
    /// blocked in [`Self::wait_until_cancelled`] wakes immediately — even when
    /// every blocking thread is busy. A caller that must then settle can queue
    /// that wait without deadlocking behind the worker it has to release.
    pub fn cancel_signal(&self) {
        self.state
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // The predicate update and the notify stay one critical section.
        let mut cancelled = self
            .state
            .cancel_gate
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cancelled = true;
        self.state.cancel_gate.1.notify_all();
        drop(cancelled);
    }

    /// Cancel the batch and return the artifacts landed so far.
    ///
    /// The flag is set first, then the lock is taken: a publication already in
    /// flight records itself before this returns, so no renamed write is
    /// missed.
    #[must_use]
    pub fn cancel_and_observed(&self) -> usize {
        self.cancel_signal();
        // One deadline bounds both waits: registered workers settling (and
        // removing their own prepared temps) and the final landed read.
        self.settle_within(std::time::Instant::now() + PUBLICATION_SETTLEMENT_TIMEOUT)
    }

    /// Settle every registered publication and read the landed count, bounded
    /// by a caller-owned `deadline`.
    ///
    /// The deadline is the caller's, so it covers the delay of handing this
    /// wait to a blocking pool instead of starting only once that job runs.
    #[must_use]
    pub(crate) fn settle_within(&self, deadline: std::time::Instant) -> usize {
        let _ = self.wait_publications_idle_until(deadline);
        self.observed_within(deadline)
    }

    /// The last confirmed landed count, readable without the publication gate.
    ///
    /// Every record and publication stores this before releasing the gate, so
    /// a held gate never hides an earlier landing.
    #[must_use]
    pub fn confirmed(&self) -> usize {
        self.state
            .confirmed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The landed count, read without waiting past `deadline`.
    ///
    /// An active publication records before it releases this gate, so a
    /// successful read is exact. If the gate is still held at the deadline, the
    /// in-flight artifact cannot be observed, but every earlier landing already
    /// published its count: this returns that confirmed prefix (never a lost
    /// one) and leaves only the in-flight artifact's rollback best-effort. The
    /// cancelled flag stays set, so no new publication can start.
    #[must_use]
    #[allow(clippy::significant_drop_tightening)] // the gate guard is the condvar mutex
    fn observed_within(&self, deadline: std::time::Instant) -> usize {
        loop {
            match self.state.landed.try_lock() {
                Ok(observed) => return *observed,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    return *poisoned.into_inner();
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        // The gate holder may still land, but everything already
                        // recorded is confirmed here.
                        return self
                            .state
                            .confirmed
                            .load(std::sync::atomic::Ordering::Acquire);
                    }
                    let in_flight = self
                        .state
                        .in_flight
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let (guard, _) = self
                        .state
                        .idle
                        .wait_timeout(in_flight, remaining)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(guard);
                }
            }
        }
    }

    /// Wait until a cancellation is observed, bounded by `timeout`.
    ///
    /// Used by the cancellation regressions to release a suspended publication
    /// at the moment the batch is cancelled, without polling.
    #[must_use]
    // The guard is moved into the condvar wait: dropping it earlier would
    // release the signal before the wait begins.
    #[allow(clippy::significant_drop_tightening)]
    pub fn wait_until_cancelled(&self, timeout: std::time::Duration) -> bool {
        let cancelled = self
            .state
            .cancel_gate
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (cancelled, _timeout) = self
            .state
            .cancel_gate
            .1
            .wait_timeout_while(cancelled, timeout, |cancelled| !*cancelled)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(cancelled);
        self.is_cancelled()
    }

    /// Wait up to `timeout` for every registered publication worker to settle.
    ///
    /// A worker removes its own prepared temp on every failure exit, so this is
    /// the settlement point a cancellation (or a test) uses before inspecting
    /// the tree. Returns whether every worker settled inside the bound. A
    /// timeout is deliberate: `Drop` must never block indefinitely on a worker
    /// that cannot finish, and a timed-out worker's temp cleanup is then
    /// best-effort. An active publication records its landed count before it
    /// releases the gate, so the count read afterwards is still consistent; a
    /// queued worker sees cancellation and refuses.
    #[must_use]
    pub fn wait_publications_idle(&self, timeout: std::time::Duration) -> bool {
        self.wait_publications_idle_until(std::time::Instant::now() + timeout)
    }

    /// [`Self::wait_publications_idle`] against a shared deadline.
    #[must_use]
    #[allow(clippy::significant_drop_tightening)]
    fn wait_publications_idle_until(&self, deadline: std::time::Instant) -> bool {
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *in_flight > 0 {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .state
                .idle
                .wait_timeout(in_flight, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            in_flight = guard;
        }
        true
    }

    /// Register a publication worker before it is handed to a blocking pool.
    ///
    /// The returned guard decrements when the worker finishes (the worker owns
    /// it), so a cancellation can wait for a queued worker instead of racing
    /// its temp cleanup.
    #[must_use]
    pub fn register_publication(&self) -> PublicationRegistration {
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *in_flight += 1;
        drop(in_flight);
        PublicationRegistration {
            state: std::sync::Arc::clone(&self.state),
        }
    }

    fn lock_landed(&self) -> std::sync::MutexGuard<'_, usize> {
        self.state
            .landed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A batch of Work artifact writes for ONE Work and ONE workspace root.
///
/// Naming both once makes a mixed batch unrepresentable, so the production
/// executor can resolve the Work and acquire its runtime lock exactly once.
#[derive(Debug, Clone)]
pub struct WorkArtifactBatchInput {
    /// The workspace whose `Works/` tree owns every artifact.
    pub workspace_root: String,
    /// The Work directory name (or Work id) every artifact belongs to.
    pub work_ref: String,
    /// The staged writes, in commit order.
    pub artifacts: Vec<WorkArtifactBatchEntry>,
    /// Shared landed progress, updated as each artifact is known to be in place.
    pub progress: WorkArtifactBatchProgress,
    /// The trusted runtime-lock holder of the calling critical section, when it
    /// has one; `None` otherwise. The port reuses a recorded holder only when
    /// it equals this value and otherwise acquires its own lock.
    pub trusted_holder: Option<String>,
}

/// A refused single artifact write and whether it had already landed.
///
/// A durability failure after the publication (rename or hard-link) leaves the
/// bytes in place, and a batch that counts landed writes must see that.
#[derive(Debug)]
pub struct WorkArtifactWriteError {
    /// The bytes are already in place despite the refusal.
    pub landed: bool,
    /// The refusal to report.
    pub error: CapabilityError,
}

/// A failed batch commit and how many of its artifacts had already landed.
///
/// A batch writes its artifacts in order and stops at the first refusal, so the
/// landed prefix is the only part of it that changed the tree. A caller undoing
/// a failed batch must not touch the rest: they were never written.
#[derive(Debug)]
pub struct WorkArtifactBatchError {
    /// How many artifacts, from the front of the batch, were committed before
    /// the refusal.
    pub landed: usize,
    /// The refusal that stopped the batch.
    pub error: CapabilityError,
}

/// Provider trait for production workspace open/commit (v1.188 P3).
#[async_trait]
pub trait WorkspaceExecutor: Send + Sync {
    async fn open(
        &self,
        input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
    ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>;

    async fn commit(
        &self,
        input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
    ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>;

    /// The absolute workspace root whose `Works/` tree this executor commits.
    ///
    /// A builtin resolves its `Works/<work_ref>/` bookkeeping against this
    /// root, so existence checks, directory creation, the port commit and
    /// rollback all address one tree instead of the process cwd.
    ///
    /// Default refuses: an executor with no bound workspace cannot resolve a
    /// target, so no caller falls back to a relative path.
    ///
    /// # Errors
    /// [`CapabilityError::WorkerUnavailable`] when no workspace is bound.
    fn workspace_root(&self) -> Result<std::path::PathBuf, CapabilityError> {
        Err(CapabilityError::WorkerUnavailable)
    }

    /// Whether this executor records Work artifact writes instead of landing
    /// them.
    ///
    /// A scaffold creates the `Works/<work_ref>/` directory skeleton itself,
    /// outside `commit_work_artifact`, so it asks this before touching the
    /// disk: recording bytes that never land must not leave the empty tree
    /// behind them.
    ///
    /// Default is production: an executor that does not say otherwise lands
    /// its writes, so no existing implementation changes behaviour.
    fn records_work_artifacts(&self) -> bool {
        false
    }

    /// Resolve the server-recorded runtime-lock holder of the running schedule
    /// run bound to the trusted session identity, when one owns it.
    ///
    /// `creator_id` and `session_id` are the orchestration context-injected
    /// `_creator_id` / `_session_id` capability inputs, never a caller-supplied
    /// holder. The production executor looks up the running schedule row that
    /// owns `session_id`; every other executor resolves `None`, so a Work
    /// commit keeps acquiring its own lock.
    async fn trusted_schedule_holder(
        &self,
        _creator_id: &str,
        _session_id: &str,
    ) -> Option<String> {
        None
    }

    /// Commit one Work artifact byte write (`Works/<work_ref>/<rel_child>`).
    ///
    /// The single production implementation delegates to the core byte-write
    /// port, so an orchestration caller writes Work bytes under the port's
    /// Work lock and durability path instead of opening its own writer. This
    /// input carries no trusted holder, so the port always acquires its own
    /// lock; a foreign recorded holder (including a schedule holder) blocks.
    ///
    /// Default refuses: every impl that does not write Work bytes stays
    /// untouched and cannot silently acquire a second writer.
    ///
    /// # Errors
    /// [`CapabilityError::InputInvalid`] when the executor carries no Work
    /// artifact port (default), [`CapabilityError::Forbidden`] when the Work
    /// row, creator, workspace or path boundary refuses the write, and
    /// [`CapabilityError::Internal`] on a lookup or write failure.
    async fn commit_work_artifact(
        &self,
        _input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
    ) -> Result<nexus_contracts::local::orchestration::WorkArtifactCommitOutput, CapabilityError>
    {
        Err(CapabilityError::InputInvalid(
            "work artifact commit not wired".into(),
        ))
    }

    /// Commit one artifact and report whether the refusal already published it.
    ///
    /// The default wraps [`Self::commit_work_artifact`], which cannot tell, so it
    /// never reports landed bytes; the production executor overrides this with
    /// the port's reported write stage.
    async fn commit_work_artifact_reported(
        &self,
        input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
    ) -> Result<
        nexus_contracts::local::orchestration::WorkArtifactCommitOutput,
        WorkArtifactWriteError,
    > {
        self.commit_work_artifact(input)
            .await
            .map_err(|error| WorkArtifactWriteError {
                landed: false,
                error,
            })
    }

    /// Validate that `target` (a path below `work_root` = `Works/<work_ref>/`)
    /// resolves inside this executor's own `Works/` boundary, before a scaffold
    /// creates anything there.
    ///
    /// A scaffold creates its directory skeleton before it asks the port to
    /// commit bytes, so the boundary has to be checked here: otherwise a Work
    /// root — or any fixed child directory — that is a symlink out of the tree
    /// would be populated before the first artifact is refused.
    ///
    /// Default accepts: an executor with no filesystem Work tree has no
    /// boundary to defend.
    ///
    /// # Errors
    /// The executor's confinement refusal when the path resolves outside its
    /// own `Works/` tree.
    async fn validate_work_boundary(
        &self,
        _work_root: &std::path::Path,
        _target: &std::path::Path,
    ) -> Result<(), CapabilityError> {
        Ok(())
    }

    /// Commit several artifacts of ONE Work under a single lock cycle.
    ///
    /// The production executor resolves the Work and acquires its runtime lock
    /// once for the whole batch instead of once per artifact. It reuses a
    /// recorded holder only when the batch's
    /// [`WorkArtifactBatchInput::trusted_holder`] is
    /// propagated and equals that holder; otherwise it acquires its own lock,
    /// and any foreign recorded holder blocks the batch.
    ///
    /// Returns how many artifacts landed: the whole batch on success, and on a
    /// refusal the prefix already written before it. The input's
    /// [`WorkArtifactBatchProgress`] is updated as each artifact lands, so a
    /// cancelled caller can read the same prefix without a return value.
    ///
    /// Default falls back to one [`Self::commit_work_artifact`] per artifact,
    /// so an executor that does not batch keeps its per-file behavior. That
    /// fallback cannot honour a per-entry no-replace policy (its single-file
    /// path always replaces); the production port implements both. An empty
    /// batch commits nothing and touches no lock.
    ///
    /// # Errors
    /// The same refusals as [`Self::commit_work_artifact`], for the first
    /// artifact that refuses; nothing after it is committed.
    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        let WorkArtifactBatchInput {
            workspace_root,
            work_ref,
            artifacts,
            progress,
            trusted_holder: _,
        } = batch;
        let mut landed = 0;
        for artifact in artifacts {
            if !artifact.replace {
                // The default has no atomic no-replace publication: this exact
                // target check is a best-effort boundary for a custom executor,
                // not the production hard-link guarantee.
                let target = std::path::Path::new(&workspace_root)
                    .join("Works")
                    .join(&work_ref)
                    .join(&artifact.rel_child);
                if std::fs::symlink_metadata(&target).is_ok() {
                    return Err(WorkArtifactBatchError {
                        landed,
                        error: CapabilityError::Forbidden(format!(
                            "file: '{}' already exists",
                            target.display()
                        )),
                    });
                }
            }
            match self
                .commit_work_artifact_reported(
                    nexus_contracts::local::orchestration::WorkArtifactCommitInput {
                        workspace_root: workspace_root.clone(),
                        work_ref: work_ref.clone(),
                        rel_child: artifact.rel_child,
                        content: artifact.content,
                    },
                )
                .await
            {
                Ok(_) => {
                    landed += 1;
                    progress.record(landed);
                }
                Err(failure) => {
                    if failure.landed {
                        landed += 1;
                        progress.record(landed);
                    }
                    return Err(WorkArtifactBatchError {
                        landed,
                        error: failure.error,
                    });
                }
            }
        }
        Ok(landed)
    }
}

/// Provider for live workspace session state (v1.188 P3).
///
/// Preset conditional edges may reference `_context.workspace.<field>`. The
/// graph task resolves that object from this provider at
/// expression-evaluation time, so the branch sees the REAL durable workspace
/// state owned by the daemon's workspace authority — never a synthetic
/// placeholder. `None` (no provider) leaves `_context.workspace` absent.
#[async_trait]
pub trait WorkspaceStateProvider: Send + Sync {
    /// Latest durable workspace state, or `None` when the workspace has no
    /// committed session yet.
    async fn workspace_state(&self) -> Option<serde_json::Value>;
}

/// Provenance of a capability (AR-40).
///
/// Marker-only: `Builtin` is the default (zero edits to the ~34 builtin
/// impls); `User` marks a locally-installed user capability. The enum stays
/// in the private capability contract and NEVER crosses into
/// `nexus-contracts` (dependency direction, AR-40) — the wire layer maps it
/// to the `"builtin"` / `"user"` string enum itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityOrigin {
    /// Shipped with the engine (default).
    Builtin,
    /// Installed by a developer at `~/.nexus42/capabilities/<name>/`.
    User,
}

/// A capability that can be invoked as a graph-flow Task node.
///
/// Per the design spec, every capability ships its own input/output JSON Schema
/// as `&'static str` constants. These are **local** types, not wire contracts.
#[async_trait]
pub trait Capability: Send + Sync {
    /// Dot-separated capability name, e.g. `"sync.pull"`.
    fn name(&self) -> &'static str;

    /// JSON Schema (draft 2020-12) describing valid inputs.
    fn input_schema(&self) -> &'static str;

    /// JSON Schema (draft 2020-12) describing the output shape.
    fn output_schema(&self) -> &'static str;

    /// Provenance marker (AR-40). Defaults to [`CapabilityOrigin::Builtin`] —
    /// only user-installed capabilities override it.
    fn origin(&self) -> CapabilityOrigin {
        CapabilityOrigin::Builtin
    }

    /// Whether this instance carries an EXECUTABLE binding in this build
    /// (C3 contract: `get`/`iter` are real executable lookups and must not
    /// yield a row that can only refuse).
    ///
    /// The default is `true` — every pool/prompt-backed builtin is runnable
    /// by construction. Only the compute-bound rows (`narrative.compute`,
    /// user capabilities) override it: they are `false` when their engine
    /// binding is unavailable (`wasm` off, or no engine was injected), in
    /// which case the row survives only in the reservation
    /// ([`CapabilityRegistry::reserved_names`]) and the metadata surface.
    fn runnable(&self) -> bool {
        true
    }

    /// Execute the capability with the given input.
    ///
    /// Returns a JSON `Value` on success or a [`CapabilityError`].
    async fn run(&self, input: Value) -> Result<Value, CapabilityError>;
}

// Registry + admission/scan/watch + builtins (moved from
// `nexus-orchestration/src/capability/` in v249 C2)

pub mod admission;
pub mod builtins;
pub mod compute_input_builder;
pub mod extraction_target;
// Test-only pool bootstrap shared by this crate's unit tests. Not a shipping
// surface: compiled only under `cfg(test)`, never re-exported.
#[cfg(test)]
pub(crate) mod pool_test_support;
pub mod rules_layers;
pub mod scan;
pub mod state_delta;
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_support;
pub mod user_capability;
pub mod watch;

use std::path::Path;
use std::sync::Arc;

/// Whether `path` names an already occupied filesystem entry, without
/// following a symlink.
///
/// `Path::exists` is `metadata().is_ok()`, and `metadata` follows the link: a
/// dangling symlink answers `false`, so an ownership check built on it decides
/// the name is free, writes through it and later rolls back a name the user
/// owns. `symlink_metadata` answers the question the bookkeeping actually asks.
pub(crate) fn path_is_occupied(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Runtime dependencies injected through `CapabilityRegistry::with_runtime_deps`.
///
/// Groups pool and prompt executor so daemon boot can construct a single
/// struct and pass it to the registry factory.
///
/// `Clone` (V1.176 P1, AR-92 #3): the hot-reload watcher retains a cloned
/// copy from boot to rebuild fresh registries on the same admission path.
#[derive(Clone)]
pub struct CapabilityRuntimeDeps {
    /// Pool for pool-backed capabilities (`kb.extract_work`, etc.).
    pub pool: Option<sqlx::SqlitePool>,
    /// Production prompt executor for LLM-backed capabilities (`judge.llm`,
    /// `context.summarize`, `acp.prompt`, `nexus.llm.extract`).
    pub prompt_executor: Option<std::sync::Arc<dyn PromptExecutor>>,
    /// Per-run coordinator cancellation tokens (A1) — the executor listens to
    /// the token for the current run concurrently with the Host stream.
    pub session_cancels: std::sync::Arc<
        std::sync::RwLock<std::collections::HashMap<String, tokio_util::sync::CancellationToken>>,
    >,
    /// Daemon-side tool dispatch for `nexus.*` tools (DF-47, V1.42 P3).
    pub daemon_tool_dispatch: Option<std::sync::Arc<dyn DaemonToolDispatch>>,
    /// CDN fetch config for `registry.refresh` (V1.57 P1 — constructor-injected).
    pub cdn_config: Option<builtins::CdnConfig>,
    /// Production workspace executor for `workspace.open` / `workspace.commit`.
    pub workspace_executor: Option<std::sync::Arc<dyn WorkspaceExecutor>>,
}

/// Registry of available capabilities.
///
/// Built at daemon startup and **rebuilt as a fresh instance** on
/// user-capability hot reload (V1.176 P1, AR-92): the live generation is
/// held by the shared [`CapabilityRegistryHolder`] and the watcher swaps in
/// a rebuilt registry on scan-dir changes. An instance is immutable after
/// construction.
///
/// Capabilities are stored in a `Vec` for ordered iteration, with a `HashMap`
/// index for O(1) lookup by name. The index is built eagerly by every
/// constructor and append path — never lazily.
pub struct CapabilityRegistry {
    capabilities: Vec<Box<dyn Capability>>,
    /// Eager index: `name` → position in `capabilities`. Built by every
    /// constructor and append path (never on-demand).
    index: Option<std::collections::HashMap<&'static str, usize>>,
}

impl CapabilityRegistry {
    /// Create a registry pre-populated with all built-in capabilities.
    ///
    /// Built-ins: `sync.pull`, `sync.push`, `outbox.flush`, `outbox.compact`,
    /// `workspace.open`, `workspace.commit`, `registry.refresh`,
    /// `creator.read_memory`, `creator.write_memory`, `creator.inject_prompt`,
    /// `creator.write_brief`, `judge.rule`, `acp.prompt`, `judge.llm`,
    /// `context.summarize`, `kb.extract_work`,
    /// `nexus.llm.extract`, `soul.experience.aggregate`,
    /// `narrative.compute`.
    ///
    /// `kb.extract_work` is created without a pool (placeholder mode).
    /// Use [`with_builtins_and_pool`] for full e2e support.
    #[must_use]
    pub fn with_builtins() -> Self {
        let caps: Vec<Box<dyn Capability>> = vec![
            Box::new(builtins::SyncPull),
            Box::new(builtins::SyncPush),
            Box::new(builtins::OutboxFlush::new()),
            Box::new(builtins::OutboxCompact::new()),
            Box::new(builtins::WorkspaceOpen::new()),
            Box::new(builtins::WorkspaceCommit::new()),
            Box::new(builtins::RegistryRefresh::new()),
            Box::new(builtins::CreatorReadMemory::new()),
            Box::new(builtins::CreatorWriteMemory::new()),
            Box::new(builtins::CreatorInjectPrompt::new()),
            Box::new(builtins::CreatorWriteBrief::new()),
            Box::new(builtins::JudgeRule),
            Box::new(builtins::AcpPrompt::new()),
            Box::new(builtins::JudgeLlm::new()),
            Box::new(builtins::ContextSummarize::new()),
            Box::new(builtins::KbExtractWork::new()),
            Box::new(builtins::LlmExtract::new()),
            Box::new(builtins::SoulExperienceAggregate),
            // F6 (C-001): register novel.project_scaffold in the
            // pool-less registry so embedded preset validation can
            // resolve it. The pool-bound variant is registered via
            // [`with_builtins_and_pool`] for runtime use.
            Box::new(builtins::NovelProjectScaffold::new()),
            // P3 (T3): register novel.chapter_transition for chapter
            // status transitions (DB + frontmatter).
            Box::new(builtins::NovelChapterTransition::new()),
            // V1.52 T-A P2: register essay.project_scaffold for
            // embedded preset validation.
            Box::new(builtins::EssayProjectScaffold::new()),
            // V1.63 P2: register essay.draft_status.finalize for the
            // essay-writing preset's finalize_commit state. This registry
            // carries no workspace executor, so the instance is
            // validation-only — `with_runtime_deps` registers the executable
            // one.
            Box::new(builtins::EssayDraftStatusFinalize::new()),
            // V1.54 P1: register game_bible.project_scaffold for
            // embedded preset validation.
            Box::new(builtins::GameBibleProjectScaffold::new()),
            // V1.55 P3: register script.project_scaffold for
            // embedded preset validation.
            Box::new(builtins::ScriptProjectScaffold::new()),
            // V1.56 P-last R-V155P2-F002: game_bible.section_status.update
            Box::new(builtins::GameBibleSectionStatusUpdate::new()),
            // V1.67 P2 (R-V160P1-QC1-W001): script.section_status.update
            Box::new(builtins::ScriptSectionStatusUpdate::new()),
            // V1.60 P0: DF-46 local parity — 5 orchestration-scope capabilities
            // (pool-less; return WorkerUnavailable without a pool).
            Box::new(builtins::WorldStateQuery::new()),
            Box::new(builtins::WorldDeltaPropose::new()),
            Box::new(builtins::WorldDeltaApply::new()),
            Box::new(builtins::TimelineEventAppend::new()),
            Box::new(builtins::ForkCreate::new()),
            // V1.61 P3: narrative.compute — sandboxed WASM compute for world state.
            Box::new(builtins::NarrativeCompute::new()),
        ];
        let mut reg = Self {
            capabilities: caps,
            index: None,
        };
        reg.build_index();
        reg
    }

    /// Create a registry with built-in capabilities and a pool.
    ///
    /// Same as [`with_builtins`] but `kb.extract_work` receives the pool
    /// for full e2e lifecycle, and all creator capabilities receive a
    /// [`builtins::CreatorCapabilityStore`] for real memory I/O
    /// and prompt injection persistence.
    #[must_use]
    pub fn with_builtins_and_pool(pool: sqlx::SqlitePool) -> Self {
        let creator_store = Arc::new(builtins::CreatorCapabilityStore::new(pool.clone()));
        let caps: Vec<Box<dyn Capability>> = vec![
            Box::new(builtins::SyncPull),
            Box::new(builtins::SyncPush),
            Box::new(builtins::OutboxFlush::with_pool(pool.clone())),
            Box::new(builtins::OutboxCompact::with_pool(pool.clone())),
            Box::new(builtins::WorkspaceOpen::new()),
            Box::new(builtins::WorkspaceCommit::new()),
            Box::new(builtins::RegistryRefresh::new()),
            Box::new(builtins::CreatorReadMemory::with_store(
                creator_store.clone(),
            )),
            Box::new(builtins::CreatorWriteMemory::with_store(
                creator_store.clone(),
            )),
            Box::new(builtins::CreatorInjectPrompt::with_store(
                creator_store.clone(),
            )),
            Box::new(builtins::CreatorWriteBrief::with_store(creator_store)),
            Box::new(builtins::JudgeRule),
            Box::new(builtins::AcpPrompt::new()),
            Box::new(builtins::JudgeLlm::new()),
            Box::new(builtins::ContextSummarize::new()),
            Box::new(builtins::KbExtractWork::with_pool(pool.clone())),
            Box::new(builtins::LlmExtract::new()),
            Box::new(builtins::SoulExperienceAggregate),
            Box::new(builtins::NovelProjectScaffold::with_pool(pool.clone())),
            Box::new(builtins::NovelChapterTransition::with_pool(pool.clone())),
            // V1.52 T-A P2: essay.project_scaffold with pool.
            Box::new(builtins::EssayProjectScaffold::with_pool(pool.clone())),
            // V1.63 P2: essay.draft_status.finalize (pool only, no workspace
            // executor — validation-only here; `with_runtime_deps` registers
            // the executable instance).
            Box::new(builtins::EssayDraftStatusFinalize::new()),
            // V1.54 P1: game_bible.project_scaffold with pool.
            Box::new(builtins::GameBibleProjectScaffold::with_pool(pool.clone())),
            // V1.55 P3: script.project_scaffold with pool.
            Box::new(builtins::ScriptProjectScaffold::with_pool(pool.clone())),
            // V1.56 P-last R-V155P2-F002: game_bible.section_status.update
            Box::new(builtins::GameBibleSectionStatusUpdate::new()),
            // V1.67 P2 (R-V160P1-QC1-W001): script.section_status.update
            Box::new(builtins::ScriptSectionStatusUpdate::new()),
            // V1.60 P0: DF-46 local parity — 5 orchestration-scope capabilities.
            Box::new(builtins::WorldStateQuery::with_pool(pool.clone())),
            Box::new(builtins::WorldDeltaPropose::with_pool(pool.clone())),
            Box::new(builtins::WorldDeltaApply::with_pool(pool.clone())),
            Box::new(builtins::TimelineEventAppend::with_pool(pool.clone())),
            Box::new(builtins::ForkCreate::with_pool(pool.clone())),
            // V1.61 P3: narrative.compute with pool.
            Box::new(builtins::NarrativeCompute::with_pool(pool)),
        ];
        let mut reg = Self {
            capabilities: caps,
            index: None,
        };
        reg.build_index();
        reg
    }

    /// Create a registry with runtime dependencies injected.
    ///
    /// Production daemon boot should use this constructor when both a pool
    /// and worker provider are available. Capabilities without runtime deps
    /// are constructed in their default (standalone) form.
    ///
    /// `narrative.compute` registers pool-bound but **engine-less** (C3): a
    /// plain constructor never mints an engine, so this constructor cannot
    /// create a second engine or a per-reload one. Real compute attachment is
    /// explicit — [`CapabilityRegistry::with_runtime_deps_and_wasm`] injects
    /// the daemon-wide singleton engine + cache; without it, invoking
    /// `narrative.compute` refuses `WorkerUnavailable` while the row stays
    /// registered and describable.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn with_runtime_deps(deps: &CapabilityRuntimeDeps) -> Self {
        let narrative_compute = deps
            .pool
            .as_ref()
            .map_or_else(builtins::NarrativeCompute::new, |pool| {
                builtins::NarrativeCompute::with_pool(pool.clone())
            });
        Self::build_with_narrative_compute(deps, narrative_compute)
    }

    /// Create a registry with runtime dependencies **and** a daemon-wide
    /// singleton `WasmEngine` + `ModuleCache` injected into `narrative.compute`
    /// (P-last T1/T4 — closes R-V161P3-PERF-001/002).
    ///
    /// The daemon builds exactly one engine + one cache at boot (pre-warmed
    /// with embedded and user-installed modules) and passes them here so module
    /// compilation happens once process-wide and is reused by every compute
    /// invocation. When `deps.pool` is absent, `narrative.compute` falls back
    /// to its standalone (`WorkerUnavailable`) form.
    #[must_use]
    #[cfg(feature = "wasm")]
    pub fn with_runtime_deps_and_wasm(
        deps: &CapabilityRuntimeDeps,
        engine: std::sync::Arc<nexus_wasm_host::WasmEngine>,
        module_cache: std::sync::Arc<nexus_wasm_host::ModuleCache>,
    ) -> Self {
        let narrative_compute =
            deps.pool
                .as_ref()
                .map_or_else(builtins::NarrativeCompute::new, |pool| {
                    builtins::NarrativeCompute::with_pool_and_engine(
                        pool.clone(),
                        engine,
                        module_cache,
                    )
                });
        Self::build_with_narrative_compute(deps, narrative_compute)
    }

    /// Create a registry with runtime dependencies, the daemon-wide singleton
    /// `WasmEngine` + `ModuleCache`, **and** user capabilities scanned from
    /// `scan_dir` (V1.172 P0, DR-10; AR-36).
    ///
    /// Builds the base via [`with_runtime_deps_and_wasm`], appends the
    /// admitted user capabilities **after** builtins, then rebuilds the eager
    /// name index. The scan is fail-safe by contract (AR-35): a missing
    /// directory or a bad descriptor never fails boot — bad entries land in
    /// `outcome.skipped` with named reasons (already `warn!`-logged).
    #[must_use]
    #[cfg(feature = "wasm")]
    pub fn with_runtime_deps_and_wasm_and_user_caps(
        deps: &CapabilityRuntimeDeps,
        engine: std::sync::Arc<nexus_wasm_host::WasmEngine>,
        module_cache: std::sync::Arc<nexus_wasm_host::ModuleCache>,
        scan_dir: &std::path::Path,
    ) -> (Self, scan::ScanOutcome) {
        let engine_handle = engine.clone();
        let module_cache_handle = module_cache.clone();
        let mut reg = Self::with_runtime_deps_and_wasm(deps, engine, module_cache);
        let outcome = reg.append_user_caps_with_executor(
            scan_dir,
            Some(&engine_handle),
            Some(&module_cache_handle),
        );
        (reg, outcome)
    }

    /// Create a registry with runtime dependencies **and** user capabilities
    /// scanned from `scan_dir`, on the engine-less boot path (V1.172 P0,
    /// DR-10; AR-36/AR-44).
    ///
    /// Engine-less arm of the AR-36 pair: user capabilities still register
    /// (discoverable); their stub `run()` returns `WorkerUnavailable` until P1
    /// wires the executor.
    #[must_use]
    pub fn with_runtime_deps_and_user_caps(
        deps: &CapabilityRuntimeDeps,
        scan_dir: &std::path::Path,
    ) -> (Self, scan::ScanOutcome) {
        let mut reg = Self::with_runtime_deps(deps);
        let outcome = reg.append_user_caps(scan_dir);
        (reg, outcome)
    }

    /// Append admitted user capabilities after builtins and rebuild the eager
    /// index (AR-36). Shared by the two user-capability constructors.
    ///
    /// The engine arm passes the daemon-wide [`WasmEngine`] + [`ModuleCache`]
    /// (some/some) so each admitted capability's real executor (AR-37) can
    /// compile/run; the engine-less arm passes `None`/`None` (AR-44) so
    /// `run()` returns `WorkerUnavailable`. Handles are forwarded into the
    /// scan so `UserCapability::new` carries them from construction.
    ///
    /// Builtin collision (AR-43 gate 1): the scan admits against the
    /// registry's builtin name set (`self.capabilities` — the builtins built
    /// by the constructor), so a user capability whose name equals a builtin
    /// is **skipped inside the scan** (builtin wins — AR-36/AR-43). Each
    /// collision lands in `outcome.skipped` with the named `NameCollision`
    /// reason and is `warn!`-logged before the append.
    fn append_user_caps(&mut self, scan_dir: &std::path::Path) -> scan::ScanOutcome {
        // Collision ownership derives from THE DECLARATION (C3 contract),
        // never from constructed handler objects: a builtin declared without
        // a handler object still blocks a user capability from claiming its
        // name.
        let builtin_names: std::collections::HashSet<&str> =
            nexus_preset::capability_catalog::builtin_names().collect();
        let outcome = scan::scan_user_capabilities(scan_dir, &builtin_names);
        self.append_user_cap_entries(&outcome.admitted);
        outcome
    }

    /// Engine boot arm of [`append_user_caps`]: forwards the daemon-wide
    /// executor handles into the scan so `UserCapability::new_with_executor`
    /// carries them from construction (AR-37).
    #[cfg(feature = "wasm")]
    fn append_user_caps_with_executor(
        &mut self,
        scan_dir: &std::path::Path,
        engine: Option<&std::sync::Arc<nexus_wasm_host::WasmEngine>>,
        module_cache: Option<&std::sync::Arc<nexus_wasm_host::ModuleCache>>,
    ) -> scan::ScanOutcome {
        // Collision ownership derives from THE DECLARATION (C3 contract),
        // never from constructed handler objects — same as the engine-less
        // arm.
        let builtin_names: std::collections::HashSet<&str> =
            nexus_preset::capability_catalog::builtin_names().collect();
        let outcome = scan::scan_user_capabilities_with_executor(
            scan_dir,
            &builtin_names,
            engine,
            module_cache,
        );
        self.append_user_cap_entries(&outcome.admitted);
        outcome
    }

    /// Box and append `admitted` after builtins and rebuild the eager index —
    /// the single registry-append seam shared by the boot constructors
    /// ([`append_user_caps`]) and the hot-reload watcher
    /// (`rebuild_registry_with_merge`, V1.176 P1 M-3) so the boxing stays in
    /// one place.
    fn append_user_cap_entries(&mut self, admitted: &[crate::user_capability::UserCapability]) {
        for cap in admitted {
            self.capabilities
                .push(Box::new(cap.clone()) as Box<dyn Capability>);
        }
        self.build_index();
    }

    /// Shared body of [`with_runtime_deps`] / [`with_runtime_deps_and_wasm`],
    /// parameterized only by the `narrative.compute` instance to register.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    fn build_with_narrative_compute(
        deps: &CapabilityRuntimeDeps,
        narrative_compute: builtins::NarrativeCompute,
    ) -> Self {
        let kb = deps
            .pool
            .as_ref()
            .map_or_else(builtins::KbExtractWork::new, |pool| {
                builtins::KbExtractWork::with_pool(pool.clone())
            });

        let judge_llm =
            deps.prompt_executor
                .as_ref()
                .map_or_else(builtins::JudgeLlm::new, |executor| {
                    builtins::JudgeLlm::with_prompt_executor(executor.clone())
                        .with_session_cancels(deps.session_cancels.clone())
                });

        let context_summarize = deps.prompt_executor.as_ref().map_or_else(
            builtins::ContextSummarize::new,
            |executor| {
                builtins::ContextSummarize::with_prompt_executor(executor.clone())
                    .with_session_cancels(deps.session_cancels.clone())
            },
        );

        // V1.51 T-A P0: nexus.llm.extract reuses the same prompt executor as
        // judge.llm / context.summarize / acp.prompt (compass §0.1 #7). It also
        // gets the engine pool so it can re-resolve the World target's stored
        // ownership rather than trusting the (preset-reachable) input.
        let llm_extract =
            deps.prompt_executor
                .as_ref()
                .map_or_else(builtins::LlmExtract::new, |executor| {
                    let cap = builtins::LlmExtract::with_prompt_executor(executor.clone())
                        .with_session_cancels(deps.session_cancels.clone());
                    match deps.pool.as_ref() {
                        Some(pool) => cap.with_pool(pool.clone()),
                        None => cap,
                    }
                });

        let acp_prompt =
            deps.prompt_executor
                .as_ref()
                .map_or_else(builtins::AcpPrompt::new, |executor| {
                    builtins::AcpPrompt::with_prompt_executor(executor.clone())
                        .with_session_cancels(deps.session_cancels.clone())
                });

        // V1.57 P1: cdn_config is constructor-injected (no global state).
        let registry_refresh = deps
            .cdn_config
            .as_ref()
            .map_or_else(builtins::RegistryRefresh::new, |cdn| {
                builtins::RegistryRefresh::with_cdn(cdn.clone())
            });

        let creator_store = deps.pool.as_ref().map(|pool| {
            std::sync::Arc::new(builtins::CreatorCapabilityStore::from_arc(
                std::sync::Arc::new(pool.clone()),
            ))
        });

        let creator_read = creator_store
            .as_ref()
            .map_or_else(builtins::CreatorReadMemory::new, |store| {
                builtins::CreatorReadMemory::with_store(store.clone())
            });
        let creator_write = creator_store
            .as_ref()
            .map_or_else(builtins::CreatorWriteMemory::new, |store| {
                builtins::CreatorWriteMemory::with_store(store.clone())
            });
        let creator_inject = creator_store
            .as_ref()
            .map_or_else(builtins::CreatorInjectPrompt::new, |store| {
                builtins::CreatorInjectPrompt::with_store(store.clone())
            });
        let creator_write_brief = creator_store
            .as_ref()
            .map_or_else(builtins::CreatorWriteBrief::new, |store| {
                builtins::CreatorWriteBrief::with_store(store.clone())
            });

        let outbox_flush = deps
            .pool
            .as_ref()
            .map_or_else(builtins::OutboxFlush::new, |pool| {
                builtins::OutboxFlush::with_pool(pool.clone())
            });
        let outbox_compact = deps
            .pool
            .as_ref()
            .map_or_else(builtins::OutboxCompact::new, |pool| {
                builtins::OutboxCompact::with_pool(pool.clone())
            });

        let workspace_open = deps
            .workspace_executor
            .as_ref()
            .map_or_else(builtins::WorkspaceOpen::new, |executor| {
                builtins::WorkspaceOpen::with_workspace_executor(executor.clone())
            });
        let workspace_commit = deps
            .workspace_executor
            .as_ref()
            .map_or_else(builtins::WorkspaceCommit::new, |executor| {
                builtins::WorkspaceCommit::with_workspace_executor(executor.clone())
            });

        let caps: Vec<Box<dyn Capability>> = vec![
            Box::new(builtins::SyncPull),
            Box::new(builtins::SyncPush),
            Box::new(outbox_flush),
            Box::new(outbox_compact),
            Box::new(workspace_open),
            Box::new(workspace_commit),
            Box::new(registry_refresh),
            Box::new(creator_read),
            Box::new(creator_write),
            Box::new(creator_inject),
            Box::new(creator_write_brief),
            Box::new(builtins::JudgeRule),
            Box::new(acp_prompt),
            Box::new(judge_llm),
            Box::new(context_summarize),
            Box::new(kb),
            Box::new(llm_extract),
            Box::new(builtins::SoulExperienceAggregate),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::NovelProjectScaffold::new, |pool| {
                        builtins::NovelProjectScaffold::with_pool(pool.clone())
                    })
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::NovelChapterTransition::new, |pool| {
                        builtins::NovelChapterTransition::with_pool(pool.clone())
                    })
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.52 T-A P2: essay.project_scaffold with runtime deps.
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::EssayProjectScaffold::new, |pool| {
                        builtins::EssayProjectScaffold::with_pool(pool.clone())
                    })
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.63 P2: essay.draft_status.finalize — the essay preset's
            // finalize_commit writer. It writes Work bytes, so it needs the
            // runtime executor; `with_builtins` registers it without one and
            // therefore stays validation-only.
            Box::new(
                builtins::EssayDraftStatusFinalize::new()
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.54 P1: game_bible.project_scaffold with runtime deps.
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::GameBibleProjectScaffold::new, |pool| {
                        builtins::GameBibleProjectScaffold::with_pool(pool.clone())
                    })
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.55 P3: script.project_scaffold with runtime deps.
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::ScriptProjectScaffold::new, |pool| {
                        builtins::ScriptProjectScaffold::with_pool(pool.clone())
                    })
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.56 P-last R-V155P2-F002: game_bible.section_status.update
            Box::new(
                builtins::GameBibleSectionStatusUpdate::new()
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.67 P2 (R-V160P1-QC1-W001): script.section_status.update
            Box::new(
                builtins::ScriptSectionStatusUpdate::new()
                    .with_workspace_executor(deps.workspace_executor.clone()),
            ),
            // V1.60 P0: DF-46 local parity — 5 orchestration-scope capabilities
            // (pool-conditional; pool-less returns WorkerUnavailable).
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::WorldStateQuery::new, |pool| {
                        builtins::WorldStateQuery::with_pool(pool.clone())
                    }),
            ),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::WorldDeltaPropose::new, |pool| {
                        builtins::WorldDeltaPropose::with_pool(pool.clone())
                    }),
            ),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::WorldDeltaApply::new, |pool| {
                        builtins::WorldDeltaApply::with_pool(pool.clone())
                    }),
            ),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::TimelineEventAppend::new, |pool| {
                        builtins::TimelineEventAppend::with_pool(pool.clone())
                    }),
            ),
            Box::new(
                deps.pool
                    .as_ref()
                    .map_or_else(builtins::ForkCreate::new, |pool| {
                        builtins::ForkCreate::with_pool(pool.clone())
                    }),
            ),
            // V1.61 P3: narrative.compute — the caller decides the compute
            // attachment: `with_runtime_deps` registers the pool-bound but
            // engine-less form (WorkerUnavailable on invoke); only
            // `with_runtime_deps_and_wasm` injects the daemon-wide singleton
            // engine + cache (C3: never a second or per-reload engine).
            Box::new(narrative_compute),
        ];
        let mut reg = Self {
            capabilities: caps,
            index: None,
        };
        reg.build_index();
        reg
    }

    /// Create a registry from an explicit capability set (for testing and
    /// the engine-contract integration cases that inject a probe registry).
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn with_capabilities(caps: Vec<Box<dyn Capability>>) -> Self {
        let mut reg = Self {
            capabilities: caps,
            index: None,
        };
        reg.build_index();
        reg
    }

    /// Create an empty registry (for testing).
    #[must_use]
    pub fn empty() -> Self {
        let mut reg = Self {
            capabilities: Vec::new(),
            index: None,
        };
        reg.build_index();
        reg
    }

    /// Build the name-to-index `HashMap` for O(1) lookups.
    ///
    /// Called by every constructor and by the append seam
    /// ([`append_user_cap_entries`]) after `capabilities` is populated —
    /// the index is eager, never built on demand (M-4).
    fn build_index(&mut self) {
        let mut idx = std::collections::HashMap::with_capacity(self.capabilities.len());
        for (i, cap) in self.capabilities.iter().enumerate() {
            idx.insert(cap.name(), i);
        }
        self.index = Some(idx);
    }

    /// Look up a capability by its dot-separated name — a REAL EXECUTABLE
    /// lookup (C3 contract).
    ///
    /// Uses the pre-built `HashMap` index for O(1) amortized lookups, then
    /// yields the row only if it carries an executable binding in this
    /// build ([`Capability::runnable`]). A name admitted without a binding
    /// (`wasm` off, or no engine injected) does NOT appear here — it survives
    /// in [`reserved_names`](Self::reserved_names) and the metadata surface,
    /// and workflow dispatch resolves it to `WorkerUnavailable` before any
    /// effect via [`is_reserved_only`](Self::is_reserved_only).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&dyn Capability> {
        self.lookup(name).filter(|cap| cap.runnable())
    }

    /// Look up an ADMITTED row regardless of whether this build binds an
    /// executor for it.
    ///
    /// [`get`](Self::get) is the executable view (C3 contract). Dispatch needs
    /// the admitted view: a row admitted without a binding must still be found
    /// so the protocol answers `WorkerUnavailable` instead of falling through
    /// to the unknown-id `not_supported` refusal.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<&dyn Capability> {
        let idx = self.index.as_ref()?;
        let pos = idx.get(name)?;
        Some(self.capabilities[*pos].as_ref())
    }

    /// Iterate over the EXECUTABLE capabilities (C3 contract) — rows whose
    /// binding is unavailable in this build are not yielded; the full
    /// canonical + admitted-user name projection is
    /// [`reserved_names`](Self::reserved_names).
    pub fn iter(&self) -> impl Iterator<Item = &dyn Capability> {
        self.capabilities
            .iter()
            .map(std::convert::AsRef::as_ref)
            .filter(|cap| cap.runnable())
    }

    /// Whether `name` exists ONLY as a reservation in this build: admitted
    /// and describable, but with no executable binding — `get` answers
    /// `None` for it (C3 contract).
    ///
    /// This is the dispatch protocol's discriminator: workflow dispatch
    /// resolves `get() == None` through this predicate — `true` means the
    /// name is KNOWN and the invocation must return the existing
    /// [`CapabilityError::WorkerUnavailable`] BEFORE any effect; `false`
    /// means the name is unknown and the caller keeps its existing not-found
    /// refusal. A name is known when it is declared in THIS generation's
    /// rows OR in the preset catalog declaration — never derived from
    /// compiled bindings alone.
    #[must_use]
    pub fn is_reserved_only(&self, name: &str) -> bool {
        self.get(name).is_none()
            && (self
                .index
                .as_ref()
                .is_some_and(|idx| idx.contains_key(name))
                || nexus_preset::capability_catalog::builtin_input_schema(name).is_some())
    }

    /// The FULL canonical + admitted-user name projection of THIS generation
    /// (C3 contract): canonical names come from THE DECLARATION
    /// ([`nexus_preset::capability_catalog::builtin_names`]) — a builtin is
    /// reserved and describable even when no handler object is constructed
    /// for it — and admitted user names come from this generation's rows.
    /// The two sets are disjoint by admission gate 1 (builtin wins). The
    /// hot-reload ACCUMULATION across generations lives on
    /// [`CapabilityRegistryHolder::reserved_names`].
    pub fn reserved_names(&self) -> impl Iterator<Item = &'static str> {
        // Row names are `&'static str` (builtin literals + interned user
        // strings): snapshotted into an owned Vec, so the iterator captures
        // no borrow of the registry.
        let user_names: Vec<&'static str> = self
            .capabilities
            .iter()
            .filter(|cap| cap.origin() == CapabilityOrigin::User)
            .map(|cap| cap.name())
            .collect();
        nexus_preset::capability_catalog::builtin_names().chain(user_names)
    }

    /// Return the number of registered rows — the full carrier set,
    /// INCLUDING reserved-only rows (compute-capable names whose binding is
    /// unavailable in this build). This is the bookkeeping count, not the
    /// executable count; [`iter`](Self::iter) yields the executable subset.
    #[must_use]
    pub fn len(&self) -> usize {
        self.capabilities.len()
    }

    /// Return whether the registry is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.capabilities.is_empty()
    }
}

impl nexus_preset::capability_catalog::CapabilityCatalog for CapabilityRegistry {
    /// Known metadata WITHOUT constructing executors (C3 contract): the
    /// schema resolves for any declared row — including reserved-only
    /// compute-capable names — AND for canonical builtin names present only
    /// in the declaration with no handler object constructed (QC2-02): the
    /// declaration's own schema answers, because this reads the descriptor
    /// surface, not the executable lookup.
    fn input_schema(&self, name: &str) -> Option<&str> {
        if let Some(pos) = self.index.as_ref().and_then(|idx| idx.get(name)) {
            return Some(self.capabilities[*pos].input_schema());
        }
        nexus_preset::capability_catalog::builtin_input_schema(name)
    }
}

// CapabilityRegistryHolder — hot-reload swap seam (V1.176 P1, AR-92)

/// Shared holder for the live capability registry (AR-92).
///
/// A hot reload rebuilds a **fresh** [`CapabilityRegistry`] on the same
/// scan/admission path as boot and atomically swaps it into this holder —
/// never an in-place mutation of a live registry (races `iter()`/`get()`
/// borrowers) and never a second registry lane (single-spine invariant,
/// AR-92 #1/#8).
///
/// Lock/re-entrancy contract (AR-92 #7): readers clone the inner `Arc`
/// under the read lock and release immediately — no reader holds the lock
/// across an `.await`, and wasm execution never runs under the holder lock.
/// An in-flight dispatch that cloned the pre-swap `Arc` finishes against
/// last-good (no abort, no half-call — PL-9). The write lock is held only
/// for the pointer write; swaps are serialized by construction (one watcher
/// task, one tick at a time).
///
/// Boot creates exactly **one** holder and shares it with `WorkspaceState`,
/// the engine, and the watcher (AR-92 #2/#6).
///
/// The holder also owns the **live reservation** (`reserved_names`, C3): the
/// union of every canonical name ever swapped in. A compute-capable name
/// stays reserved even while its binding is unavailable (`wasm` off — the
/// row still answers, invoking refuses `WorkerUnavailable`) and even after a
/// later generation drops the row (deleted capability dir), so metadata never
/// shrinks with executable entries.
#[derive(Clone, Default)]
pub struct CapabilityRegistryHolder {
    inner: std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<CapabilityRegistry>>>>,
    /// Every canonical name ever swapped into this holder — builtin names
    /// from boot plus every user name any hot swap admitted. Union-only;
    /// names are `&'static str` (builtin literals + interned user strings),
    /// so the set adds no per-swap allocation beyond the entry itself.
    reserved: std::sync::Arc<std::sync::RwLock<std::collections::HashSet<&'static str>>>,
}

impl CapabilityRegistryHolder {
    /// Create an empty holder. The boot registry is swapped in before any
    /// reader, the engine, or a graph build touches it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clone the current registry under the read lock, if one has been
    /// swapped in.
    #[must_use]
    pub fn get(&self) -> Option<std::sync::Arc<CapabilityRegistry>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner) // poison-recovery (crate policy)
            .clone()
    }

    /// Every canonical name ever swapped into this holder — the FULL
    /// projection (C3 contract): builtin names from boot plus every user
    /// name any hot swap admitted, INCLUDING compute-capable names whose
    /// binding is unavailable (`wasm` off; invoking refuses
    /// `WorkerUnavailable`) and rows a later generation dropped (deleted
    /// dir). The set only **grows**. Reservation consumers (the peer-tool id
    /// check) MUST read this projection instead of the executable
    /// [`CapabilityRegistry::iter`], so a hot swap can never un-reserve a
    /// canonical name.
    pub fn reserved_names(&self) -> impl Iterator<Item = &'static str> {
        // Names are `&'static str`, so the snapshot needs no lock lifetime:
        // collected under a short read guard, then streamed without holding
        // the lock (an admission closure can run under the write lock while
        // a caller still iterates an older projection). The collect is
        // deliberate — the read guard cannot be returned with the iterator.
        #[allow(clippy::needless_collect)]
        let names: Vec<&'static str> = self
            .reserved
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner) // poison-recovery (crate policy)
            .iter()
            .copied()
            .collect();
        names.into_iter()
    }

    /// Run `f` with the live reservation held EXCLUSIVELY (C3 fix round 2:
    /// the peer admission check-and-register seam).
    ///
    /// `f` sees the reservation as it is at call time and the holder
    /// guarantees it cannot change until `f` returns: a concurrent
    /// [`swap`](Self::swap)'s reserve half takes the same write lock, so it
    /// serializes with the decision — a swap completed before `f` is fully
    /// visible inside it, a swap arriving during `f` waits until the decision
    /// has landed. This is what makes "reserved at decision time" TRUE
    /// rather than "reserved at some earlier snapshot": a decision that
    /// derives its set and registers under this closure can never admit an
    /// id the reservation already holds.
    ///
    /// Lock order: `reserved` (write) is the OUTERMOST lock on every path
    /// that takes it — `swap` goes `reserved` → registry-`inner`, the
    /// admission closure goes `reserved` → peer-table inner — and no taker
    /// of either inner lock ever wants `reserved` again, so the order cannot
    /// invert. Hold `f` short and lock-only: it runs between a swap's
    /// reserve and publish halves.
    pub fn with_live_reservation<F, T>(&self, f: F) -> T
    where
        F: FnOnce(&std::collections::HashSet<&'static str>) -> T,
    {
        let guard = self
            .reserved
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner); // poison-recovery (crate policy)
        f(&guard)
    }

    /// Reserve the canonical names of `registry` — the FIRST half of
    /// [`swap`](Self::swap), strictly before publication.
    ///
    /// The names come from the FULL declaration projection
    /// ([`CapabilityRegistry::reserved_names`]), never from the
    /// runnable-only `iter`: a row admitted without a binding in this build
    /// must still join the reservation, or a peer could claim its name (C3
    /// contract: reservations derive from declarations, not from compiled
    /// bindings).
    ///
    /// Reserving first is what closes the admission window: a concurrent
    /// reservation consumer (`live_reserved_tool_ids`) can only ever observe
    /// a SUPERSET of the live rows' names. Over-reserving a not-yet-published
    /// generation is harmless (the same swap publishes it immediately after;
    /// the set is union-only, so no rollback exists or is needed), while the
    /// reverse order would publish rows whose names are still unreserved and
    /// let a peer tool claim one in the gap — an admission a later extension
    /// cannot undo.
    pub(crate) fn reserve_generation(&self, registry: &CapabilityRegistry) {
        let incoming = registry.reserved_names();
        self.reserved
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) // poison-recovery (crate policy)
            .extend(incoming);
    }

    /// Publish `registry` as the live generation — the SECOND half of
    /// [`swap`](Self::swap). Write lock held only for the pointer write
    /// (AR-92 #7); the previous generation is dropped AFTER the lock is
    /// released so a last-reference drop never stalls readers (M-1).
    ///
    /// Publication-path invariant (debug builds): every canonical name the
    /// incoming generation serves is ALREADY reserved. If the reserve half
    /// ever moves after this point again, every swap trips this in tests.
    pub(crate) fn publish_generation(&self, registry: std::sync::Arc<CapabilityRegistry>) {
        debug_assert!(
            {
                let incoming: Vec<&'static str> = registry.reserved_names().collect();
                incoming
                    .iter()
                    .all(|name| self.reserved_names().any(|reserved| reserved == *name))
            },
            "reserved before publication: a generation must never go live with \
             unreserved canonical names"
        );
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = (*guard).replace(registry);
        drop(guard);
        drop(previous);
    }

    /// Atomically swap in a freshly rebuilt registry: its canonical names are
    /// reserved BEFORE the generation is published (the two half-steps, in
    /// that order). A reservation read racing this swap therefore observes
    /// either (previous rows, reservation without the new names) or (new
    /// rows, reservation with them) — never published rows under a
    /// reservation that lacks their names. A hot-admitted user name joins the
    /// live reservation on the same swap that publishes its row, and a
    /// compute-capable name stays reserved even when a later generation
    /// drops the row. Lock order is one-way (`reserved` → `inner`); readers
    /// take a single lock each, so no inversion is possible.
    pub fn swap(&self, registry: std::sync::Arc<CapabilityRegistry>) {
        self.reserve_generation(&registry);
        self.publish_generation(registry);
    }

    /// Create a holder pre-populated with `registry` — boot convenience:
    /// the boot registry is swapped in before readers, the engine, and the
    /// watcher exist, and every later generation arrives via [`swap`](Self::swap).
    #[must_use]
    pub fn with_registry(registry: std::sync::Arc<CapabilityRegistry>) -> Self {
        let holder = Self::new();
        holder.swap(registry);
        holder
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::write_capability_dir;
    #[cfg(feature = "wasm")]
    use crate::CapabilityError;
    use crate::CapabilityOrigin;

    #[test]
    fn registry_has_32_builtins() {
        // V1.186 removed the obsolete `acp.session_load` placeholder from the
        // prior 34; v231 removed `nexus.reference.refresh` (33→32).
        let reg = CapabilityRegistry::with_builtins();
        assert_eq!(reg.len(), 32);
    }

    #[test]
    fn registry_lookup_each_builtin() {
        let reg = CapabilityRegistry::with_builtins();
        for name in [
            "sync.pull",
            "sync.push",
            "outbox.flush",
            "outbox.compact",
            "workspace.open",
            "workspace.commit",
            "registry.refresh",
            "creator.read_memory",
            "creator.write_memory",
            "creator.inject_prompt",
            "creator.write_brief",
            "judge.rule",
            "acp.prompt",
            "judge.llm",
            "context.summarize",
            "kb.extract_work",
            "nexus.llm.extract",
            "soul.experience.aggregate",
            "novel.project_scaffold",
            "novel.chapter_transition",
            "essay.project_scaffold",
            "essay.draft_status.finalize",
            "game_bible.project_scaffold",
            "script.project_scaffold",
            "game_bible.section_status.update",
            "script.section_status.update",
            // V1.60 P0: DF-46 orchestration capabilities (full nexus.* names).
            "nexus.world.state.query",
            "nexus.world.delta.propose",
            "nexus.world.delta.apply",
            "nexus.timeline.event.append",
            "nexus.fork.create",
        ] {
            assert!(
                reg.get(name).is_some(),
                "expected builtin '{name}' to be registered"
            );
        }
        // `narrative.compute` in the plain builtin registry carries NO engine
        // binding (real compute attaches the daemon-wide singleton): the
        // executable lookup misses it (C3 contract), the name stays reserved.
        assert!(reg.get("narrative.compute").is_none());
        assert!(reg.is_reserved_only("narrative.compute"));
        assert!(reg.reserved_names().any(|n| n == "narrative.compute"));
    }

    #[test]
    fn registry_lookup_missing_returns_none() {
        let reg = CapabilityRegistry::with_builtins();
        assert!(reg.get("nonexistent").is_none());
    }

    #[test]
    fn builtin_capability_origin_defaults_to_builtin() {
        // AR-40: the default `origin()` is `Builtin` — zero edits to the ~34
        // builtin impls; a builtin capability must report `Builtin`.
        let reg = CapabilityRegistry::with_builtins();
        let cap = reg
            .get("sync.pull")
            .expect("sync.pull builtin must be registered");
        assert!(matches!(cap.origin(), CapabilityOrigin::Builtin));
    }

    #[tokio::test]
    async fn registry_iter_returns_all() {
        let reg = CapabilityRegistry::with_builtins();
        let names: Vec<&str> = reg.iter().map(super::Capability::name).collect();
        // Runnable-only iteration (C3 contract): 31 builtins execute from the
        // plain registry; `narrative.compute` carries no engine binding here
        // and is not yielded (V1.186 removed `acp.session_load`; v231 removed
        // `nexus.reference.refresh`; 33→32 carried rows, 31 executable).
        assert_eq!(names.len(), 31);
        assert!(names.contains(&"sync.pull"));
        assert!(names.contains(&"judge.rule"));
        assert!(names.contains(&"acp.prompt"));
        assert!(names.contains(&"judge.llm"));
        assert!(names.contains(&"context.summarize"));
        assert!(names.contains(&"kb.extract_work"));
        assert!(names.contains(&"nexus.llm.extract"));
        assert!(names.contains(&"soul.experience.aggregate"));
        assert!(names.contains(&"novel.project_scaffold"));
        assert!(names.contains(&"novel.chapter_transition"));
        // V1.60 P0 DF-46 orchestration capabilities.
        assert!(names.contains(&"nexus.world.state.query"));
        assert!(names.contains(&"nexus.fork.create"));
        // V1.63 P2 essay.draft_status.finalize.
        assert!(names.contains(&"essay.draft_status.finalize"));
        // V1.67 P2 script.section_status.update.
        assert!(names.contains(&"script.section_status.update"));
        // And the compute-capable name is not in the executable projection —
        // it lives in the reservation instead.
        assert!(!names.contains(&"narrative.compute"));
        assert!(reg.reserved_names().any(|n| n == "narrative.compute"));
    }

    /// QC2-02 property, proved on the DECLARATION (C3 contract): a canonical
    /// builtin stays describable and reserved even when NO handler object is
    /// constructed for it.
    ///
    /// `CapabilityRegistry::empty()` is the honest staging — it carries no
    /// rows at all (no fake builtin is shipped), yet the preset declaration
    /// reserves and describes every canonical name: reservation, collision
    /// ownership and metadata derive from
    /// [`nexus_preset::capability_catalog::builtin_names`], never from
    /// constructed handler objects.
    #[test]
    fn declaration_preserves_a_builtin_without_a_handler_object() {
        use nexus_preset::capability_catalog::CapabilityCatalog;
        use std::collections::HashSet;

        let reg = CapabilityRegistry::empty();
        assert!(
            reg.iter().next().is_none() && reg.capabilities.is_empty(),
            "no handler object is constructed for any builtin"
        );

        // Describable purely by the declaration.
        assert_eq!(
            CapabilityCatalog::input_schema(&reg, "narrative.compute"),
            Some(nexus_preset::capability_catalog::NARRATIVE_COMPUTE_INPUT_SCHEMA),
            "a declared builtin with no handler resolves its schema"
        );

        // Reserved purely by the declaration — the dispatch discriminator
        // treats it as known (WorkerUnavailable before any effect).
        assert!(reg.get("narrative.compute").is_none());
        assert!(reg.is_reserved_only("narrative.compute"));

        // The generation projection holds every declared name, and the
        // collision set a scan receives IS that projection.
        let generation: HashSet<&str> = reg.reserved_names().collect();
        for declared in nexus_preset::capability_catalog::builtin_names() {
            assert!(
                generation.contains(&declared),
                "declared '{declared}' is reserved with no handler object"
            );
        }

        // And the holder's accumulated projection inherits it through the
        // boot swap.
        let holder = CapabilityRegistryHolder::with_registry(std::sync::Arc::new(
            CapabilityRegistry::empty(),
        ));
        assert!(
            holder.reserved_names().any(|n| n == "narrative.compute"),
            "the holder reserves the declared name with no handler object"
        );
    }

    /// Anti-drift anchor for the declaration roster: every builtin row the
    /// registry constructs must name a DECLARATION entry. A builtin added to
    /// the registry without a declaration entry (or vice versa, caught by
    /// the preset crate's own roster/schema lockstep test) turns this red —
    /// the two surfaces cannot drift apart silently.
    #[test]
    fn every_constructed_builtin_names_a_declaration_entry() {
        use std::collections::HashSet;
        let declared: HashSet<&str> = nexus_preset::capability_catalog::builtin_names().collect();
        let reg = CapabilityRegistry::with_builtins();
        for cap in reg.iter() {
            assert!(
                declared.contains(cap.name()),
                "builtin '{}' is constructed but not declared in capability_catalog",
                cap.name()
            );
        }
        // The carried-row count equals the declaration: nothing declared is
        // missing from the boot registry either.
        assert_eq!(reg.len(), declared.len());
    }

    /// The runtime-deps registry is the supported executable path for the
    /// essay finalizer: an invocation resolved from it must reach the injected
    /// Work executor instead of refusing with `WorkerUnavailable`.
    #[tokio::test]
    async fn runtime_deps_registry_runs_the_essay_finalizer_through_its_executor() {
        use crate::builtins::work_commit::test_support::RecordingExecutor;

        let tmp = tempfile::tempdir().unwrap();
        let workspace_root = tmp.path().to_path_buf();
        let drafts = workspace_root
            .join("Works")
            .join("registry-essay")
            .join("Drafts");
        std::fs::create_dir_all(&drafts).unwrap();
        std::fs::write(drafts.join("draft.md"), "---\nstatus: draft\n---\nbody").unwrap();

        let executor = RecordingExecutor::at(workspace_root);
        let deps = CapabilityRuntimeDeps {
            pool: None,
            prompt_executor: None,
            session_cancels: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            daemon_tool_dispatch: None,
            cdn_config: None,
            workspace_executor: Some(executor.clone()),
        };
        let registry = CapabilityRegistry::with_runtime_deps(&deps);
        let cap = registry
            .get("essay.draft_status.finalize")
            .expect("the executable registry exposes the essay finalizer");

        cap.run(serde_json::json!({ "work_ref": "registry-essay" }))
            .await
            .expect("finalize runs through the registry-wired executor");
        assert_eq!(
            executor.commits().len(),
            1,
            "the registry's executor received the draft commit"
        );
    }

    // ── User capability constructors (T2 / AR-36) ───────────────────────
    // The trio fixture is the shared `test_support::write_capability_dir`
    // (qc1 S-1): one writer for the in-crate test modules.

    #[tokio::test]
    async fn with_runtime_deps_and_user_caps_appends_after_builtins() {
        let tmp = tempfile::tempdir().unwrap();
        write_capability_dir(tmp.path(), "demo.pull");
        let deps = CapabilityRuntimeDeps {
            pool: None,
            prompt_executor: None,
            session_cancels: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            daemon_tool_dispatch: None,
            cdn_config: None,
            workspace_executor: None,
        };
        let reg = CapabilityRegistry::with_runtime_deps(&deps);
        let base_len = reg.len();
        let base_names: Vec<&str> = reg.iter().map(Capability::name).collect();
        let (reg, outcome) = CapabilityRegistry::with_runtime_deps_and_user_caps(&deps, tmp.path());
        assert!(
            outcome.skipped.is_empty(),
            "no skips: {:?}",
            outcome.skipped
        );
        assert_eq!(reg.len(), base_len + 1, "base builtins + 1 user capability");
        // Builtins first, then the appended user capability (AR-36 order).
        // The runnable projection is UNCHANGED (C3 contract): the user
        // capability admits without a binding in this build, so it is a
        // reserved-only row — carried, reserved, describable, not executable.
        let names: Vec<&str> = reg.iter().map(Capability::name).collect();
        assert_eq!(
            names, base_names,
            "the executable projection is the builtin set; the unbound user row is not yielded"
        );
        // Carried and reserved: the eager index holds it (declaration set),
        // the reservation holds it, and the lookup misses it.
        assert!(reg.get("demo.pull").is_none());
        assert!(reg.is_reserved_only("demo.pull"));
        assert!(reg.reserved_names().any(|n| n == "demo.pull"));
        // Known metadata resolves without constructing an executor.
        assert_eq!(
            nexus_preset::capability_catalog::CapabilityCatalog::input_schema(&reg, "demo.pull"),
            Some(r#"{"type":"object"}"#),
        );
        // Registered through the index (not just iterated).
        assert!(reg.get("demo.pull").is_none());
        let reserved_row = reg
            .capabilities
            .iter()
            .map(std::convert::AsRef::as_ref)
            .find(|cap| cap.name() == "demo.pull")
            .expect("user cap carried");
        let err = reserved_row.run(serde_json::json!({})).await.unwrap_err();
        assert!(
            matches!(err, CapabilityError::WorkerUnavailable),
            "dispatch of the reserved-only name refuses WorkerUnavailable: {err:?}"
        );
    }

    #[test]
    fn user_cap_colliding_with_builtin_is_skipped_builtin_wins() {
        // P1 T4 (AR-43 gate 1): a user capability named like a builtin
        // (here `sync.pull`) is skipped inside the scan with a named
        // `NameCollision` reason — the builtin keeps serving `get()` and the
        // catalog lists exactly one row (builtin wins, AR-36/AR-43).
        let tmp = tempfile::tempdir().unwrap();
        write_capability_dir(tmp.path(), "sync.pull");
        let deps = CapabilityRuntimeDeps {
            pool: None,
            prompt_executor: None,
            session_cancels: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            daemon_tool_dispatch: None,
            cdn_config: None,
            workspace_executor: None,
        };
        let (reg, outcome) = CapabilityRegistry::with_runtime_deps_and_user_caps(&deps, tmp.path());
        assert_eq!(outcome.admitted.len(), 0, "colliding user cap not admitted");
        assert_eq!(outcome.skipped.len(), 1, "one skip with named reason");
        assert_eq!(outcome.skipped[0].name, "sync.pull");
        assert!(
            outcome.skipped[0].reason.contains("NameCollision")
                || outcome.skipped[0]
                    .reason
                    .contains("collides with a builtin"),
            "named NameCollision reason, got: {:?}",
            outcome.skipped[0].reason
        );
        // Builtin still serves `get()` through the eager index.
        let cap = reg.get("sync.pull").expect("builtin still indexed");
        assert_eq!(cap.input_schema(), builtins::SyncPull.input_schema());
        // Catalog has exactly one row for the name.
        let rows = reg.iter().filter(|c| c.name() == "sync.pull").count();
        assert_eq!(rows, 1, "no duplicate catalog row");
    }

    #[cfg(feature = "wasm")]
    #[tokio::test]
    async fn with_runtime_deps_and_wasm_and_user_caps_indexes_and_executor_wired() {
        let tmp = tempfile::tempdir().unwrap();
        write_capability_dir(tmp.path(), "demo.pull");
        let deps = CapabilityRuntimeDeps {
            pool: None,
            prompt_executor: None,
            session_cancels: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            daemon_tool_dispatch: None,
            cdn_config: None,
            workspace_executor: None,
        };
        let engine = std::sync::Arc::new(nexus_wasm_host::WasmEngine::new().unwrap());
        let cache = std::sync::Arc::new(nexus_wasm_host::ModuleCache::new());
        let (reg, outcome) = CapabilityRegistry::with_runtime_deps_and_wasm_and_user_caps(
            &deps,
            engine,
            cache,
            tmp.path(),
        );
        assert!(
            outcome.skipped.is_empty(),
            "no skips: {:?}",
            outcome.skipped
        );
        let cap = reg.get("demo.pull").expect("user cap indexed");
        // PL-10: the admitted-with-engine path no longer returns the P0
        // stub's WorkerUnavailable — the real executor (AR-37) runs. The
        // fixture's module pair is hash-consistent (admitted) but its wasm
        // bytes are not valid wasm, so the first `run()` fails fail-closed
        // at module load as PermanentExternal (AR-37 table: InvalidModule →
        // PermanentExternal).
        let err = cap.run(serde_json::json!({})).await.unwrap_err();
        assert!(
            matches!(err, CapabilityError::PermanentExternal(_)),
            "expected PermanentExternal from the real executor, got {err:?}"
        );
        assert!(
            err.to_string().contains("module fault"),
            "named module message, got: {err}"
        );
    }
}

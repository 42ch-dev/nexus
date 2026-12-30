//! Core Host authority (P4-T2): a single session owner over the embedded
//! [`HostManager`], admitting Actor effects against stored ownership and
//! holding the P2 activity lease through terminal capture.
//!
//! `CoreService::open_host` composes the authority once per open;
//! `CoreService::attach_host` adopts an already-started manager instead of
//! starting a second Host, and both share the one established-owner slot. The
//! transport layers (napi addon, daemon HTTP handlers, TS service) route
//! session create/execute/query/close through [`HostHandle`] instead of
//! speaking to the `HostManager` or the provider port directly. Valid
//! Actor/viewpoint creates and `set_model`/`set_mode` operations route into
//! the real Host authority here — there is no `not_migrated` fallback.

pub mod agents_hub;
pub mod discovery;
pub mod provider_port;
pub mod types;
pub mod wire;

pub use provider_port::HostProviderPort;

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use async_trait::async_trait;
use futures_util::StreamExt;
use nexus_contracts::generated::core::provider_event_batch::NexusProviderHostEvent;
use nexus_contracts::generated::core::ProviderHostEvent;
use nexus_contracts::{
    CoreError as WireCoreError, CoreErrorCode, ProviderEventBatchGap, ProviderEventBatchGapReason,
};
use nexus_provider_ports::ProviderResult;
use tokio::sync::Mutex as AsyncMutex;

use crate::host::agents_hub::HubRuntime;
use crate::host::discovery::{
    discover_provider_catalog, load_config_from_path, validate_agent_host_config_providers,
    validate_workspace_path, ProviderCatalog,
};
use crate::host::types::{
    AgentHostConfig, CreateSessionRequest as HostCreateRequest, HostContentBlock, HostError,
    HostEvent, HostEventStream, HostHealth, HostOperation, HostOperationId, HostResult,
    HostSession as RegistryHostSession, HostSessionId, HostStartConfig, LaunchStrategy,
    ProbeRequest, ProtocolKind, ProviderHealth, ProviderId, SessionOwner, SessionState,
};
use nexus_contracts::core_host_query::{CoreHostQuery, CoreHostQueryFormat, CoreHostQueryQuery};
use nexus_contracts::core_host_query_response::{
    CoreHostQueryResponse, CoreHostQueryResponseCatalog, CoreHostQueryResponseCatalogProvidersItem,
    CoreHostQueryResponseHealth, CoreHostQueryResponseScan, NexusAgentHostOperationResponse,
    NexusAgentHostSessionListResponse, NexusAgentHostSessionResponse, NexusAgentScanEntry,
    NexusAgentScanEntryProtocolKind, NexusPaginationInfo,
};
use nexus_contracts::generated::daemon_api::agent_host::character_operation_result::CharacterOperationResult;
#[cfg(any(test, feature = "test-hooks"))]
use nexus_contracts::generated::daemon_api::agent_host::character_operation_result::{
    CharacterOperationResultFinishReason, CharacterOperationResultRunStatus,
};
use nexus_contracts::generated::daemon_api::agent_host::create_session_request::NexusActorRef;
use nexus_contracts::generated::daemon_api::agent_host::{
    CancelOperationResponse, CreateSessionRequest, ExecuteOperationRequest, OperationResponse,
    SessionResponse, ShutdownSessionResponse,
};
use nexus_contracts::{
    CoreCloseReport, CoreCloseReportState, ProviderEventBatch, ValidatedProviderRecipe,
};
use nexus_local_db::narrative_gateway::SqliteNarrativeGateway;
use nexus_moment_context_assembly::{
    assemble_moment, CharacterViewInput, MomentActorContext, MomentRequest, Stage0Assembly,
    DEFAULT_WORLD_CONTEXT_TOKEN_BUDGET,
};
use nexus_provider_ports::ProviderPort;
use nexus_spoke_adapter::SpokeBackedKbStore;
use uuid::Uuid;

use crate::actor_sessions::{
    actor_session_stale, cancelled_outcome, character_terminal_for, character_terminal_outcome,
    echo_actor_pair, ActorSessionKey, ActorSessionRegistry, CharacterOperationSnapshot,
    CharacterTerminal, KnowledgeReuse,
};
use crate::actors::{
    classify_pair, ActorPairMode, ActorViewpoint, AdmittedActor, CoreActorAdmission,
};
use crate::error::{CoreError, CoreResult};
use crate::principal::Principal;
use crate::service::CoreService;
use crate::soul::CoreCharacterMind;

impl std::fmt::Debug for HostHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostHandle").finish_non_exhaustive()
    }
}

/// Retained host runtime boundary consumed by [`HostHandle`].
///
/// Production is [`HubRuntime`] over `agents-hub`; tests supply deterministic
/// doubles over the same retained DTOs and wire `ProviderHostEvent` stream.
#[async_trait]
pub trait HostRuntime: Send + Sync {
    /// Create a managed session for the requested provider/owner.
    async fn create_session(&self, request: HostCreateRequest) -> HostResult<RegistryHostSession>;

    /// Execute one normalized host operation on a session.
    async fn exec(
        &self,
        session_id: HostSessionId,
        op: HostOperation,
    ) -> HostResult<HostEventStream>;

    /// Cancel an in-flight operation by id.
    async fn cancel(&self, op_id: HostOperationId) -> HostResult<()>;

    /// Host health snapshot.
    async fn health(&self) -> HostResult<HostHealth>;

    /// Shut down the host and all managed sessions.
    async fn shutdown(&self) -> HostResult<()>;

    /// Shut down one managed session by id.
    async fn shutdown_session(&self, session_id: HostSessionId) -> HostResult<()>;

    /// List active managed sessions.
    async fn list_sessions(&self) -> HostResult<Vec<RegistryHostSession>>;

    /// Provider catalog snapshot.
    async fn provider_catalog(&self) -> HostResult<ProviderCatalog>;

    /// Run a bounded readiness probe for `provider_id` and record its result in
    /// the provider catalog.
    async fn probe_provider(
        &self,
        provider_id: ProviderId,
        request: ProbeRequest,
    ) -> HostResult<ProviderHealth>;

    /// Subscribe to retained wire host events.
    fn subscribe_events(
        &self,
        session_id: HostSessionId,
    ) -> tokio::sync::broadcast::Receiver<ProviderHostEvent>;

    /// Retained product config snapshot.
    fn agent_config(&self) -> AgentHostConfig;
}

#[allow(clippy::needless_pass_by_value)] // callers move the owned payload in
fn host_err(err: HostError) -> CoreError {
    CoreError::Internal {
        category: format!("agent_host: {err}"),
    }
}

#[allow(clippy::needless_pass_by_value)] // callers move the owned payload in
fn config_err(err: HostError) -> CoreError {
    CoreError::Internal {
        category: format!("agent_host_config: {err}"),
    }
}

/// Lifecycle identity and admission barrier of ONE open Host authority.
///
/// Cloning a [`HostHandle`] shares this state; every open/attach mints a fresh
/// one. That identity — not the shared slot boolean — is what makes a closed
/// handle dead: after `close` it can neither act on nor observe a later
/// authority that took the established-owner slot.
///
/// The same identity carries the close/admission barrier: closing and
/// admitting are decided under one lock, and the admission count is what
/// `close` reads to prove that every operation it admitted is accounted for —
/// either failed before creating a drain or transferred that drain to the
/// registry. A drain handle alone is not that proof: an operation reaches
/// registration only after asynchronous admission and Host execution, so a
/// `close` that trusted the registered handles would release the established
/// slot while admitted work was still in flight.
struct AuthorityState {
    gate: Mutex<AuthorityGate>,
    /// The retained report of the last close attempt: a confirmed cleanup
    /// makes a repeated close idempotent, an unsettled one is re-attempted.
    close_report: Mutex<Option<CoreCloseReport>>,
    /// The admission barrier's settlement signal: every retirement wakes EVERY
    /// joiner, so a quiesce that latched behind an admitted operation can wait
    /// for the drain that operation is about to transfer instead of reading a
    /// zero drain count as quiescence — and two concurrent quiesces on clones
    /// of this authority both observe the same retirement.
    admissions_settled: tokio::sync::Notify,
    /// One-shot release of the service-wide established-owner slot for THIS
    /// authority. Shared by every clone, so two concurrent confirmed closes
    /// free the slot exactly once and the retired authority can never clear a
    /// successor's claim.
    slot_released: Mutex<bool>,
    /// Test-only: how many times this authority freed the established-owner
    /// slot. The exactly-once property is otherwise unobservable from outside
    /// (a second release writes the same `false` again), so the concurrent-close
    /// regression counts it. Absent from a production build.
    #[cfg(any(test, feature = "test-hooks"))]
    slot_release_count: std::sync::atomic::AtomicUsize,
}

/// The authority's close/admission gate.
struct AuthorityGate {
    /// Latched by the first [`HostHandle::close`]: this authority is closing
    /// and stays closed, so every later call on the handle is `closing`
    /// instead of reaching a shared slot, registry or Host.
    closing: bool,
    /// Latched by [`HostHandle::quiesce_actor_sessions`]: no further operation
    /// may be admitted against this authority. A frozen authority still serves
    /// reads — the quiesce is the Actor-side stop of the ordered close, not a
    /// retired handle — while `closing` retires the handle as well.
    admission_frozen: bool,
    /// Operations admitted against this authority and not yet retired: neither
    /// failed before creating a drain nor finished transferring one to the
    /// registry. Frozen by the closing latch (nothing can be admitted after
    /// it), then only decreasing, so the value `close` reads under the latch
    /// bounds every operation it must account for.
    in_flight: usize,
}

/// One admitted operation's slot in the authority barrier.
///
/// Retiring the admission is what lets a close confirm; the operation must
/// have transferred its drain to the registry (or failed before creating one)
/// by then, so the guard is held across the whole operation and dropped last.
struct AuthorityAdmission<'a> {
    state: &'a AuthorityState,
}

impl Drop for AuthorityAdmission<'_> {
    fn drop(&mut self) {
        self.state.retire_admission();
    }
}

impl AuthorityState {
    const fn new() -> Self {
        Self {
            gate: Mutex::new(AuthorityGate {
                closing: false,
                admission_frozen: false,
                in_flight: 0,
            }),
            close_report: Mutex::new(None),
            admissions_settled: tokio::sync::Notify::const_new(),
            slot_released: Mutex::new(false),
            #[cfg(any(test, feature = "test-hooks"))]
            slot_release_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn gate(&self) -> std::sync::MutexGuard<'_, AuthorityGate> {
        self.gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.gate().closing
    }

    /// Admit one operation: refused once this authority is closing or has
    /// frozen operation admission, otherwise counted until the returned guard
    /// is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Closing`] when this authority has begun closing or
    /// has frozen admission.
    fn admit(&self) -> CoreResult<AuthorityAdmission<'_>> {
        let mut gate = self.gate();
        if gate.closing || gate.admission_frozen {
            return Err(CoreError::Closing);
        }
        gate.in_flight += 1;
        drop(gate);
        Ok(AuthorityAdmission { state: self })
    }

    /// Freeze operation admission without retiring the handle: the Actor-side
    /// stop the quiesce latches before it joins. Reads keep working, and the
    /// closing latch still retires the handle as a whole.
    fn freeze_admissions(&self) {
        self.gate().admission_frozen = true;
    }

    /// Latch the closing identity and report how many operations were admitted
    /// and not yet retired at that instant — the admission accounting `close`
    /// must settle before it may confirm a cleanup.
    fn latch_closing(&self) -> usize {
        let mut gate = self.gate();
        gate.closing = true;
        gate.in_flight
    }

    fn retire_admission(&self) {
        let mut gate = self.gate();
        gate.in_flight -= 1;
        drop(gate);
        // Wake EVERY joiner: the admission join is entered by every concurrent
        // quiesce on this authority, and the last retirement is the only wakeup
        // they will ever see. A `notify_one` handoff would let one joiner
        // recheck zero while a second stayed suspended forever.
        self.admissions_settled.notify_waiters();
    }

    /// Wait until every operation admitted before the admission latch (the
    /// closing latch, or the quiesce's freeze) has retired.
    ///
    /// This is the authority-wide half of the ordered close: an operation
    /// admitted before the latch registers its drain only after its asynchronous
    /// admission and Host execution, so a quiesce that trusted the registered
    /// drains alone could read a zero count and confirm while that operation was
    /// still about to own a drain. Cancellation-safe — the latch keeps admission
    /// frozen, so a caller that runs out of its outer deadline loses nothing and
    /// a retry joins the same admissions.
    ///
    /// Cancellation-safe AND multi-waiter: the join is entered by EVERY
    /// concurrent quiesce on this authority, so the waiter registers with the
    /// notification BEFORE it reads the count (`Notified::enable`, the same
    /// register-first handoff [`Self::close`]'s waiters use) and the retirement
    /// wakes all of them. `notify_one`'s single stored permit would leave a
    /// second joiner suspended on a retirement that already happened.
    async fn join_admissions(&self) {
        loop {
            let settled = self.admissions_settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            if self.gate().in_flight == 0 {
                return;
            }
            settled.await;
        }
    }

    /// Claim the ONE release of the service-wide established-owner slot this
    /// authority is entitled to. Returns `false` when a concurrent (or
    /// earlier) confirmed close on a clone already claimed it, so the retired
    /// authority cannot clear a successor's claim with a second release.
    fn claim_slot_release(&self) -> bool {
        {
            let mut released = self
                .slot_released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *released {
                return false;
            }
            *released = true;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        self.slot_release_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }

    fn retained_close_report(&self) -> Option<CoreCloseReport> {
        self.close_report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn retain_close_report(&self, report: &CoreCloseReport) {
        *self
            .close_report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report.clone());
    }
}

/// Native PATH candidates for the repair page.
///
/// The configured provider ids are NOT treated as already-supplied here: a
/// saved-but-broken entry (its command removed from disk) must not filter out
/// the working binary that shares its id. The provider id is the scan's
/// `provider_id`, which the repair form saves as the replacement entry.
async fn native_scan_entries(
    config: &AgentHostConfig,
    probe_dirs: &[PathBuf],
) -> HostResult<Vec<NexusAgentScanEntry>> {
    let mut repair_config = config.clone();
    repair_config.providers.clear();
    let env = ::agents_hub::ProbeEnv::current();
    let options = ::agents_hub::DiscoveryOptions::new().with_extra_dirs(probe_dirs.to_vec());
    let native_entries =
        discovery::discover_path_entries(&repair_config, &[], &env, &options).await?;
    Ok(native_entries
        .into_iter()
        .map(|entry| {
            let (launch_command, launch_args) = match &entry.launch {
                LaunchStrategy::Acp { command, args, .. }
                | LaunchStrategy::NativeCli { command, args, .. } => {
                    (command.clone(), args.clone())
                }
            };
            let installed = command_on_path(probe_dirs, &launch_command);
            let description = discovery::harness_entry_hint(&entry.provider_id.0, installed);
            NexusAgentScanEntry {
                name: entry.display_name,
                installed,
                launch_command: Some(launch_command),
                launch_args,
                description,
                icon_url: None,
                registry_agent_id: Some(entry.provider_id.to_string()),
                protocol_kind: Some(wire_scan_protocol(entry.protocol_kind)),
                version: None,
            }
        })
        .collect())
}

/// Map a catalog protocol kind to the scan wire enum.
const fn wire_scan_protocol(kind: ProtocolKind) -> NexusAgentScanEntryProtocolKind {
    match kind {
        ProtocolKind::Acp => NexusAgentScanEntryProtocolKind::Acp,
        ProtocolKind::NativeCli => NexusAgentScanEntryProtocolKind::NativeCli,
    }
}

/// Discoverable ACP Registry agents whose launch binary resolves on this PATH.
///
/// The repair form stores a bare command (no argv), so only binary
/// distributions qualify; a registry that cannot be read yields no rows.
async fn registry_scan_entries(probe_dirs: &[PathBuf]) -> Vec<NexusAgentScanEntry> {
    let env = ::agents_hub::ProbeEnv::current();
    discovery::discover_registry_entries(&env)
        .await
        .into_iter()
        .filter_map(|entry| {
            let LaunchStrategy::Acp { command, args, .. } = &entry.launch else {
                return None;
            };
            if !args.is_empty() || !command_on_path(probe_dirs, command) {
                return None;
            }
            Some(NexusAgentScanEntry {
                name: entry.display_name,
                registry_agent_id: Some(entry.provider_id.to_string()),
                launch_command: Some(command.clone()),
                launch_args: Vec::new(),
                protocol_kind: Some(NexusAgentScanEntryProtocolKind::Acp),
                installed: true,
                version: None,
                description: None,
                icon_url: None,
            })
        })
        .collect()
}

fn command_on_path(probe_dirs: &[PathBuf], command: &str) -> bool {
    let path = Path::new(command);
    if path.is_absolute() || path.components().count() > 1 {
        return is_executable_file(path);
    }
    let extensions = path_extensions();
    probe_dirs.iter().any(|dir| {
        is_executable_file(&dir.join(command))
            || extensions
                .iter()
                .any(|ext| is_executable_file(&dir.join(format!("{command}{ext}"))))
    })
}

#[cfg(not(windows))]
pub(crate) const fn path_extensions() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
pub(crate) fn path_extensions() -> Vec<String> {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_string)
        .collect()
}

/// Resolve a bare or absolute command to a canonical executable.
///
/// Bare commands search `dirs` and then the platform `PATHEXT` suffixes
/// (Windows); relative paths with separators are not resolved here.
pub(crate) fn resolve_executable_in_dirs(
    command: &str,
    dirs: &[PathBuf],
    extensions: &[String],
) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.is_absolute() {
        return canonicalize_executable(path);
    }
    if command.contains('/') || command.contains('\\') {
        return None;
    }
    let suffix_candidates = suffix_candidates(command, extensions);
    for dir in dirs {
        if let Some(resolved) = canonicalize_executable(&dir.join(command)) {
            return Some(resolved);
        }
        for candidate in &suffix_candidates {
            if let Some(resolved) = canonicalize_executable(&dir.join(candidate)) {
                return Some(resolved);
            }
        }
    }
    None
}

/// PATHEXT matching is case-insensitive on Windows; on a case-sensitive
/// filesystem try the as-given, lower-case and upper-case forms of both the
/// command and each suffix (e.g. `tool.cmd` for `tool` + `.CMD`).
fn suffix_candidates(command: &str, extensions: &[String]) -> Vec<String> {
    let bases = [
        command.to_string(),
        command.to_lowercase(),
        command.to_uppercase(),
    ];
    let mut candidates = Vec::new();
    for base in &bases {
        for extension in extensions {
            for suffix in [
                extension.clone(),
                extension.to_lowercase(),
                extension.to_uppercase(),
            ] {
                let name = format!("{base}{suffix}");
                if !candidates.contains(&name) {
                    candidates.push(name);
                }
            }
        }
    }
    candidates
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// One row per (provider id, protocol) across the native roster and registry
/// candidates.
///
/// An ACP registry agent and a detection-only native row that share a provider
/// id are DIFFERENT providers, so the key includes the protocol kind. Rows are
/// ordered curated/recipe first, then installed rows, then detection-only rows,
/// and the first row for a key wins: a curated row always beats a bare
/// duplicate, and an installed registry row keeps its command instead of being
/// shadowed by a not-installed detection row that arrived earlier.
fn merge_scan_entries(
    native: Vec<NexusAgentScanEntry>,
    registry: Vec<NexusAgentScanEntry>,
) -> Vec<NexusAgentScanEntry> {
    let mut curated: Vec<NexusAgentScanEntry> = Vec::new();
    let mut installed: Vec<NexusAgentScanEntry> = Vec::new();
    let mut detection_only: Vec<NexusAgentScanEntry> = Vec::new();
    for entry in native.into_iter().chain(registry) {
        if !entry.launch_args.is_empty() {
            curated.push(entry);
        } else if entry.installed {
            installed.push(entry);
        } else {
            detection_only.push(entry);
        }
    }

    let mut merged: Vec<NexusAgentScanEntry> = Vec::new();
    let mut seen: HashSet<(String, &'static str)> = HashSet::new();
    for entry in curated.into_iter().chain(installed).chain(detection_only) {
        let Some(provider_id) = entry.registry_agent_id.clone() else {
            merged.push(entry);
            continue;
        };
        let key = (provider_id, scan_protocol_key(entry.protocol_kind.as_ref()));
        if seen.insert(key) {
            merged.push(entry);
        }
    }
    merged
}

/// Stable dedupe key for a wire protocol kind (the enum is generated without
/// `Eq`/`Hash`).
const fn scan_protocol_key(kind: Option<&NexusAgentScanEntryProtocolKind>) -> &'static str {
    match kind {
        Some(NexusAgentScanEntryProtocolKind::Acp) => "acp",
        Some(NexusAgentScanEntryProtocolKind::NativeCli) => "native_cli",
        None => "unknown",
    }
}

/// Shared current-runtime slot: a reload replaces the runtime in place so
/// holders (the Host authority and its provider port) observe the swap.
#[derive(Clone)]
pub struct HostRuntimeSlot {
    runtime: Arc<RwLock<Arc<dyn HostRuntime>>>,
    generation: Arc<AtomicU64>,
}

impl HostRuntimeSlot {
    /// Creates a slot holding `runtime`.
    #[must_use]
    pub fn new(runtime: Arc<dyn HostRuntime>) -> Self {
        Self {
            runtime: Arc::new(RwLock::new(runtime)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Returns the runtime currently published in this slot.
    #[must_use]
    pub fn current(&self) -> Arc<dyn HostRuntime> {
        self.runtime
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Monotonic generation of the published runtime, bumped on every
    /// [`Self::replace`] so holders can drop runtime-scoped state.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Replaces the slot's runtime and returns the previous one.
    pub fn replace(&self, runtime: Arc<dyn HostRuntime>) -> Arc<dyn HostRuntime> {
        let mut guard = self
            .runtime
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = std::mem::replace(&mut *guard, runtime);
        self.generation.fetch_add(1, Ordering::AcqRel);
        drop(guard);
        previous
    }
}

/// One open Host authority: the started [`HubRuntime`], its composed
/// provider port, and the process-lifetime Actor session registry. Cloning
/// shares the same authority.
#[derive(Clone)]
pub struct HostHandle {
    core: CoreService,
    host: HostRuntimeSlot,
    port: Arc<dyn ProviderPort>,
    registry: ActorSessionRegistry,
    authority: Arc<AuthorityState>,
    /// Serializes `reload_host` swaps across every clone of this authority so
    /// two overlapping reloads cannot both shut down the same incumbent and
    /// drop a fresh runtime without reclaiming it.
    reload: Arc<AsyncMutex<()>>,
}

impl CoreService {
    /// Open the Host authority against the active nexus home, composing the
    /// given (already selected/admitted) provider port as its effect boundary.
    /// A failed start never publishes the authority.
    ///
    /// # Errors
    /// Returns [`CoreError::Closing`] when the service is closing, and an
    /// `internal` error when the agent-host config cannot be loaded, the
    /// catalog cannot be discovered, or the [`HostManager`] fails to start.
    pub async fn open_host(&self, port: Arc<dyn ProviderPort>) -> CoreResult<HostHandle> {
        self.ensure_open()?;
        self.claim_host_authority()?;
        match self.open_host_inner(port).await {
            Ok(handle) => Ok(handle),
            Err(err) => {
                self.release_host_authority();
                Err(err)
            }
        }
    }

    /// Adopt an **already started** [`HostRuntime`] as this service's Host
    /// authority. The exact supplied runtime and provider port are retained:
    /// attach never loads a config, discovers a catalog, starts a Host or
    /// probes readiness.
    ///
    /// The supplied runtime is the authority's effect boundary once this
    /// returns; the standalone [`Self::open_host`] constructor stays the
    /// library-only entry.
    ///
    /// # Errors
    /// Returns [`CoreError::Closing`] when the service is closing (the
    /// established-owner slot is never claimed on that path) and
    /// [`CoreError::OwnerBusy`] when an authority is already established for
    /// this open — the identical typed rejection [`Self::open_host`] gives.
    pub fn attach_host(
        &self,
        host: Arc<dyn HostRuntime>,
        port: Arc<dyn ProviderPort>,
    ) -> CoreResult<HostHandle> {
        self.attach_host_slot(HostRuntimeSlot::new(host), port)
    }

    /// Adopt an already-started runtime through a shared [`HostRuntimeSlot`],
    /// so holders of the slot (the composed provider port) follow reloads.
    ///
    /// # Errors
    /// Returns the same rejections as [`Self::attach_host`].
    pub fn attach_host_slot(
        &self,
        host: HostRuntimeSlot,
        port: Arc<dyn ProviderPort>,
    ) -> CoreResult<HostHandle> {
        self.ensure_open()?;
        self.claim_host_authority()?;
        Ok(HostHandle {
            core: self.clone(),
            host,
            port,
            registry: ActorSessionRegistry::new(),
            authority: Arc::new(AuthorityState::new()),
            reload: Arc::new(AsyncMutex::new(())),
        })
    }

    /// Claim the one established-owner Host authority slot for this open
    /// service. Shared by the standalone and the adopting constructor, so
    /// both reject a second owner identically.
    fn claim_host_authority(&self) -> CoreResult<()> {
        let mut established = self
            .inner
            .host_authority_established
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *established {
            return Err(CoreError::OwnerBusy);
        }
        *established = true;
        drop(established);
        Ok(())
    }

    /// Free a claimed slot: only a failed open or a confirmed close releases
    /// the authority for a later open/attach.
    fn release_host_authority(&self) {
        *self
            .inner
            .host_authority_established
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
    }

    async fn open_host_inner(&self, port: Arc<dyn ProviderPort>) -> CoreResult<HostHandle> {
        let nexus_root = self.inner.nexus_home.clone();
        validate_workspace_path(&nexus_root).map_err(config_err)?;
        let config_path = nexus_root.join("agent-host").join("config.toml");
        let host_config: AgentHostConfig =
            load_config_from_path(&config_path).map_err(config_err)?;
        let admitted_catalog = discover_provider_catalog(&host_config)
            .await
            .map_err(config_err)?;
        #[cfg(feature = "execution")]
        let hub_root = self
            .admission_creative_root()
            .map_or_else(|| nexus_root.clone(), Path::to_path_buf);
        #[cfg(not(feature = "execution"))]
        let hub_root = nexus_root.clone();
        let hub = ::agents_hub::AgentsHub::new().with_cwd(&hub_root);
        let runtime = Arc::new(HubRuntime::new(hub, host_config));
        runtime.start_discovery().await.map_err(host_err)?;
        runtime.set_catalog(admitted_catalog);
        runtime
            .apply_readiness_probe(None)
            .await
            .map_err(host_err)?;
        Ok(HostHandle {
            core: self.clone(),
            host: HostRuntimeSlot::new(runtime),
            port,
            registry: ActorSessionRegistry::new(),
            authority: Arc::new(AuthorityState::new()),
            reload: Arc::new(AsyncMutex::new(())),
        })
    }
}

/// Build an agents-hub-backed Host runtime over a workspace boundary and
/// retained config without running discovery (fixture composition).
#[must_use]
pub fn host_runtime(workspace_root: &Path, config: AgentHostConfig) -> Arc<dyn HostRuntime> {
    Arc::new(HubRuntime::new(
        ::agents_hub::AgentsHub::new().with_cwd(workspace_root),
        config,
    ))
}

static SUBREAPER_INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Start an agents-hub-backed Host runtime from an admitted start config.
///
/// Validates the config path and workspace boundary, resolves the retained
/// config and provider catalog, runs agents-hub discovery and returns the
/// runtime ready to attach. A failed start never publishes a runtime.
///
/// # Errors
///
/// Returns [`HostError::PolicyDenied`] when the config path or workspace
/// boundary is invalid, and any config load, discovery or runtime error as a
/// mapped [`HostError`].
pub async fn start_host_runtime(config: HostStartConfig) -> HostResult<Arc<dyn HostRuntime>> {
    if !config.config_path.is_absolute() {
        return Err(HostError::policy_denied(format!(
            "config path must be an absolute, non-empty path: {}",
            config.config_path.display()
        )));
    }
    if config
        .config_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(HostError::policy_denied(format!(
            "config path must not contain '..': {}",
            config.config_path.display()
        )));
    }
    let mut resolved_config_path = config.config_path.clone();
    if let Some(expected_dir) = config.config_path.parent() {
        match std::path::Path::canonicalize(&config.config_path) {
            Ok(canonical_config) => {
                let canonical_dir = std::path::Path::canonicalize(expected_dir).map_err(|e| {
                    HostError::policy_denied(format!(
                        "config directory cannot be resolved: {} ({e})",
                        expected_dir.display()
                    ))
                })?;
                if !canonical_config.starts_with(&canonical_dir) {
                    return Err(HostError::policy_denied(format!(
                        "config path '{}' escapes config directory '{}'",
                        config.config_path.display(),
                        expected_dir.display()
                    )));
                }
                resolved_config_path = canonical_config;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(HostError::policy_denied(format!(
                    "config path cannot be resolved: {} ({e})",
                    config.config_path.display()
                )));
            }
        }
    }
    let workspace_root = validate_workspace_path(&config.workspace_root)?;
    SUBREAPER_INIT.get_or_init(|| {
        if let Err(err) = agents_hub::enable_host_child_subreaper() {
            tracing::warn!(
                target: "nexus_core::host",
                category = err.category(),
                stage = err.failure_stage(),
                "child subreaper setup refused; continuing without subreaper"
            );
        }
    });
    let host_config = if let Some(host_config) = config.host_config {
        validate_agent_host_config_providers(&host_config)?;
        host_config
    } else {
        load_config_from_path(&resolved_config_path)?
    };
    let admitted_catalog = match config.admitted_catalog {
        Some(catalog) => catalog,
        None => discover_provider_catalog(&host_config).await?,
    };
    let hub = ::agents_hub::AgentsHub::new().with_cwd(&workspace_root);
    let runtime = HubRuntime::new(hub, host_config);
    runtime.start_discovery().await?;
    runtime.set_catalog(admitted_catalog);
    runtime
        .apply_readiness_probe(config.probe_owner.as_ref())
        .await?;
    Ok(Arc::new(runtime))
}

/// Reject caller-supplied recipe keys before Rust admission injection.
///
/// # Errors
///
/// Returns a policy-denied [`HostError`] when `payload` carries a
/// caller-supplied `recipe` key; Rust-side admission exclusively owns recipe
/// injection.
pub fn reject_caller_recipe_payload(
    payload: &serde_json::Map<String, serde_json::Value>,
) -> HostResult<()> {
    if payload.contains_key("recipe") {
        return Err(HostError::policy_denied(
            "caller-supplied recipe rejected; Rust admission is required",
        ));
    }
    Ok(())
}

fn launch_fingerprint(launch: &LaunchStrategy) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match launch {
        LaunchStrategy::Acp { command, args, env } => {
            "acp".hash(&mut hasher);
            command.hash(&mut hasher);
            args.hash(&mut hasher);
            for (k, v) in env {
                k.hash(&mut hasher);
                v.hash(&mut hasher);
            }
        }
        LaunchStrategy::NativeCli { command, args, env } => {
            "native".hash(&mut hasher);
            command.hash(&mut hasher);
            args.hash(&mut hasher);
            for (k, v) in env {
                k.hash(&mut hasher);
                v.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

fn canonicalize_executable(path: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    if !canonical.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if canonical.metadata().ok()?.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(canonical)
}

fn resolve_recipe_executable(command: &str) -> HostResult<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(HostError::policy_denied("provider launch command is empty"));
    }
    let path = Path::new(trimmed);
    let resolved = if path.is_absolute() {
        canonicalize_executable(path)
    } else if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(HostError::policy_denied(
            "relative executable paths with separators are rejected",
        ));
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            let dirs: Vec<PathBuf> = std::env::split_paths(&paths).collect();
            resolve_executable_in_dirs(trimmed, &dirs, &path_extensions())
        })
    };
    resolved
        .map(|p| p.display().to_string())
        .ok_or_else(|| HostError::policy_denied("executable is not an absolute canonical path"))
}

/// Admit the catalog-owned launch recipe for a JS provider callback.
///
/// # Errors
///
/// Returns [`HostError::ProviderUnavailable`] when the provider is not in the
/// runtime catalog, and the policy-denied refusals of workspace-boundary or
/// executable resolution.
pub async fn admit_validated_provider_recipe(
    runtime: &dyn HostRuntime,
    provider_id: &ProviderId,
    workspace_root: &Path,
) -> HostResult<ValidatedProviderRecipe> {
    let catalog = runtime.provider_catalog().await?;
    let entry = catalog.find(provider_id).ok_or_else(|| {
        HostError::provider_unavailable(provider_id.clone(), "provider not registered")
    })?;
    let (command, args, env) = match &entry.launch {
        LaunchStrategy::Acp { command, args, env }
        | LaunchStrategy::NativeCli { command, args, env } => {
            (command.as_str(), args.as_slice(), env)
        }
    };
    let canonical_cwd = validate_workspace_path(workspace_root)?;
    let executable = resolve_recipe_executable(command)?;
    Ok(ValidatedProviderRecipe {
        provider_id: provider_id.0.clone(),
        recipe_generation: launch_fingerprint(&entry.launch).to_string(),
        executable,
        args: args.to_vec(),
        env: env.clone(),
        cwd: canonical_cwd.display().to_string(),
        permissions_ref: None,
        config_ref: None,
        process_identity: None,
    })
}

fn invalid(field: &str, reason: impl Into<String>) -> CoreError {
    CoreError::InvalidInput {
        field: field.to_string(),
        reason: reason.into(),
    }
}

impl HostHandle {
    /// The composed provider port backing this authority (effect-boundary
    /// access for the owning transport; never a second admission path).
    #[must_use]
    pub fn provider_port(&self) -> Arc<dyn ProviderPort> {
        self.port.clone()
    }

    /// The exact [`HostRuntime`] this authority was opened or attached over.
    ///
    /// Internal Rust composition access for the single lifetime owner — never
    /// a transport/napi handle, and never a second Host.
    #[must_use]
    pub fn runtime(&self) -> Arc<dyn HostRuntime> {
        self.host.current()
    }

    /// Rebuild the Host runtime from a freshly admitted start config and swap
    /// it in, settling the previous runtime's sessions first.
    ///
    /// # Errors
    ///
    /// Returns the same rejections [`start_host_runtime`] produces; a failed
    /// reload leaves the incumbent runtime in place.
    pub async fn reload_host(&self, config: HostStartConfig) -> HostResult<()> {
        let _reload = self.reload.lock().await;
        let runtime = start_host_runtime(config).await?;
        self.publish_reload(runtime).await
    }

    /// Swap an already-started replacement runtime in after the incumbent's
    /// shutdown is confirmed. Callers hold the reload mutex.
    async fn publish_reload(&self, runtime: Arc<dyn HostRuntime>) -> HostResult<()> {
        let previous = self.host.current();
        if let Err(err) = previous.shutdown().await {
            // The incumbent stays published until its reclaim is confirmed;
            // the fresh, never-published runtime is reclaimed before it is
            // dropped so no session process escapes the reclaim proof.
            if let Err(fresh_err) = runtime.shutdown().await {
                return Err(HostError::cleanup_unconfirmed(format!(
                    "replacement runtime cleanup unconfirmed after incumbent shutdown failure: \
                     {fresh_err} (incumbent: {err})"
                )));
            }
            return Err(err);
        }
        self.host.replace(runtime);
        Ok(())
    }

    /// Test-only: drive a reload with a caller-supplied runtime so a
    /// concurrency test can observe the losing fresh runtime's shutdown.
    ///
    /// # Errors
    ///
    /// Returns the incumbent's shutdown refusal when its reclaim is not
    /// confirmed (the incumbent stays published).
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn reload_host_with_runtime(&self, runtime: Arc<dyn HostRuntime>) -> HostResult<()> {
        let _reload = self.reload.lock().await;
        self.publish_reload(runtime).await
    }

    /// The owner-scoped authoritative outcome of one Character operation.
    ///
    /// Detailed outcomes are process-lifetime (technical contract §5): a
    /// foreign, unknown, evicted or post-restart id is a MISSING outcome, never
    /// an inferred success from a generic session state or a provider journal
    /// row.
    ///
    /// # Errors
    /// Returns `auth_required` for a foreign or drifted principal,
    /// `invalid_input` for a malformed id, [`CoreError::Closing`] on a closed
    /// authority, and `not_found` for a missing or foreign operation. The
    /// registry lookup itself is synchronous; the signature is async to match
    /// the authority's other reads.
    #[allow(clippy::unused_async_trait_impl)] // async matches the authority's other reads; the body has no await today
    #[allow(clippy::unused_async)] // async is the await-symmetric public signature; the body is a map read today
    pub async fn character_operation(
        &self,
        principal: &Principal,
        operation_id: String,
    ) -> CoreResult<CharacterOperationResult> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        let uuid = Uuid::parse_str(&operation_id)
            .map_err(|_| invalid("operation_id", "operation_id must be a valid UUID"))?;
        self.registry
            .character_operation_result(principal.creator_id(), &HostOperationId(uuid))
    }

    /// Observe one Character operation started by this authority: the NEXT
    /// bounded batch of events and the authoritative status they belong to
    /// (technical contract §5, "Delivery versus authority").
    ///
    /// The source is the SAME Host's event broadcast, selected to the exact
    /// `(session_id, operation_id)` pair, so the authority's own drain of the
    /// original exec stream is untouched: a consumer that never calls this (or
    /// one that lags it) blocks neither settlement nor another delivery. Core
    /// status stays independent of the HTTP consumer's backpressure.
    ///
    /// Detailed observation is process-lifetime like the outcome itself: an
    /// unknown, foreign, cross-session, evicted or post-reopen operation is
    /// `not_found`, and a lost observation source is a typed `lagging` resync
    /// gap (never a fabricated completion), so a consumer re-reads
    /// [`Self::character_operation`] instead of inferring a terminal.
    ///
    /// # Errors
    /// `auth_required` for a foreign/drifted principal, `invalid_input` for a
    /// malformed id or a non-positive bound, `closing` on a closed authority,
    /// and `not_found` for a missing/foreign/cross-session operation or an
    /// operation with no retained observation.
    pub async fn next_events(
        &self,
        principal: &Principal,
        session_id: String,
        operation_id: String,
        max_events: u32,
        max_bytes: u32,
    ) -> CoreResult<ProviderEventBatch> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        let sid = HostSessionId(
            Uuid::parse_str(&session_id)
                .map_err(|_| invalid("session_id", "session_id must be a valid UUID"))?,
        );
        let op_id = HostOperationId(
            Uuid::parse_str(&operation_id)
                .map_err(|_| invalid("operation_id", "operation_id must be a valid UUID"))?,
        );
        if max_events == 0 {
            return Err(invalid("max_events", "max_events must be positive"));
        }
        if max_bytes == 0 {
            return Err(invalid("max_bytes", "max_bytes must be positive"));
        }
        let recorded_session = self
            .registry
            .operation_session_id(&op_id)
            .ok_or_else(|| operation_not_found(&op_id))?;
        if recorded_session != sid {
            return Err(CoreError::NotFound {
                resource: format!("operation {op_id}"),
            });
        }
        if !self
            .registry
            .operation_owned_by(principal.creator_id(), &op_id)
        {
            return Err(operation_not_found(&op_id));
        }
        if self
            .registry
            .stored_session_owner(&sid)
            .is_some_and(|(owner, _, _)| owner != principal.creator_id())
        {
            return Err(CoreError::NotFound {
                resource: format!("session {sid}"),
            });
        }
        let reader = self
            .registry
            .observation(&op_id)
            .ok_or_else(|| CoreError::NotFound {
                resource: format!("operation {op_id} observation"),
            })?;
        reader
            .next(op_id.to_string(), max_events, max_bytes)
            .await
            .map_err(port_err)
    }

    /// Cancel one owner-authorized Character operation through the SAME
    /// manager (technical contract §2/§3).
    ///
    /// Order is the contract: the stored owner and the session/operation
    /// association are verified, the provider's negotiated cancellation
    /// capability is checked BEFORE any intent is latched (an unsupported
    /// provider — DSH — is refused `not_supported` and never records cancel
    /// intent), the cancellation is then latched under the existing phase lock,
    /// and only that same manager's `cancel` is invoked. A provider refusal
    /// rolls the latched intent back and is reported honestly: success is never
    /// fabricated after a refusal.
    ///
    /// # Errors
    /// `auth_required` for a foreign/drifted principal, `invalid_input` for a
    /// malformed id, `closing` on a closed authority, `not_found` for a
    /// missing/foreign operation or one whose session is no longer on the
    /// manager, `not_supported` for a provider that cannot cancel, and
    /// `actor_conflict actor_operation_finished` once the operation is
    /// finalizing or terminal.
    pub async fn cancel_operation(
        &self,
        principal: &Principal,
        operation_id: String,
    ) -> CoreResult<CancelOperationResponse> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        let op_id = HostOperationId(
            Uuid::parse_str(&operation_id)
                .map_err(|_| invalid("operation_id", "operation_id must be a valid UUID"))?,
        );
        let session_id = self
            .registry
            .operation_session_id(&op_id)
            .ok_or_else(|| operation_not_found(&op_id))?;
        if !self
            .registry
            .operation_owned_by(principal.creator_id(), &op_id)
        {
            return Err(operation_not_found(&op_id));
        }
        if self
            .registry
            .stored_session_owner(&session_id)
            .is_some_and(|(owner, _, _)| owner != principal.creator_id())
        {
            return Err(CoreError::NotFound {
                resource: format!("session {session_id}"),
            });
        }
        self.request_cancel(&op_id).await?;
        Ok(CancelOperationResponse {
            operation_id: op_id.to_string(),
            status: "cancelled".to_string(),
        })
    }

    /// Shut one session down under the stored-owner gate (technical contract
    /// §2/§3): the session's active Actor work is cancelled through the same
    /// manager, the manager's per-session shutdown is called, and only then is
    /// the Actor reuse state retired — after the session's own drains have
    /// settled, because the manager release does not settle this authority's
    /// drain of that session's exec stream. Success is reported only once all
    /// three hold; an unconfirmed cleanup surfaces as an error, never as a
    /// shutdown.
    ///
    /// # Errors
    /// `auth_required` for a foreign/drifted principal, `invalid_input` for a
    /// malformed id, `closing` on a closed authority, `not_found` for a
    /// foreign Actor session or an unknown session, the mapped refusal of a
    /// cancellation the provider did not accept (see below), and the mapped
    /// host error when the manager cannot confirm the session's release.
    ///
    /// A provider that cannot cancel leaves its run's record at the phase the
    /// authority last observed: terminal truth stays the drain's, so no
    /// synthetic outcome is written for a session whose own stream has not (or
    /// may never) report one.
    pub async fn shutdown_session(
        &self,
        principal: &Principal,
        session_id: String,
    ) -> CoreResult<ShutdownSessionResponse> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        let sid = HostSessionId(
            Uuid::parse_str(&session_id)
                .map_err(|_| invalid("session_id", "session_id must be a valid UUID"))?,
        );
        let missing_session = || CoreError::NotFound {
            resource: format!("session {sid}"),
        };
        let known_to_index = match self.registry.stored_session_owner(&sid) {
            Some((owner, _, _)) => {
                if owner != principal.creator_id() {
                    return Err(missing_session());
                }
                true
            }
            None => false,
        };
        if !known_to_index && self.session_cancellation_supported(&sid).await?.is_none() {
            return Err(missing_session());
        }
        let mut refusal: Option<CoreError> = None;
        for op_id in self.registry.nonterminal_operations_for_session(&sid) {
            if let Err(err) = self.request_cancel(&op_id).await {
                if is_unsupported_cancellation(&err)
                    || is_missing_session(&err)
                    || is_finished_operation(&err)
                {
                    continue;
                }
                refusal.get_or_insert(err);
            }
        }
        if let Some(err) = refusal {
            return Err(err);
        }
        let host = self.runtime();
        self.registry
            .shutdown_session(sid.clone(), host.as_ref())
            .await?;
        Ok(ShutdownSessionResponse {
            session_id: sid.to_string(),
            status: "shutdown".to_string(),
        })
    }

    /// Request cancellation for one RECORDED operation: capability refusal
    /// before intent, latch under the phase lock, the same manager's cancel,
    /// and — on an accepted cancel — the §5 terminal the cancel won.
    ///
    /// Shared by the owner-authorized [`Self::cancel_operation`], the session
    /// shutdown and the Actor-only quiesce so all three control paths share ONE
    /// refusal/race/commit order.
    async fn request_cancel(&self, operation_id: &HostOperationId) -> CoreResult<()> {
        let session_id = self
            .registry
            .operation_session_id(operation_id)
            .ok_or_else(|| operation_not_found(operation_id))?;
        let owner = self
            .registry
            .operation_owner(operation_id)
            .ok_or_else(|| operation_not_found(operation_id))?;
        match self.session_cancellation_supported(&session_id).await? {
            Some(false) => {
                return Err(CoreError::Coded {
                    code: "not_supported".into(),
                    message: "provider does not support cancellation".into(),
                });
            }
            Some(true) => {}
            None => {
                return Err(CoreError::NotFound {
                    resource: format!("session {session_id}"),
                });
            }
        }
        self.registry
            .latch_provisional_operation_cancel(&owner, operation_id)?;
        if let Err(err) = self.runtime().cancel(operation_id.clone()).await {
            self.registry.rollback_operation_cancel(operation_id);
            return Err(host_err(err));
        }
        self.registry
            .commit_operation_terminal(operation_id, cancelled_outcome(&session_id, operation_id));
        self.registry.clear_indexed_operation(operation_id);
        Ok(())
    }

    /// The negotiated cancellation capability of an operation's session;
    /// `None` when the session is no longer on the manager (nothing left to
    /// cancel there).
    async fn session_cancellation_supported(
        &self,
        session_id: &HostSessionId,
    ) -> CoreResult<Option<bool>> {
        let sessions = self.runtime().list_sessions().await.map_err(host_err)?;
        Ok(sessions
            .iter()
            .find(|session| &session.id == session_id)
            .map(|session| session.negotiated_capabilities.cancellation))
    }

    /// The authority-level open gate: the service is open AND this handle's
    /// own authority has not begun closing. A handle retired by `close` stays
    /// refused even after another authority opens over the same service.
    fn ensure_authority_open(&self) -> CoreResult<()> {
        self.core.ensure_open()?;
        if self.authority.is_closed() {
            return Err(CoreError::Closing);
        }
        Ok(())
    }

    /// Admit one Host operation against this authority's close barrier: the
    /// service must be open and this authority must not be closing, and the
    /// admission stays counted until the returned guard drops — which happens
    /// only after the operation has either failed before creating a drain or
    /// transferred its drain to the registry. A `close` that latches in
    /// between therefore observes the admission instead of releasing the
    /// established-owner slot over unaccounted work.
    fn admit_operation(&self) -> CoreResult<AuthorityAdmission<'_>> {
        self.core.ensure_open()?;
        self.authority.admit()
    }

    /// Whether `session_id` is an Actor-mode session this authority indexes
    /// (live) or has retired (tombstoned) — the authority's own pure read, so a
    /// consumer that needs the raw provider-lane guard takes this instead of the
    /// registry itself.
    #[must_use]
    pub fn owns_actor_session(&self, session_id: &HostSessionId) -> bool {
        self.registry.is_actor_session(session_id)
    }

    /// Whether `operation_id` belongs to a Character operation this authority
    /// reserved (a recorded outcome) or registered before the Host bound it to
    /// its session — the operation half of [`Self::owns_actor_session`].
    #[must_use]
    pub fn owns_actor_operation(&self, operation_id: &HostOperationId) -> bool {
        self.registry.operation_session_id(operation_id).is_some()
            || self
                .registry
                .resolve_indexed_operation_session(operation_id)
                .is_some()
    }

    /// The Actor session registry (owner/tombstone/epoch index).
    ///
    /// Test-only surface: the mutable registry is what lets a caller reserve a
    /// record the authority's result path would then serve as authoritative, so
    /// a production build exposes no accessor at all and the registry's
    /// reservation/lifecycle methods are reachable only from this crate's own
    /// `execute`/drain path. Reads that production needs go through the narrow
    /// authority methods above.
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub const fn actor_sessions(&self) -> &ActorSessionRegistry {
        &self.registry
    }

    /// Test-only: how many times this authority freed the service-wide
    /// established-owner slot, so the concurrent-close regression can assert the
    /// release is exactly-once per authority epoch. Absent from a production
    /// build with the counter it reads.
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn slot_release_count(&self) -> usize {
        self.authority
            .slot_release_count
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Test-only reservation seam: the exact reservation `execute` performs,
    /// over a caller-supplied snapshot, so the drain, cancel and bounded
    /// observation paths are provable without a provider process.
    ///
    /// Compiled out of the production build for the same reason as
    /// [`Self::actor_sessions`]: reservation is the only way to create an
    /// operation record, so with no production entry the result path can only
    /// ever serve records `execute` minted.
    ///
    /// # Errors
    ///
    /// Returns capacity or shutdown conflicts.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn reserve_character_operation(
        &self,
        snapshot: &CharacterOperationSnapshot,
    ) -> CoreResult<()> {
        self.registry.reserve_character_operation(snapshot)
    }

    /// Create a Host session. A valid `actor_ref`/`viewpoint` pair is admitted
    /// against stored ownership (P2 admission + activity lease); a legacy
    /// create routes to the Host directly with the verified owner.
    ///
    /// # Errors
    /// Pair-shape violations are `invalid_input`; stored ownership failures
    /// keep their taxonomy (`not_found`, `actor_conflict`); host failures are
    /// `internal`.
    pub async fn create_session(
        &self,
        principal: &Principal,
        request: CreateSessionRequest,
    ) -> CoreResult<SessionResponse> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        let pair = classify_pair(request.actor_ref.is_some(), request.viewpoint.is_some())?;
        let creator_id = principal.creator_id().to_string();
        if pair == ActorPairMode::Actor {
            let (Some(actor_ref), Some(viewpoint)) =
                (request.actor_ref.as_ref(), request.viewpoint.as_ref())
            else {
                return Err(invalid(
                    "actor_ref",
                    "actor_ref and viewpoint must both be present or both absent",
                ));
            };
            let actor = Self::admitted_actor(actor_ref);
            let (canonical_root, owner_workspace_root) = match &actor {
                AdmittedActor::Character { .. } => {
                    let pin = character_session_cwd(&request, &self.core)?;
                    (pin.clone(), pin)
                }
                AdmittedActor::Creator { .. } => session_cwd(&request, &self.core)?,
            };
            let admission = CoreActorAdmission::new(self.core.inner.pool.clone());
            let viewpoint = ActorViewpoint {
                world_id: viewpoint.world_id.to_string(),
                binding_id: viewpoint.binding_id.as_ref().map(|id| (**id).clone()),
                branch_id: viewpoint.branch_id.as_ref().map(|id| (**id).clone()),
                event_id: viewpoint.event_id.as_ref().map(|id| (**id).clone()),
            };
            let knowledge = self
                .core
                .admit_actor_knowledge_view(principal, &actor, viewpoint.clone())
                .await?;
            let ctx = admission.admit(&creator_id, actor, viewpoint).await?;
            let key = ActorSessionKey::for_context(
                &request.provider_id,
                &canonical_root,
                request.model.clone(),
                request.mode.clone(),
                &ctx,
                knowledge.identity(),
            )?;
            let host_req = Self::host_create_request(
                &request,
                &canonical_root,
                &owner_workspace_root,
                &ctx.owner_creator_id,
            );
            let host = self.runtime();
            let host_for_create = host.clone();
            let session = self
                .registry
                .resolve_or_create(key, ctx.clone(), host.as_ref(), move || {
                    let host_for_create = host_for_create;
                    let host_req = host_req;
                    async move {
                        host_for_create
                            .create_session(host_req)
                            .await
                            .map_err(host_err)
                    }
                })
                .await?;
            drop(knowledge);
            let (actor_ref, viewpoint) = echo_actor_pair(&ctx)?;
            return Ok(session_wire(
                session.id.to_string(),
                session.provider_id.to_string(),
                format!("{:?}", session.state),
                None,
                request.model.clone(),
                actor_ref,
                viewpoint,
            ));
        }
        let (canonical_root, owner_workspace_root) = session_cwd(&request, &self.core)?;
        let host_req = Self::host_create_request(
            &request,
            &canonical_root,
            &owner_workspace_root,
            &creator_id,
        );
        let model = request.model.clone();
        let session = self
            .runtime()
            .create_session(host_req)
            .await
            .map_err(host_err)?;
        Ok(session_wire(
            session.id.to_string(),
            session.provider_id.to_string(),
            format!("{:?}", session.state),
            None,
            model,
            None,
            None,
        ))
    }

    #[allow(clippy::significant_drop_tightening)] // the guard deliberately spans the whole operation
    /// Execute a normalized host operation (`prompt`, `set_model`, `set_mode`)
    /// through the real Host authority. Actor-indexed sessions re-admit the
    /// stored Actor, deny a stale `lifecycle_epoch` before any provider
    /// effect, and hold the P2 activity lease through the server-owned drain.
    ///
    /// # Errors
    /// See the per-branch taxonomy; a stale epoch is `actor_conflict
    /// actor_session_stale` and never reaches the provider.
    ///
    /// # Panics
    ///
    /// Panics only when a character session is registered but has no captured
    /// context entry — a registry invariant maintained on session creation, so
    /// a missing entry is a programming error rather than a caller error.
    #[allow(clippy::too_many_lines)]
    pub async fn execute(
        &self,
        principal: &Principal,
        session_id: String,
        request: ExecuteOperationRequest,
    ) -> CoreResult<OperationResponse> {
        let _admission = self.admit_operation()?;
        self.core.verify_principal(principal)?;
        let uuid = Uuid::parse_str(&session_id)
            .map_err(|_| invalid("session_id", "session_id must be a valid UUID"))?;
        let sid = HostSessionId(uuid);
        let _session_admission = self.registry.admit_session_operation(sid.clone());
        if let Some((owner, _, _)) = self.registry.stored_session_owner(&sid) {
            if owner != principal.creator_id() {
                return Err(CoreError::NotFound {
                    resource: format!("session {sid}"),
                });
            }
        }
        if self.registry.is_actor_session(&sid)
            && matches!(
                request,
                ExecuteOperationRequest::SetModel { .. } | ExecuteOperationRequest::SetMode { .. }
            )
        {
            return Err(CoreError::ActorConflict {
                code: "actor_session_immutable".into(),
                message: "SetModel and SetMode are rejected on Actor-indexed sessions".into(),
            });
        }
        let op_id = HostOperationId::new();
        match request {
            ExecuteOperationRequest::Prompt { content, remember } => {
                let remember = remember.unwrap_or(false);
                let indexed = self.registry.context_for(&sid);
                let is_character = indexed.as_ref().map_or_else(
                    || self.registry.is_actor_session(&sid),
                    |ctx| matches!(ctx.actor, AdmittedActor::Character { .. }),
                );
                if remember && !is_character {
                    return Err(invalid(
                        "remember",
                        "remember requires an admitted stored Character session with an active binding",
                    ));
                }
                if remember {
                    // Contract §5: this Host has no complete run-capture
                    // writer, so a Character capture is refused as a typed
                    // `not_supported` BEFORE the operation reserves an outcome,
                    // admits an activity/knowledge context or reaches the
                    // provider. No pending or captured result may be promised.
                    return Err(CoreError::Coded {
                        code: "not_supported".into(),
                        message: "character run capture is not supported by this host".into(),
                    });
                }
                let (assembled, fenced) = match indexed {
                    None => {
                        if self.registry.is_actor_session(&sid) {
                            return Err(actor_session_stale(&sid.to_string()));
                        }
                        (content, None)
                    }
                    Some(ctx) => {
                        if ctx.owner_creator_id != principal.creator_id() {
                            return Err(CoreError::NotFound {
                                resource: format!("session {sid}"),
                            });
                        }
                        let viewpoint = ActorViewpoint {
                            world_id: ctx.world_id.clone(),
                            binding_id: ctx.binding_id.clone(),
                            branch_id: ctx.branch_id.clone(),
                            event_id: ctx.event_id.clone(),
                        };
                        let knowledge = self
                            .core
                            .admit_actor_knowledge_view(principal, &ctx.actor, viewpoint.clone())
                            .await?;
                        if ctx.character_epoch != knowledge.activity_epoch() {
                            return Err(actor_session_stale(&sid.to_string()));
                        }
                        match self
                            .registry
                            .revalidate_knowledge(&sid, &knowledge.identity())?
                        {
                            KnowledgeReuse::Reusable => {}
                            KnowledgeReuse::Retired(retired) => {
                                let _ = self.runtime().shutdown_session(retired).await;
                                return Err(actor_session_stale(&sid.to_string()));
                            }
                        }
                        let text = if is_character {
                            let admission = CoreActorAdmission::new(self.core.inner.pool.clone());
                            let re_admitted = admission
                                .admit(principal.creator_id(), ctx.actor.clone(), viewpoint)
                                .await?;
                            self.assemble_admitted_prompt(principal, &re_admitted, content)
                                .await?
                        } else {
                            content
                        };
                        (text, Some(knowledge))
                    }
                };
                let snapshot = if is_character {
                    let snap = CharacterOperationSnapshot {
                        owner_creator_id: principal.creator_id().to_string(),
                        session_id: sid.clone(),
                        operation_id: op_id.clone(),
                    };
                    self.registry.reserve_character_operation(&snap)?;
                    self.registry
                        .register_indexed_operation(op_id.clone(), sid.clone());
                    // Observation is subscribed BEFORE Host execution and
                    // retained ON the reserved record (technical contract §5):
                    // a Character operation is observed over the SAME manager's
                    // event broadcast, so the observation can miss no event of
                    // it, while the original exec stream below stays this
                    // authority's own drain — observation never consumes it, and
                    // a consumer that never pulls the observation (or lags it)
                    // blocks nothing. One bounded reader per reserved operation,
                    // dropped with its record.
                    let observation = self.runtime().subscribe_events(sid.clone());
                    if let Err(err) = self.registry.retain_observation(
                        &op_id,
                        ProviderEventReader::observe(observation_stream(
                            observation,
                            sid.clone(),
                            op_id.clone(),
                        )),
                    ) {
                        self.registry.remove_operation_reservation(&op_id);
                        self.registry.clear_indexed_operation(&op_id);
                        return Err(err);
                    }
                    Some(snap)
                } else {
                    None
                };
                let host_op = HostOperation::Prompt {
                    op_id: op_id.clone(),
                    content: vec![HostContentBlock::Text { text: assembled }],
                    permission_scope: None,
                };
                let stream = match self.runtime().exec(sid.clone(), host_op).await {
                    Ok(stream) => stream,
                    Err(err) => {
                        if snapshot.is_some() {
                            self.registry.remove_operation_reservation(&op_id);
                            self.registry.clear_indexed_operation(&op_id);
                        }
                        return Err(host_err(err));
                    }
                };
                if let Some(snapshot) = snapshot {
                    let registry = self.registry.clone();
                    let session_id = snapshot.session_id.clone();
                    self.registry.spawn_actor_drain(session_id, async move {
                        drain_character_operation(registry, stream, snapshot, fenced).await;
                    });
                } else {
                    self.registry
                        .spawn_actor_drain(sid.clone(), drain_plain(stream, fenced));
                }
                Ok(OperationResponse {
                    operation_id: op_id.to_string(),
                    session_id: sid.to_string(),
                    status: "started".to_string(),
                    capture: None,
                })
            }
            ExecuteOperationRequest::SetModel { model } => {
                self.exec_non_prompt(
                    sid,
                    HostOperation::SetModel {
                        op_id: op_id.clone(),
                        model,
                    },
                    op_id,
                )
                .await
            }
            ExecuteOperationRequest::SetMode { mode } => {
                self.exec_non_prompt(sid, HostOperation::SetMode { mode }, op_id)
                    .await
            }
        }
    }

    async fn exec_non_prompt(
        &self,
        sid: HostSessionId,
        host_op: HostOperation,
        op_id: HostOperationId,
    ) -> CoreResult<OperationResponse> {
        let stream = self
            .runtime()
            .exec(sid.clone(), host_op)
            .await
            .map_err(host_err)?;
        self.registry
            .spawn_actor_drain(sid.clone(), drain_plain(stream, None));
        Ok(OperationResponse {
            operation_id: op_id.to_string(),
            session_id: sid.to_string(),
            status: "started".to_string(),
            capture: None,
        })
    }

    /// Query the authority: health, catalog (+ PATH scan), session list, and
    /// session/operation lookup with the durable journal restart fallback.
    ///
    /// Legacy owner semantics (P2 admission contract): legacy sessions are
    /// never indexed, so they carry no per-session stored owner. The
    /// authority is single-owner per open — `verify_principal` proves the
    /// caller is the open's verified creator AND that the on-disk selection
    /// still matches, so any admitted caller IS the owner of the legacy
    /// surface; a foreign or drifted identity is `auth_required` before any
    /// Host access. Indexed/retired Actor sessions additionally carry their
    /// own stored owner gate below.
    ///
    /// # Errors
    /// `auth_required` for foreign/drifted principals, `invalid_input` for
    /// malformed queries; host failures are `internal`.
    #[allow(clippy::too_many_lines)]
    pub async fn query(
        &self,
        principal: &Principal,
        request: CoreHostQuery,
    ) -> CoreResult<CoreHostQueryResponse> {
        self.ensure_authority_open()?;
        self.core.verify_principal(principal)?;
        match request.query {
            CoreHostQueryQuery::Health => {
                let health = self.runtime().health().await.map_err(host_err)?;
                Ok(CoreHostQueryResponse {
                    health: Some(CoreHostQueryResponseHealth {
                        running: health.running,
                        active_sessions: u64::try_from(health.active_sessions)
                            .map_err(|_| internal("health sessions"))?,
                        active_operations: u64::try_from(health.active_operations)
                            .map_err(|_| internal("health operations"))?,
                    }),
                    catalog: None,
                    sessions: None,
                    session: None,
                    operation: None,
                    scan: None,
                })
            }
            CoreHostQueryQuery::Catalog => {
                let format = request.format.unwrap_or(CoreHostQueryFormat::Catalog);
                match format {
                    CoreHostQueryFormat::Catalog => {
                        let mut catalog =
                            self.runtime().provider_catalog().await.map_err(host_err)?;
                        catalog.entries.sort_by_key(|a| a.provider_id.to_string());
                        Ok(CoreHostQueryResponse {
                            catalog: Some(CoreHostQueryResponseCatalog {
                                providers: catalog
                                    .entries
                                    .into_iter()
                                    .map(|entry| CoreHostQueryResponseCatalogProvidersItem {
                                        provider_id: entry.provider_id.to_string(),
                                        display_name: entry.display_name,
                                        protocol_kind: protocol_kind_wire(entry.protocol_kind),
                                    })
                                    .collect(),
                            }),
                            health: None,
                            sessions: None,
                            session: None,
                            operation: None,
                            scan: None,
                        })
                    }
                    CoreHostQueryFormat::Scan => {
                        let config = self.runtime().agent_config();
                        let probe_dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
                            .map_or_default(|path| std::env::split_paths(&path).collect());
                        let native = native_scan_entries(&config, &probe_dirs)
                            .await
                            .map_err(host_err)?;
                        let registry = registry_scan_entries(&probe_dirs).await;
                        let entries = merge_scan_entries(native, registry);
                        Ok(CoreHostQueryResponse {
                            scan: Some(CoreHostQueryResponseScan { entries }),
                            health: None,
                            catalog: None,
                            sessions: None,
                            session: None,
                            operation: None,
                        })
                    }
                }
            }
            CoreHostQueryQuery::ListSessions => {
                let native = self.sorted_sessions().await?;
                let limit = request
                    .limit
                    .map_or(50, std::num::NonZero::get)
                    .clamp(1, 250);
                let limit_us = usize::try_from(limit).unwrap_or(250);
                let owner_scoped: CoreResult<Vec<NexusAgentHostSessionResponse>> = native
                    .iter()
                    .filter(|s| {
                        self.registry
                            .stored_session_owner(&s.id)
                            .is_none_or(|(owner, _, _)| owner == principal.creator_id())
                    })
                    .map(|s| self.session_response_wire(s))
                    .collect();
                let items: Vec<NexusAgentHostSessionResponse> = owner_scoped?
                    .into_iter()
                    .skip_while(|s| {
                        request
                            .cursor
                            .as_ref()
                            .is_some_and(|cursor| s.session_id.as_str() <= cursor.as_str())
                    })
                    .take(limit_us)
                    .collect();
                let next_cursor = if items.len() == limit_us {
                    items.last().map(|i| i.session_id.clone())
                } else {
                    None
                };
                Ok(CoreHostQueryResponse {
                    sessions: Some(NexusAgentHostSessionListResponse {
                        items,
                        pagination: NexusPaginationInfo {
                            limit: i64::try_from(limit)
                                .map_err(|_| internal("pagination limit"))?,
                            has_more: next_cursor.is_some(),
                            next_cursor,
                        },
                    }),
                    health: None,
                    catalog: None,
                    session: None,
                    operation: None,
                    scan: None,
                })
            }
            CoreHostQueryQuery::GetSession => {
                let raw = request
                    .session_id
                    .as_deref()
                    .ok_or_else(|| invalid("session_id", "get_session requires session_id"))?;
                if let Ok(uuid) = Uuid::parse_str(raw) {
                    let native = self.sorted_sessions().await?;
                    if let Some(session) = native.iter().find(|s| {
                        s.id == HostSessionId(uuid)
                            && self
                                .registry
                                .stored_session_owner(&s.id)
                                .is_none_or(|(owner, _, _)| owner == principal.creator_id())
                    }) {
                        return Ok(CoreHostQueryResponse {
                            session: Some(self.session_response_wire(session)?),
                            health: None,
                            catalog: None,
                            sessions: None,
                            operation: None,
                            scan: None,
                        });
                    }
                }
                Err(CoreError::NotFound {
                    resource: format!("session {raw}"),
                })
            }
            CoreHostQueryQuery::GetOperation => {
                let raw = request.operation_id.as_deref().ok_or_else(|| {
                    invalid("operation_id", "get_operation requires operation_id")
                })?;
                if let Ok(uuid) = Uuid::parse_str(raw) {
                    let op_id = HostOperationId(uuid);
                    let native = self.sorted_sessions().await?;
                    if let Some(session) = native.iter().find(|s| {
                        s.has_active_op(&op_id)
                            && self
                                .registry
                                .stored_session_owner(&s.id)
                                .is_none_or(|(owner, _, _)| owner == principal.creator_id())
                    }) {
                        return Ok(CoreHostQueryResponse {
                            operation: Some(NexusAgentHostOperationResponse {
                                operation_id: op_id.to_string(),
                                session_id: session.id.to_string(),
                                status: operation_status_for_session(session, &op_id).to_string(),
                                capture: None,
                            }),
                            health: None,
                            catalog: None,
                            sessions: None,
                            session: None,
                            scan: None,
                        });
                    }
                }
                if let Ok(Some((operation_id, session_id, _provider_id, status))) =
                    self.core.provider_operation_row_internal(raw).await
                {
                    return Ok(CoreHostQueryResponse {
                        operation: Some(NexusAgentHostOperationResponse {
                            operation_id,
                            session_id,
                            status,
                            capture: None,
                        }),
                        health: None,
                        catalog: None,
                        sessions: None,
                        session: None,
                        scan: None,
                    });
                }
                Err(CoreError::NotFound {
                    resource: format!("operation {raw}"),
                })
            }
        }
    }

    /// Test-only settlement seam: run the authority-owned Character drain over
    /// a supplied host event stream — the exact settlement `execute` spawns —
    /// with no provider process, so the terminal contract (§5) is provable
    /// against real streams.
    ///
    /// Compiled out of the production build: `test-hooks` is default-off and is
    /// enabled only by this package's dev-dependency self-reference, the same
    /// rule as `execution::test_hooks` and `CoreService::pool`. Production
    /// settlement therefore consumes only the stream `execute` owns — a
    /// production build has no entry that accepts a caller-supplied stream, so
    /// no caller can fabricate terminal truth through one.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn settle_character_stream(
        &self,
        snapshot: CharacterOperationSnapshot,
        stream: HostEventStream,
        fenced: Option<crate::actor_knowledge::AdmittedKnowledgeContext>,
    ) {
        drain_character_operation(self.registry.clone(), stream, snapshot, fenced).await;
    }

    /// Test-only settlement seam: record a Character operation's terminal
    /// status/reason directly, with no provider stream — the duplicate
    /// settlement the first-writer rule turns into a no-op and the bounded
    /// terminal retention window both need a terminal that already exists.
    ///
    /// Compiled out of the production build for the same reason as
    /// [`Self::settle_character_stream`]: the registry's own writer is
    /// crate-visible, so this is the test build's only entry into it and a
    /// production caller has none — not even through
    /// [`Self::actor_sessions`].
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn settle_character_terminal(
        &self,
        operation_id: &HostOperationId,
        run_status: CharacterOperationResultRunStatus,
        finish_reason: Option<CharacterOperationResultFinishReason>,
    ) {
        self.registry
            .settle_operation_terminal(operation_id, run_status, finish_reason);
    }

    /// Close the authority. Retired Actor sessions get one bounded shutdown
    /// attempt each; the registry maps close (in-flight creates cannot
    /// repopulate). Cleanup ownership is only released on a confirmed close:
    /// any unconfirmed drain — Host session, still-running Actor drain, or an
    /// admitted operation that has not transferred its drain yet — keeps the
    /// guards *and* the authority slot, and reports `interrupted`.
    /// A dead JS callback bridge is never awaited.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Closing`] when the service is already closing. A
    /// repeated close on this handle is idempotent after a confirmed cleanup
    /// and re-attempts an unsettled one.
    pub async fn close(&self) -> CoreResult<CoreCloseReport> {
        if let Some(report) = self
            .authority
            .retained_close_report()
            .filter(|report| report.cleanup_confirmed)
        {
            return Ok(report);
        }
        self.core.ensure_open()?;
        let in_flight = self.authority.latch_closing();
        let mut pending: Vec<String> = Vec::new();
        if in_flight > 0 {
            // An admitted operation that has not transferred its drain yet is
            // unaccounted cleanup: report it and keep the authority instead of
            // releasing the slot over work still in flight. Not waiting for it
            // here is deliberate — `quiesce_actor_sessions`/`close_before`
            // (contract §3) own the bounded join, and a repeated close
            // re-attempts this report.
            pending.push(format!("actor-admissions: {in_flight} in flight"));
        }
        let host = self.runtime();
        if let Err(err) = self.registry.drain_host_sessions(host.as_ref()).await {
            pending.push(format!("actor-session-drain: {err}"));
        }
        self.registry.close();
        pending.extend(self.settle_shared_host(None).await);
        let unsettled_drains = self.registry.prune_settled_drains();
        if unsettled_drains > 0 {
            pending.push(format!("actor-drains: {unsettled_drains} unsettled"));
        }
        let report = close_report(pending);
        if report.cleanup_confirmed {
            self.release_authority_slot();
        }
        self.authority.retain_close_report(&report);
        Ok(report)
    }

    /// Actor-only quiesce of the close order (technical contract §3): latch the
    /// authority's own admission gate, close Actor admission, request supported
    /// cancellation for every active Actor operation, join the operations
    /// admitted before the latch, and join the retained Actor drains.
    ///
    /// Its confirmation is therefore the ordered-close proof the native owner
    /// needs before it may close core storage: every admitted operation has
    /// either failed or transferred its drain (the admission join), and every
    /// transferred drain has settled (the drain join). The zero registered-drain
    /// count alone is NOT that proof — registration happens after asynchronous
    /// admission and Host execution — so an admitted-but-untransferred operation
    /// keeps this quiesce from confirming until it has transferred and settled
    /// its drain, instead of being read as quiescence.
    ///
    /// It deliberately settles NOTHING outside the Actor side: it does not shut
    /// the manager used by workflows, does not settle the shared `LocalSet`, and
    /// does not release the Host authority slot. The native close owner runs it
    /// while the core authority is still open, then closes the existing core
    /// execution/service owner, and only then calls [`Self::close_before`] with
    /// the same outer deadline.
    ///
    /// The joins are deliberately unbounded here — the native owner bounds them
    /// with its own deadline — and they never close storage out from under a
    /// live drain: the handles stay owned by the registry, so a caller that
    /// runs out of budget retains the whole authority and retries instead of
    /// detaching live work.
    ///
    /// # Errors
    ///
    /// Never returns an error for an unsupported provider (its session is torn
    /// down by the settlement that follows), and a cancel refused because the
    /// operation finished first is accounted the same way; every other
    /// cancellation failure is reported in the returned report's pending
    /// entries.
    pub async fn quiesce_actor_sessions(&self) -> CoreResult<CoreCloseReport> {
        let mut pending: Vec<String> = Vec::new();
        self.authority.freeze_admissions();
        self.registry.close();
        self.authority.join_admissions().await;
        for operation_id in self.registry.nonterminal_operations() {
            if let Err(err) = self.request_cancel(&operation_id).await {
                if !is_unsupported_cancellation(&err)
                    && !is_missing_session(&err)
                    && !is_finished_operation(&err)
                {
                    pending.push(format!("actor-cancel: {operation_id}: {err}"));
                }
            }
        }
        let unsettled = self.registry.join_actor_drains().await;
        if unsettled > 0 {
            pending.push(format!("actor-drains: {unsettled} unsettled"));
        }
        Ok(close_report(pending))
    }

    /// Settle the shared manager and its `LocalSet` inside `deadline`, releasing
    /// the Host authority slot only on confirmed settlement (technical
    /// contract §3).
    ///
    /// This is the native close owner's step after the core service closed —
    /// so, unlike [`Self::close`], it never calls `ensure_open`: a closed
    /// service must not turn a legitimate cleanup into a `closing` refusal.
    /// It performs no second native shutdown; it settles the manager this
    /// authority was opened or attached over, once.
    ///
    /// # Errors
    ///
    /// Returns the report; unfinished work keeps the authority (slot + drain
    /// ownership) and reports `interrupted` rather than confirming a cleanup it
    /// cannot prove.
    pub async fn close_before(&self, deadline: Instant) -> CoreResult<CoreCloseReport> {
        if let Some(report) = self
            .authority
            .retained_close_report()
            .filter(|report| report.cleanup_confirmed)
        {
            return Ok(report);
        }
        let in_flight = self.authority.latch_closing();
        let mut pending: Vec<String> = Vec::new();
        if in_flight > 0 {
            pending.push(format!("actor-admissions: {in_flight} in flight"));
        }
        pending.extend(self.settle_shared_host(Some(deadline)).await);
        let unsettled_drains = self.registry.prune_settled_drains();
        if unsettled_drains > 0 {
            pending.push(format!("actor-drains: {unsettled_drains} unsettled"));
        }
        let report = close_report(pending);
        if report.cleanup_confirmed {
            self.release_authority_slot();
        }
        self.authority.retain_close_report(&report);
        Ok(report)
    }

    /// Free the service-wide established-owner slot for THIS authority, at
    /// most once.
    fn release_authority_slot(&self) {
        if self.authority.claim_slot_release() {
            self.core.release_host_authority();
        }
    }

    /// The ONE manager + `LocalSet` settlement shared by [`Self::close`] and
    /// [`Self::close_before`]; returns the pending entries that keep the
    /// cleanup unconfirmed.
    ///
    /// Order: freeze the shared `LocalSet` and settle it first, then shut the
    /// manager down. A live or panicking `LocalSet` thread is never a clean
    /// cleanup (a thread that panicked also reports `thread_alive == false`), so
    /// the manager shutdown behind it is not attempted — a shutdown behind a
    /// full `LocalSet` queue would block instead of settling. `None` keeps the
    /// standalone close's existing unbounded settle (the bridge's own join
    /// budget and the manager's per-session shutdown timeout stay the only
    /// policies); `Some(deadline)` is the native close's outer deadline.
    async fn settle_shared_host(&self, deadline: Option<Instant>) -> Vec<String> {
        let mut pending: Vec<String> = Vec::new();
        let host = self.runtime();
        let shutdown = match deadline {
            Some(deadline) if Instant::now() >= deadline => None,
            Some(deadline) => {
                tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), host.shutdown())
                    .await
                    .ok()
            }
            None => Some(host.shutdown().await),
        };
        match shutdown {
            Some(Ok(())) => {}
            Some(Err(err)) => pending.push(format!("host-shutdown: {err}")),
            None => pending.push("host-shutdown-deadline".to_string()),
        }
        pending
    }

    async fn sorted_sessions(&self) -> CoreResult<Vec<RegistryHostSession>> {
        let mut sessions = self.runtime().list_sessions().await.map_err(host_err)?;
        sessions.sort_by_key(|a| a.id.to_string());
        Ok(sessions)
    }

    /// Session list/get row: the Host row plus the Actor pair this authority
    /// indexes for it — the live admitted context first, the retired tombstone
    /// second — so a cached or native read never turns an Actor session into a
    /// provider-only session.
    ///
    /// # Errors
    /// Returns `internal` when a stored id fails its generated pattern check.
    fn session_response_wire(
        &self,
        session: &RegistryHostSession,
    ) -> CoreResult<NexusAgentHostSessionResponse> {
        let (actor_ref, viewpoint) = self.registry.echo_actor_pair_for_session(&session.id)?;
        Ok(NexusAgentHostSessionResponse {
            session_id: session.id.to_string(),
            provider_id: session.provider_id.to_string(),
            state: format!("{:?}", session.state),
            active_op_id: session
                .active_op_id
                .as_ref()
                .map(std::string::ToString::to_string),
            model: None,
            actor_ref,
            viewpoint,
        })
    }

    fn admitted_actor(actor_ref: &NexusActorRef) -> AdmittedActor {
        match actor_ref {
            NexusActorRef::CreatorActorRef { creator_id, .. } => AdmittedActor::Creator {
                creator_id: creator_id.to_string(),
            },
            NexusActorRef::CharacterActorRef { character_id, .. } => AdmittedActor::Character {
                character_id: character_id.to_string(),
            },
        }
    }

    fn host_create_request(
        request: &CreateSessionRequest,
        canonical_cwd: &std::path::Path,
        owner_workspace_root: &std::path::Path,
        owner_creator_id: &str,
    ) -> HostCreateRequest {
        HostCreateRequest {
            provider_id: ProviderId::new(&request.provider_id),
            cwd: canonical_cwd.to_path_buf(),
            model: request.model.clone(),
            mode: request.mode.clone(),
            mcp_servers: vec![],
            metadata: serde_json::Value::Null,
            owner: SessionOwner {
                creator_id: owner_creator_id.to_string(),
                workspace_root: owner_workspace_root.to_path_buf(),
                orchestration_run_id: None,
            },
        }
    }

    /// Rebuild prompt text for an Actor session from the re-admitted context:
    /// the admitted view plus, for a Character, the admitted Character's
    /// SOUL/Memory mind projection in the reserved mind slots.
    async fn assemble_admitted_prompt(
        &self,
        principal: &Principal,
        ctx: &crate::actors::AdmittedActorContext,
        user_prompt: String,
    ) -> CoreResult<String> {
        let creator_id = principal.creator_id();
        let pool = self.core.inner.pool.clone();
        let view = CharacterViewInput::from_entries(ctx.view.items.clone());
        let actor = match &ctx.actor {
            AdmittedActor::Character { character_id } => {
                let binding_id = ctx.binding_id.as_deref().ok_or_else(|| {
                    invalid(
                        "binding_id",
                        "Character host launch requires an active binding",
                    )
                })?;
                let mind = CoreCharacterMind::new(pool.clone(), self.core.memory_port()?)
                    .projection_with_tom(
                        principal,
                        creator_id,
                        character_id,
                        &ctx.world_id,
                        binding_id,
                    )
                    .await?;
                MomentActorContext::character_with_mind(view, mind)
            }
            AdmittedActor::Creator { .. } => MomentActorContext::creator_with_view(view),
        };
        let mut request = MomentRequest::new(Stage0Assembly {
            user_prompt,
            ..Stage0Assembly::default()
        })
        .with_world(ctx.world_id.clone())
        .with_actor(actor)
        .with_max_tokens(DEFAULT_WORLD_CONTEXT_TOKEN_BUDGET);
        if let Some(branch) = ctx.branch_id.clone() {
            request = request.with_branch(branch);
        }
        if let Some(event) = ctx.event_id.clone() {
            request = request.with_event(event);
        }
        let narrative = SqliteNarrativeGateway::new(pool.clone());
        let view_scope = self
            .core
            .actor_view_read_scope(
                principal,
                &ctx.actor,
                &ctx.world_id,
                ctx.binding_id.as_deref(),
            )
            .await?;
        let kb = SpokeBackedKbStore::new(pool.clone(), view_scope);
        let assembled = assemble_moment(&request, &narrative, &kb).await;
        Ok(assembled.to_full_context())
    }
}

fn internal(category: impl Into<String>) -> CoreError {
    CoreError::Internal {
        category: category.into(),
    }
}

/// The NOT-FOUND refusal of an operation this authority did not record (or
/// recorded for another owner): one shape, so a foreign id and a missing one
/// stay indistinguishable.
fn operation_not_found(operation_id: &HostOperationId) -> CoreError {
    CoreError::NotFound {
        resource: format!("operation {operation_id}"),
    }
}

/// Whether a cancel refusal is the `not_supported` capability refusal — a
/// provider (DSH) that cannot cancel at all, which is not a quiesce failure.
fn is_unsupported_cancellation(err: &CoreError) -> bool {
    matches!(err, CoreError::Coded { code, .. } if code == "not_supported")
}

/// Whether a cancel refusal is an operation whose session already left the
/// manager: nothing is left to cancel there, so the quiesce is not incomplete.
const fn is_missing_session(err: &CoreError) -> bool {
    matches!(err, CoreError::NotFound { .. })
}

/// Whether a cancel refusal is the `409 actor_operation_finished` phase race —
/// the operation finalized between the caller's nonterminal snapshot and the
/// cancel latch. Its recorded terminal is already its truth, so nothing is left
/// to cancel and the teardown is not incomplete.
fn is_finished_operation(err: &CoreError) -> bool {
    matches!(err, CoreError::ActorConflict { code, .. } if code == "actor_operation_finished")
}

/// The one `CoreCloseReport` shape every close path shares: a report only
/// claims a confirmed cleanup when it has no pending entries. Releasing the
/// established-owner slot stays with the caller, so the Actor-only quiesce can
/// report Actor-side settlement without touching the Host lifetime.
fn close_report(pending: Vec<String>) -> CoreCloseReport {
    if pending.is_empty() {
        CoreCloseReport {
            state: CoreCloseReportState::Closed,
            cleanup_confirmed: true,
            pending_operations: vec![],
            reason: None,
        }
    } else {
        CoreCloseReport {
            state: CoreCloseReportState::Interrupted,
            cleanup_confirmed: false,
            pending_operations: pending,
            reason: None,
        }
    }
}

/// Map one provider-port wire error onto the core taxonomy.
///
/// The bounded observation reader is the only wire-typed component the
/// authority calls; its failures are transport-shaped (a concurrent pull or a
/// lost stream slot), so the taxonomy keeps `busy`/`not_found` and reports
/// anything else as an internal host-port failure.
fn port_err(err: nexus_contracts::CoreError) -> CoreError {
    match err.code {
        nexus_contracts::CoreErrorCode::NotFound => CoreError::NotFound {
            resource: err.message,
        },
        nexus_contracts::CoreErrorCode::Busy => CoreError::Busy,
        code => CoreError::Internal {
            category: format!("agent_host_port: {code:?}: {}", err.message),
        },
    }
}

/// The verified admitted workspace root every session must stay inside.
///
/// With the execution edge the engine-owner admission pins the Creator
/// workspace ONCE at open; a session without that pin is refused instead of
/// falling back to the Nexus root. Without the edge there is no admission pin,
/// so the Host's own Nexus root is the boundary.
#[cfg(feature = "execution")]
fn admitted_workspace_root(core: &CoreService) -> CoreResult<PathBuf> {
    let Some(pin) = core.admission_creative_root() else {
        return Err(invalid(
            "cwd",
            "a session requires an admitted workspace root",
        ));
    };
    let resolved = validate_workspace_path(pin)
        .map_err(|_| invalid("cwd", "the admitted workspace root is no longer resolvable"))?;
    if resolved.as_path() != pin {
        return Err(invalid(
            "cwd",
            "the admitted workspace root no longer resolves to itself",
        ));
    }
    Ok(resolved)
}

#[cfg(not(feature = "execution"))]
fn admitted_workspace_root(core: &CoreService) -> CoreResult<PathBuf> {
    validate_workspace_path(&core.inner.nexus_home).map_err(|e| invalid("cwd", e.to_string()))
}

/// Validate the session cwd against the admitted workspace root and return
/// `(canonical_cwd, owner_workspace_root)`.
fn session_cwd(
    request: &CreateSessionRequest,
    core: &CoreService,
) -> CoreResult<(PathBuf, PathBuf)> {
    let root = admitted_workspace_root(core)?;
    let cwd = match request.cwd.as_ref() {
        None => root.clone(),
        Some(cwd) => {
            let canonical = validate_workspace_path(std::path::Path::new(cwd))
                .map_err(|e| invalid("cwd", e.to_string()))?;
            if !canonical.starts_with(&root) {
                return Err(invalid(
                    "cwd",
                    "a session cwd must be inside the admitted workspace root",
                ));
            }
            canonical
        }
    };
    Ok((cwd, root))
}

/// The session cwd for a Character Actor create: the admission's own
/// creative-root pin, never a second root authority.
///
/// The pin is the canonical root the engine-owner admission resolved ONCE at
/// open from the selected workspace's `meta.json` (§A2: no second
/// selected-metadata read). An omitted `cwd` uses that pin, and an explicit
/// `cwd` is accepted only when its canonical form — symlink aliases included —
/// is exactly equal to it. A descendant, a foreign or Nexus root, the user
/// home, an unresolvable explicit path, a pin that is absent or was removed
/// after open, and a pin whose pathname no longer RE-RESOLVES to itself (the
/// admitted directory renamed and its old pathname left as a symlink to
/// another directory) are all `invalid_input` on `cwd`, refused here, before
/// any Host, provider or memory effect.
///
/// The pin is canonical by construction, so re-resolving it must reproduce the
/// SAME path: re-resolving it and then comparing the request against that
/// result instead of against the stored pin is exactly how a retargeted
/// pathname would silently move the admitted root (D11/A2 keep the admitted
/// root the sole exact-match authority). The refusal never echoes the admitted
/// root's absolute path.
///
/// Compiled only with the `execution` edge that produces the pin: without it
/// the admission pins nothing, so the same refusal is the only honest answer
/// and `provider-host` still compiles on its own.
#[cfg(feature = "execution")]
fn character_session_cwd(
    request: &CreateSessionRequest,
    core: &CoreService,
) -> CoreResult<PathBuf> {
    let Some(pin) = core.admission_creative_root() else {
        return Err(invalid(
            "cwd",
            "a Character session requires an admitted creative root",
        ));
    };
    let resolved = validate_workspace_path(pin)
        .map_err(|_| invalid("cwd", "the admitted creative root is no longer resolvable"))?;
    if resolved.as_path() != pin {
        return Err(invalid(
            "cwd",
            "the admitted creative root no longer resolves to itself",
        ));
    }
    let Some(cwd) = request.cwd.as_ref() else {
        return Ok(resolved);
    };
    let canonical = validate_workspace_path(std::path::Path::new(cwd))
        .map_err(|e| invalid("cwd", e.to_string()))?;
    if canonical == resolved {
        return Ok(canonical);
    }
    Err(invalid(
        "cwd",
        "a Character session cwd must be the admitted creative root",
    ))
}

/// Character-root pin without the `execution` edge: this admission holds no
/// admitted creative root, so the create is refused rather than falling back
/// to a caller-supplied or default root.
#[cfg(not(feature = "execution"))]
fn character_session_cwd(
    _request: &CreateSessionRequest,
    _core: &CoreService,
) -> CoreResult<PathBuf> {
    Err(invalid(
        "cwd",
        "a Character session requires an admitted creative root",
    ))
}

const fn session_wire(
    session_id: String,
    provider_id: String,
    state: String,
    active_op_id: Option<String>,
    model: Option<String>,
    actor_ref: Option<
        nexus_contracts::generated::daemon_api::agent_host::session_response::NexusActorRef,
    >,
    viewpoint: Option<
        nexus_contracts::generated::daemon_api::agent_host::session_response::NexusSessionViewpoint,
    >,
) -> SessionResponse {
    SessionResponse {
        session_id,
        provider_id,
        state,
        active_op_id,
        model,
        actor_ref,
        viewpoint,
    }
}

/// Whether a broadcast event of the SAME Host belongs to this operation.
///
/// The manager broadcasts one session's events to every subscriber, so the
/// observation source is selected down to the exact `(session_id,
/// operation_id)` pair (technical contract §5) before the bounded reader ever
/// sees it: an unrelated operation or session event is dropped by the filter,
/// never deferred into the reader's pending window.
fn observation_matches(
    event: &HostEvent,
    session_id: &HostSessionId,
    operation_id: &HostOperationId,
) -> bool {
    let session_id = session_id.to_string();
    let operation_id = operation_id.to_string();
    event_operation_id(event).map_or_else(
        || event_session_id(event) == Some(session_id.as_str()),
        |event_operation| event_operation == operation_id,
    )
}

/// The operation an event belongs to, when it carries one.
#[allow(clippy::match_same_arms)]
fn event_operation_id(event: &HostEvent) -> Option<&str> {
    match event {
        HostEvent::OpStarted(event) => Some(&event.op_id),
        HostEvent::ThoughtDelta(event) => Some(&event.op_id),
        HostEvent::MessageDelta(event) => Some(&event.op_id),
        HostEvent::ToolCall(event) => Some(&event.op_id),
        HostEvent::ToolCallUpdate(event) => Some(&event.op_id),
        HostEvent::PlanUpdate(event) => Some(&event.op_id),
        HostEvent::OpFinished(event) => Some(&event.op_id),
        HostEvent::OpFailed(event) => Some(&event.op_id),
        HostEvent::SessionCreated(_) | HostEvent::SessionStopped(_) | HostEvent::Status(_) => None,
    }
}

/// The session an event is scoped to, when it carries one.
#[allow(clippy::match_same_arms)]
fn event_session_id(event: &HostEvent) -> Option<&str> {
    match event {
        HostEvent::SessionCreated(event) => Some(&event.session_id),
        HostEvent::SessionStopped(event) => Some(&event.session_id),
        HostEvent::Status(event) => event.session_id.as_deref(),
        HostEvent::OpStarted(_)
        | HostEvent::ThoughtDelta(_)
        | HostEvent::MessageDelta(_)
        | HostEvent::ToolCall(_)
        | HostEvent::ToolCallUpdate(_)
        | HostEvent::PlanUpdate(_)
        | HostEvent::OpFinished(_)
        | HostEvent::OpFailed(_) => None,
    }
}

/// The observation source for one operation: the SAME Host's event broadcast,
/// selected to this exact `(session_id, operation_id)` pair.
///
/// A broadcast receiver lag or the loss of the broadcaster reaches the reader
/// as a source error / end, which the reader (in observation mode) reports as
/// the typed `lagging` resync gap — never as an EOF that a consumer could read
/// as a terminal. Nothing here reads the operation's own exec stream: that
/// stream stays the authority's drain, so observation and settlement are
/// independent.
fn observation_stream(
    receiver: tokio::sync::broadcast::Receiver<HostEvent>,
    session_id: HostSessionId,
    operation_id: HostOperationId,
) -> HostEventStream {
    Box::pin(futures_util::stream::unfold(
        (receiver, session_id, operation_id),
        |(mut receiver, session_id, operation_id)| async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => {
                        if observation_matches(&event, &session_id, &operation_id) {
                            return Some((Ok(event), (receiver, session_id, operation_id)));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        return Some((
                            Err(HostError::internal("host event observation lagged")),
                            (receiver, session_id, operation_id),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    ))
}

/// Server-owned drain for a Character operation: the admitted knowledge
/// context is held until settlement — its Character activity lease and its
/// World/Character shared knowledge leases (durable §4.3) — and released at the
/// FIRST matching terminal/fault (technical contract §5), never after unrelated
/// trailing producer events.
async fn drain_character_operation(
    registry: ActorSessionRegistry,
    mut stream: impl futures_util::Stream<Item = HostResult<HostEvent>> + Unpin,
    snapshot: CharacterOperationSnapshot,
    fenced: Option<crate::actor_knowledge::AdmittedKnowledgeContext>,
) {
    use futures_util::StreamExt;
    let terminal = loop {
        match stream.next().await {
            Some(Ok(event)) => {
                if let Some(terminal) =
                    character_terminal_for(&event, &snapshot.session_id, &snapshot.operation_id)
                {
                    break terminal;
                }
            }
            Some(Err(_)) | None => break CharacterTerminal::Fault,
        }
    };
    let cancel_won_the_race = registry.begin_operation_finalizing(&snapshot.operation_id);
    let (run_status, finish_reason) = character_terminal_outcome(&terminal, cancel_won_the_race);
    registry.settle_operation_terminal(&snapshot.operation_id, run_status, finish_reason);
    drop(fenced);
}

/// Server-owned drain for non-capture operations; events are broadcast by the
/// `HostManager`, draining drives the state machine. An indexed Actor session's
/// admitted knowledge context stays held for the whole stream.
async fn drain_plain(
    mut stream: impl futures_util::Stream<Item = HostResult<HostEvent>> + Unpin,
    _fenced: Option<crate::actor_knowledge::AdmittedKnowledgeContext>,
) {
    use futures_util::StreamExt;
    while let Some(_result) = stream.next().await {}
}

impl ActorSessionKey {
    fn for_context(
        provider_id: &str,
        cwd: &std::path::Path,
        model: Option<String>,
        mode: Option<String>,
        ctx: &crate::actors::AdmittedActorContext,
        knowledge: crate::actor_knowledge::ActorKnowledgeIdentity,
    ) -> CoreResult<Self> {
        crate::actor_sessions::ActorSessionRegistry::key_for(
            provider_id,
            cwd,
            model,
            mode,
            ctx,
            knowledge,
        )
    }
}

/// Maximum events the port may hold undelivered for one operation.
pub const MAX_PENDING_MESSAGES_PER_OP: usize = 64;
/// Maximum wire bytes the port may hold undelivered for one operation.
pub const MAX_PENDING_BYTES_PER_OP: usize = 1024 * 1024;
/// Maximum wire bytes of a single event.
pub const MAX_EVENT_BYTES: usize = 256 * 1024;
/// Maximum wire bytes emitted for one operation before it is cut off.
pub const MAX_EMITTED_BYTES_PER_OP: usize = 4 * 1024 * 1024;
const MAX_EVENTS_PER_BATCH: u32 = 16;
const MAX_BYTES_PER_BATCH: u32 = 256 * 1024;

/// Map a retained host error onto the wire error taxonomy.
#[must_use]
pub fn host_error_to_core_error(err: &HostError) -> WireCoreError {
    let (code, http_status) = match err {
        HostError::ProviderUnavailable { .. } => (CoreErrorCode::NotFound, 404),
        HostError::PolicyDenied { .. } | HostError::OwnerWorkspaceMismatch { .. } => {
            (CoreErrorCode::Forbidden, 403)
        }
        HostError::OperationCancelled { .. } => (CoreErrorCode::Interrupted, 503),
        HostError::OperationTimeout { .. } | HostError::CleanupUnconfirmed { .. } => {
            (CoreErrorCode::Busy, 503)
        }
        HostError::CapabilityUnsupported { .. } => (CoreErrorCode::NotSupported, 400),
        HostError::LaunchFailed { .. }
        | HostError::ProviderProtocolError { .. }
        | HostError::InternalHostError { .. } => (CoreErrorCode::Internal, 500),
    };
    WireCoreError {
        code,
        message: err.to_string(),
        details: serde_json::Map::default(),
        http_status: Some(http_status),
    }
}

/// Wire spelling of a retained [`ProtocolKind`].
#[must_use]
pub fn protocol_kind_wire(kind: ProtocolKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Wire status of `op_id`, derived from its owning session's state.
#[must_use]
pub fn operation_status_wire(state: &SessionState, op_id: &HostOperationId) -> &'static str {
    match state {
        SessionState::Busy(current) if current == op_id => "running",
        SessionState::Cancelling(current) if current == op_id => "cancelling",
        SessionState::ErrorTerminal | SessionState::ErrorRecoverable => "failed",
        SessionState::Stopped | SessionState::Ready => "completed",
        SessionState::Created | SessionState::Starting | SessionState::Stopping => "pending",
        SessionState::Busy(_) | SessionState::Cancelling(_) => "unknown",
    }
}

/// Operation status for a session that may carry more than one live
/// operation: any live id on a busy/cancelling session is `running` /
/// `cancelling`, not only the single id carried by [`SessionState`].
#[must_use]
pub fn operation_status_for_session(
    session: &RegistryHostSession,
    op_id: &HostOperationId,
) -> &'static str {
    match &session.state {
        SessionState::Busy(_) if session.has_active_op(op_id) => "running",
        SessionState::Cancelling(_) if session.has_active_op(op_id) => "cancelling",
        _ => operation_status_wire(&session.state, op_id),
    }
}

struct PendingItem {
    wire: NexusProviderHostEvent,
    bytes: usize,
    terminal: bool,
}

#[derive(Default)]
struct PullState {
    pending: VecDeque<PendingItem>,
    pending_bytes: usize,
    emitted_bytes: usize,
    terminal_pending: bool,
    terminal_delivered: bool,
    /// A latched stream fault (for example own-stream EOF before terminal)
    /// that keeps reporting the typed gap instead of clean completion.
    gap: Option<ProviderEventBatchGapReason>,
}

impl PullState {
    fn defer(&mut self, wire: NexusProviderHostEvent, bytes: usize, terminal: bool) -> bool {
        if self.emitted_bytes + self.pending_bytes + bytes > MAX_EMITTED_BYTES_PER_OP
            || self.pending.len() >= MAX_PENDING_MESSAGES_PER_OP
            || self.pending_bytes + bytes > MAX_PENDING_BYTES_PER_OP
        {
            return false;
        }
        self.pending.push_back(PendingItem {
            wire,
            bytes,
            terminal,
        });
        self.pending_bytes += bytes;
        if terminal {
            self.terminal_pending = true;
        }
        true
    }
}

struct PullGuard<'a> {
    flag: &'a AtomicBool,
}

impl Drop for PullGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

struct StreamRestore {
    slot: Arc<AsyncMutex<Option<HostEventStream>>>,
    stream: Option<HostEventStream>,
}

impl StreamRestore {
    fn new(slot: Arc<AsyncMutex<Option<HostEventStream>>>) -> Self {
        Self { slot, stream: None }
    }

    async fn acquire(&mut self) {
        let mut guard = self.slot.lock().await;
        self.stream = guard.take();
    }
}

impl Drop for StreamRestore {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            if let Ok(mut guard) = self.slot.try_lock() {
                if guard.is_none() {
                    *guard = Some(stream);
                }
            }
        }
    }
}

enum PullStage {
    Batch(ProviderEventBatch),
    Continue,
}

/// Bounded stream-only pull reader over retained wire host events.
pub struct ProviderEventReader {
    pull_in_flight: AtomicBool,
    terminal_seen: AtomicBool,
    stream_slot: Arc<AsyncMutex<Option<HostEventStream>>>,
    pull_state: AsyncMutex<PullState>,
    observation: bool,
}

impl ProviderEventReader {
    /// Reader over an operation's own exec stream.
    #[must_use]
    pub fn new(stream: HostEventStream) -> Self {
        Self::with_source(stream, false)
    }

    /// Reader over an observation source (broadcast selected to one operation).
    #[must_use]
    pub fn observe(stream: HostEventStream) -> Self {
        Self::with_source(stream, true)
    }

    /// Whether this reader has delivered the operation's terminal event.
    #[must_use]
    pub fn terminal_seen(&self) -> bool {
        self.terminal_seen.load(Ordering::Acquire)
    }

    fn with_source(stream: HostEventStream, observation: bool) -> Self {
        Self {
            pull_in_flight: AtomicBool::new(false),
            terminal_seen: AtomicBool::new(false),
            stream_slot: Arc::new(AsyncMutex::new(Some(stream))),
            pull_state: AsyncMutex::new(PullState::default()),
            observation,
        }
    }

    /// Drain one bounded batch.
    ///
    /// # Errors
    ///
    /// Returns `busy` on a concurrent pull, the mapped host error on an
    /// own-stream source error, and `internal` when the stream slot is empty.
    pub async fn next(
        &self,
        operation_id: String,
        max_events: u32,
        max_bytes: u32,
    ) -> ProviderResult<nexus_contracts::ProviderEventBatch> {
        let cap_events = max_events.min(MAX_EVENTS_PER_BATCH);
        let cap_bytes = max_bytes.min(MAX_BYTES_PER_BATCH);
        if self.terminal_seen.load(Ordering::Acquire) {
            return Ok(nexus_contracts::ProviderEventBatch {
                operation_id,
                events: vec![],
                has_more: false,
                gap: None,
            });
        }
        if self
            .pull_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(WireCoreError {
                code: CoreErrorCode::Busy,
                message: format!("pull already in flight for operation {operation_id}"),
                details: serde_json::Map::default(),
                http_status: Some(503),
            });
        }
        let _pull = PullGuard {
            flag: &self.pull_in_flight,
        };
        let mut restore = StreamRestore::new(Arc::clone(&self.stream_slot));
        restore.acquire().await;
        if let Some(stream) = restore.stream.as_mut() {
            self.pull_events(&operation_id, stream, cap_events, cap_bytes)
                .await
        } else {
            Err(WireCoreError {
                code: CoreErrorCode::Internal,
                message: format!("operation {operation_id} stream unavailable"),
                details: serde_json::Map::default(),
                http_status: Some(500),
            })
        }
    }

    async fn pull_events(
        &self,
        operation_id: &str,
        stream: &mut HostEventStream,
        cap_events: u32,
        cap_bytes: u32,
    ) -> ProviderResult<nexus_contracts::ProviderEventBatch> {
        let mut events: Vec<NexusProviderHostEvent> = Vec::new();
        let mut used_bytes = 0usize;
        if let PullStage::Batch(batch) = self
            .drain_pending(
                operation_id,
                &mut events,
                &mut used_bytes,
                cap_events,
                cap_bytes,
            )
            .await
        {
            return Ok(batch);
        }
        if let PullStage::Batch(batch) = self
            .pull_stream_events(
                operation_id,
                stream,
                &mut events,
                &mut used_bytes,
                cap_events,
                cap_bytes,
            )
            .await?
        {
            return Ok(batch);
        }
        let has_more = !self.terminal_seen.load(Ordering::Acquire);
        Ok(nexus_contracts::ProviderEventBatch {
            operation_id: operation_id.to_string(),
            events,
            has_more,
            gap: None,
        })
    }

    async fn drain_pending(
        &self,
        operation_id: &str,
        events: &mut Vec<NexusProviderHostEvent>,
        used_bytes: &mut usize,
        cap_events: u32,
        cap_bytes: u32,
    ) -> PullStage {
        let mut state = self.pull_state.lock().await;
        if let Some(reason) = state.gap {
            let has_more =
                reason == ProviderEventBatchGapReason::Oversized && !state.terminal_delivered;
            return PullStage::Batch(nexus_contracts::ProviderEventBatch {
                operation_id: operation_id.to_string(),
                events: std::mem::take(events),
                has_more,
                gap: Some(gap(operation_id, reason)),
            });
        }
        while events.len() < cap_events as usize {
            let Some(front) = state.pending.front() else {
                break;
            };
            if front.bytes > cap_bytes as usize {
                state.gap = Some(ProviderEventBatchGapReason::Oversized);
                let has_more = !state.terminal_delivered;
                return PullStage::Batch(nexus_contracts::ProviderEventBatch {
                    operation_id: operation_id.to_string(),
                    events: std::mem::take(events),
                    has_more,
                    gap: Some(oversized_gap(operation_id)),
                });
            }
            if *used_bytes + front.bytes > cap_bytes as usize {
                break;
            }
            let item = state.pending.pop_front().expect("pending front");
            state.pending_bytes -= item.bytes;
            *used_bytes += item.bytes;
            state.emitted_bytes += item.bytes;
            if item.terminal {
                state.terminal_delivered = true;
            }
            events.push(item.wire);
            if item.terminal {
                break;
            }
        }
        if state.terminal_delivered {
            self.terminal_seen.store(true, Ordering::Release);
            return PullStage::Batch(nexus_contracts::ProviderEventBatch {
                operation_id: operation_id.to_string(),
                events: std::mem::take(events),
                has_more: false,
                gap: None,
            });
        }
        if state.terminal_pending {
            return PullStage::Batch(nexus_contracts::ProviderEventBatch {
                operation_id: operation_id.to_string(),
                events: std::mem::take(events),
                has_more: true,
                gap: None,
            });
        }
        drop(state);
        PullStage::Continue
    }

    async fn pull_stream_events(
        &self,
        operation_id: &str,
        stream: &mut HostEventStream,
        events: &mut Vec<NexusProviderHostEvent>,
        used_bytes: &mut usize,
        cap_events: u32,
        cap_bytes: u32,
    ) -> ProviderResult<PullStage> {
        while events.len() < cap_events as usize && *used_bytes < cap_bytes as usize {
            match stream.next().await {
                Some(Ok(event)) => {
                    let wire = wire_to_batch_event(&event)?;
                    let size = serde_json::to_vec(&wire).map_or(0, |bytes| bytes.len());
                    let terminal = is_terminal(&event);
                    if size > MAX_EVENT_BYTES || size > cap_bytes as usize {
                        self.pull_state.lock().await.gap =
                            Some(ProviderEventBatchGapReason::Oversized);
                        return Ok(PullStage::Batch(nexus_contracts::ProviderEventBatch {
                            operation_id: operation_id.to_string(),
                            events: std::mem::take(events),
                            has_more: true,
                            gap: Some(oversized_gap(operation_id)),
                        }));
                    }
                    if *used_bytes + size <= cap_bytes as usize {
                        {
                            let mut state = self.pull_state.lock().await;
                            state.emitted_bytes += size;
                            if terminal {
                                state.terminal_delivered = true;
                            }
                        }
                        *used_bytes += size;
                        events.push(wire);
                        if terminal {
                            self.terminal_seen.store(true, Ordering::Release);
                            break;
                        }
                        continue;
                    }
                    let deferred = {
                        let mut state = self.pull_state.lock().await;
                        let deferred = state.defer(wire, size, terminal);
                        if !deferred {
                            state.gap = Some(ProviderEventBatchGapReason::Oversized);
                        }
                        deferred
                    };
                    if !deferred {
                        return Ok(PullStage::Batch(nexus_contracts::ProviderEventBatch {
                            operation_id: operation_id.to_string(),
                            events: std::mem::take(events),
                            has_more: true,
                            gap: Some(oversized_gap(operation_id)),
                        }));
                    }
                    break;
                }
                Some(Err(err)) => {
                    if self.observation {
                        return Ok(PullStage::Batch(
                            self.lost_source(operation_id, events).await,
                        ));
                    }
                    return Err(host_error_to_core_error(&err));
                }
                None => {
                    if self.observation {
                        return Ok(PullStage::Batch(
                            self.lost_source(operation_id, events).await,
                        ));
                    }
                    let mut state = self.pull_state.lock().await;
                    if !state.pending.is_empty() {
                        return Ok(PullStage::Batch(nexus_contracts::ProviderEventBatch {
                            operation_id: operation_id.to_string(),
                            events: std::mem::take(events),
                            has_more: true,
                            gap: None,
                        }));
                    }
                    // An own stream that ends before its single terminal is
                    // a stream fault, never a clean completion: latch the
                    // typed `interrupted` gap so later pulls keep reporting
                    // it instead of fabricating terminal delivery.
                    state.gap = Some(ProviderEventBatchGapReason::Interrupted);
                    drop(state);
                    return Ok(PullStage::Batch(nexus_contracts::ProviderEventBatch {
                        operation_id: operation_id.to_string(),
                        events: std::mem::take(events),
                        has_more: false,
                        gap: Some(gap(operation_id, ProviderEventBatchGapReason::Interrupted)),
                    }));
                }
            }
        }
        Ok(PullStage::Continue)
    }

    async fn lost_source(
        &self,
        operation_id: &str,
        events: &mut Vec<NexusProviderHostEvent>,
    ) -> nexus_contracts::ProviderEventBatch {
        self.pull_state.lock().await.gap = Some(ProviderEventBatchGapReason::Lagging);
        nexus_contracts::ProviderEventBatch {
            operation_id: operation_id.to_string(),
            events: std::mem::take(events),
            has_more: false,
            gap: Some(gap(operation_id, ProviderEventBatchGapReason::Lagging)),
        }
    }
}

fn oversized_gap(operation_id: &str) -> ProviderEventBatchGap {
    gap(operation_id, ProviderEventBatchGapReason::Oversized)
}

fn gap(operation_id: &str, reason: ProviderEventBatchGapReason) -> ProviderEventBatchGap {
    ProviderEventBatchGap {
        reason,
        operation_id: Some(operation_id.to_string()),
        resync_required: true,
        inspect_url: format!("native://provider/events/{operation_id}"),
    }
}

fn wire_to_batch_event(event: &HostEvent) -> ProviderResult<NexusProviderHostEvent> {
    let value = serde_json::to_value(event).map_err(|e| WireCoreError {
        code: CoreErrorCode::Internal,
        message: format!("host_event_batch_serialize: {e}"),
        details: serde_json::Map::default(),
        http_status: Some(500),
    })?;
    serde_json::from_value(value).map_err(|e| WireCoreError {
        code: CoreErrorCode::SchemaMismatch,
        message: format!("host_event_batch_wire: {e}"),
        details: serde_json::Map::default(),
        http_status: Some(409),
    })
}

const fn is_terminal(event: &HostEvent) -> bool {
    matches!(
        event,
        HostEvent::OpFinished(_) | HostEvent::OpFailed(_) | HostEvent::SessionStopped(_)
    )
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    /// Restores `PATH` and `DSH_RUNTIME_BIN` to their exact prior state on drop,
    /// absence included, so a failed assertion cannot leak env into another test.
    #[cfg(unix)]
    struct EnvRestore {
        path: Option<std::ffi::OsString>,
        dsh_runtime_bin: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl EnvRestore {
        fn capture() -> Self {
            Self {
                path: std::env::var_os("PATH"),
                dsh_runtime_bin: std::env::var_os("DSH_RUNTIME_BIN"),
            }
        }
    }

    #[cfg(unix)]
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (name, value) in [
                ("PATH", self.path.take()),
                ("DSH_RUNTIME_BIN", self.dsh_runtime_bin.take()),
            ] {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// `EnvRestore` must put both variables back exactly — present value or
    /// absence — even when the guarded scope ends through a panic.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn env_restore_restores_present_and_absent_values_on_drop_and_unwind() {
        use std::ffi::OsString;

        let _outer = EnvRestore::capture();
        let present_path = OsString::from("/tmp/env-restore-present-path");
        let present_dsh = OsString::from("/tmp/env-restore-present-dsh");
        let mutated_path = OsString::from("/tmp/env-restore-mutated-path");
        let mutated_dsh = OsString::from("/tmp/env-restore-mutated-dsh");

        // Present values are restored when the guarded scope drops normally.
        std::env::set_var("PATH", &present_path);
        std::env::set_var("DSH_RUNTIME_BIN", &present_dsh);
        {
            let _inner = EnvRestore::capture();
            std::env::set_var("PATH", &mutated_path);
            std::env::set_var("DSH_RUNTIME_BIN", &mutated_dsh);
        }
        assert_eq!(std::env::var_os("PATH").as_ref(), Some(&present_path));
        assert_eq!(
            std::env::var_os("DSH_RUNTIME_BIN").as_ref(),
            Some(&present_dsh)
        );

        // Absence is restored when the guarded scope drops normally.
        std::env::remove_var("PATH");
        std::env::remove_var("DSH_RUNTIME_BIN");
        {
            let _inner = EnvRestore::capture();
            std::env::set_var("PATH", &mutated_path);
            std::env::set_var("DSH_RUNTIME_BIN", &mutated_dsh);
        }
        assert_eq!(std::env::var_os("PATH"), None);
        assert_eq!(std::env::var_os("DSH_RUNTIME_BIN"), None);

        // Present values are restored when the guarded scope unwinds.
        std::env::set_var("PATH", &present_path);
        std::env::set_var("DSH_RUNTIME_BIN", &present_dsh);
        let unwound = std::panic::catch_unwind(|| {
            let _inner = EnvRestore::capture();
            std::env::set_var("PATH", &mutated_path);
            std::env::set_var("DSH_RUNTIME_BIN", &mutated_dsh);
            panic!("the guarded scope must unwind");
        });
        assert!(unwound.is_err(), "the guarded scope must unwind");
        assert_eq!(std::env::var_os("PATH").as_ref(), Some(&present_path));
        assert_eq!(
            std::env::var_os("DSH_RUNTIME_BIN").as_ref(),
            Some(&present_dsh)
        );

        // Absence is restored when the guarded scope unwinds.
        std::env::remove_var("PATH");
        std::env::remove_var("DSH_RUNTIME_BIN");
        let unwound = std::panic::catch_unwind(|| {
            let _inner = EnvRestore::capture();
            std::env::set_var("PATH", &mutated_path);
            std::env::set_var("DSH_RUNTIME_BIN", &mutated_dsh);
            panic!("the guarded scope must unwind");
        });
        assert!(unwound.is_err(), "the guarded scope must unwind");
        assert_eq!(std::env::var_os("PATH"), None);
        assert_eq!(std::env::var_os("DSH_RUNTIME_BIN"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn repair_scan_lists_a_working_candidate_over_a_stale_enabled_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = dir.path().join("claude");
        std::fs::copy("/bin/sh", &binary).expect("copy executable");
        let binary = std::fs::canonicalize(&binary).expect("canonical binary");

        let mut config = AgentHostConfig::default();
        config.providers.push(crate::host::types::ProviderConfig {
            id: "claude-native".to_string(),
            protocol: "native_cli".to_string(),
            command: Some("/definitely/removed/claude".to_string()),
            args: Vec::new(),
            env: std::collections::HashMap::new(),
            enabled: true,
        });

        let entries = native_scan_entries(&config, &[dir.path().to_path_buf()])
            .await
            .expect("scan entries");
        let entry = entries
            .iter()
            .find(|entry| entry.registry_agent_id.as_deref() == Some("claude-native"))
            .expect("the working PATH binary is listed despite the stale enabled entry");
        assert!(entry.installed);
        assert_eq!(
            entry.launch_command.as_deref(),
            Some(binary.to_string_lossy().as_ref())
        );
        assert_eq!(
            entry.protocol_kind,
            Some(NexusAgentScanEntryProtocolKind::NativeCli)
        );
    }

    fn scan_row_with(
        provider_id: &str,
        command: &str,
        args: &[&str],
        protocol_kind: NexusAgentScanEntryProtocolKind,
        installed: bool,
    ) -> NexusAgentScanEntry {
        NexusAgentScanEntry {
            name: format!("{provider_id} (row)"),
            installed,
            launch_command: Some(command.to_string()),
            launch_args: args.iter().map(ToString::to_string).collect(),
            version: None,
            description: None,
            icon_url: None,
            registry_agent_id: Some(provider_id.to_string()),
            protocol_kind: Some(protocol_kind),
        }
    }

    fn scan_row(provider_id: &str, command: &str, args: &[&str]) -> NexusAgentScanEntry {
        scan_row_with(
            provider_id,
            command,
            args,
            NexusAgentScanEntryProtocolKind::Acp,
            true,
        )
    }

    #[test]
    fn merge_keeps_protocols_apart_and_orders_installed_ahead_of_detection() {
        let detection_native = scan_row_with(
            "omp",
            "omp",
            &[],
            NexusAgentScanEntryProtocolKind::NativeCli,
            false,
        );
        let installed_acp = scan_row_with(
            "omp",
            "/usr/local/bin/omp",
            &[],
            NexusAgentScanEntryProtocolKind::Acp,
            true,
        );

        let merged = merge_scan_entries(vec![detection_native], vec![installed_acp]);

        assert_eq!(merged.len(), 2);
        assert!(merged[0].installed, "installed rows sort before detection");
        let acp = merged
            .iter()
            .find(|entry| {
                matches!(
                    entry.protocol_kind,
                    Some(NexusAgentScanEntryProtocolKind::Acp)
                )
            })
            .expect("ACP registry row survives");
        assert_eq!(acp.launch_command.as_deref(), Some("/usr/local/bin/omp"));
        let native = merged
            .iter()
            .find(|entry| {
                matches!(
                    entry.protocol_kind,
                    Some(NexusAgentScanEntryProtocolKind::NativeCli)
                )
            })
            .expect("detection-only native row survives");
        assert!(!native.installed);
    }

    #[test]
    fn merge_keeps_the_curated_row_over_a_bare_registry_duplicate() {
        let merged = merge_scan_entries(
            vec![scan_row("omp", "/opt/homebrew/bin/omp", &["acp"])],
            vec![
                scan_row("omp", "omp", &[]),
                scan_row("registry-only", "registry-only", &[]),
            ],
        );
        assert_eq!(
            merged.len(),
            2,
            "duplicate provider id collapses to one row"
        );
        assert_eq!(merged[0].registry_agent_id.as_deref(), Some("omp"));
        assert_eq!(merged[0].launch_args, vec!["acp".to_string()]);
        assert_eq!(
            merged[0].launch_command.as_deref(),
            Some("/opt/homebrew/bin/omp")
        );
        assert_eq!(
            merged[1].registry_agent_id.as_deref(),
            Some("registry-only")
        );
    }

    /// A PATH candidate only counts as installed when it is executable: a
    /// bare existing file would save a provider the launcher cannot start.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn path_scan_marks_only_an_executable_dsh_installed() {
        use std::os::unix::fs::PermissionsExt;

        let _env = EnvRestore::capture();

        let dir = tempfile::tempdir().expect("tempdir");
        let empty_path = dir.path().join("empty-path");
        std::fs::create_dir(&empty_path).expect("empty path dir");
        let plain_dir = dir.path().join("plain");
        std::fs::create_dir(&plain_dir).expect("plain dir");
        std::fs::write(plain_dir.join("dsh"), "not executable").expect("plain file");
        let exec_dir = dir.path().join("exec");
        std::fs::create_dir(&exec_dir).expect("exec dir");
        let executable = exec_dir.join("dsh");
        std::fs::copy("/bin/sh", &executable).expect("executable file");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");

        std::env::set_var("PATH", &empty_path);
        let plain = native_scan_entries(&AgentHostConfig::default(), &[plain_dir])
            .await
            .expect("scan entries")
            .into_iter()
            .find(|entry| entry.registry_agent_id.as_deref() == Some("dsh-native"))
            .expect("dsh row");
        assert!(!plain.installed, "non-executable candidate");

        let executable = native_scan_entries(&AgentHostConfig::default(), &[exec_dir])
            .await
            .expect("scan entries")
            .into_iter()
            .find(|entry| entry.registry_agent_id.as_deref() == Some("dsh-native"))
            .expect("dsh row");
        assert!(executable.installed, "executable candidate");
    }

    /// A non-executable file named like a manifest command in the process cwd
    /// must never mark the row installed; an executable under `probe_dirs` does.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn repair_scan_ignores_non_executable_cwd_file_and_finds_probe_dir_executable() {
        use std::os::unix::fs::PermissionsExt;

        struct CwdRestore {
            previous: std::path::PathBuf,
        }
        impl Drop for CwdRestore {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.previous);
            }
        }

        let _env = EnvRestore::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        let empty_path = dir.path().join("empty-path");
        std::fs::create_dir(&empty_path).expect("empty path dir");
        let cwd = dir.path().join("cwd");
        std::fs::create_dir(&cwd).expect("cwd dir");
        std::fs::write(cwd.join("dsh"), "not executable").expect("plain file in cwd");
        let exec_dir = dir.path().join("exec");
        std::fs::create_dir(&exec_dir).expect("exec dir");
        let executable = exec_dir.join("dsh");
        std::fs::copy("/bin/sh", &executable).expect("executable file");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        std::env::set_var("PATH", &empty_path);

        let _cwd = CwdRestore {
            previous: std::env::current_dir().expect("cwd"),
        };
        std::env::set_current_dir(&cwd).expect("chdir to fixture cwd");
        let cwd_only = native_scan_entries(&AgentHostConfig::default(), &[])
            .await
            .expect("scan entries")
            .into_iter()
            .find(|entry| entry.registry_agent_id.as_deref() == Some("dsh-native"))
            .expect("dsh row");
        assert!(
            !cwd_only.installed,
            "a non-executable cwd file must not mark the provider installed"
        );

        let probe_dir = native_scan_entries(&AgentHostConfig::default(), &[exec_dir])
            .await
            .expect("scan entries")
            .into_iter()
            .find(|entry| entry.registry_agent_id.as_deref() == Some("dsh-native"))
            .expect("dsh row");
        assert!(
            probe_dir.installed,
            "an executable under probe_dirs must mark the provider installed"
        );
        assert_eq!(
            cwd_only.description,
            discovery::harness_entry_hint("dsh-native", false)
        );
        assert_eq!(
            probe_dir.description,
            discovery::harness_entry_hint("dsh-native", true)
        );
    }

    #[test]
    fn executable_resolution_applies_pathext_suffixes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let candidate = dir.path().join("tool.cmd");
        let upper = dir.path().join("OTHER.CMD");
        std::fs::write(&candidate, "stub executable").expect("write fixture");
        std::fs::write(&upper, "stub executable").expect("write fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&candidate, &upper] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
        }
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(
            resolve_executable_in_dirs("tool", &dirs, &[".CMD".to_string()]),
            Some(std::fs::canonicalize(&candidate).expect("canonical fixture"))
        );
        assert_eq!(
            resolve_executable_in_dirs("other", &dirs, &[".cmd".to_string()]),
            Some(std::fs::canonicalize(&upper).expect("canonical fixture"))
        );
        assert_eq!(resolve_executable_in_dirs("tool", &dirs, &[]), None);
    }
}

#[cfg(test)]
mod reader_tests {
    use super::*;
    use crate::host::types::{
        FinishReason, OperationFinishedEvent, StatusEvent, StatusLevel, TextDeltaEvent,
    };

    fn stream_of(events: Vec<HostEvent>) -> HostEventStream {
        Box::pin(futures_util::stream::iter(events.into_iter().map(Ok)))
    }

    fn terminal() -> HostEvent {
        HostEvent::OpFinished(OperationFinishedEvent {
            session_id: "sess".to_string(),
            op_id: "op".to_string(),
            reason: FinishReason::EndTurn,
        })
    }

    fn message(text: &str) -> HostEvent {
        HostEvent::MessageDelta(TextDeltaEvent {
            session_id: "sess".to_string(),
            op_id: "op".to_string(),
            text: text.to_string(),
        })
    }

    #[tokio::test]
    async fn oversized_gap_is_sticky_and_never_reports_completion() {
        let huge = message(&"x".repeat(MAX_EVENT_BYTES + 1024));
        let reader = ProviderEventReader::new(stream_of(vec![huge, terminal()]));

        let first = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("oversized pull");
        assert!(first.events.is_empty());
        assert_eq!(
            first.gap.as_ref().map(|gap| gap.reason),
            Some(ProviderEventBatchGapReason::Oversized)
        );
        assert!(first.has_more);

        for _ in 0..2 {
            let again = reader
                .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
                .await
                .expect("pull after gap");
            assert!(again.events.is_empty());
            assert_eq!(
                again.gap.as_ref().map(|gap| gap.reason),
                Some(ProviderEventBatchGapReason::Oversized),
                "the oversized gap is sticky"
            );
            assert!(again.has_more, "no clean completion after loss");
        }
    }

    #[tokio::test]
    async fn event_larger_than_caller_budget_is_an_oversized_gap() {
        let big = message(&"y".repeat(8 * 1024));
        let reader = ProviderEventReader::new(stream_of(vec![big, terminal()]));

        let first = reader
            .next("op".to_string(), 16, 1024)
            .await
            .expect("bounded pull");
        assert!(
            first.events.is_empty(),
            "an over-budget event is not delivered within the caller budget"
        );
        let gap = first
            .gap
            .expect("an over-budget event must report an oversized gap");
        assert_eq!(gap.reason, ProviderEventBatchGapReason::Oversized);
        assert!(first.has_more);

        let second = reader
            .next("op".to_string(), 16, 1024)
            .await
            .expect("repeated pull");
        assert!(second.events.is_empty());
        assert_eq!(
            second.gap.map(|gap| gap.reason),
            Some(ProviderEventBatchGapReason::Oversized)
        );
        assert!(second.has_more);
    }

    #[tokio::test]
    async fn lagging_gap_is_sticky_across_pulls() {
        let stream: HostEventStream = Box::pin(futures_util::stream::iter(vec![
            Ok(message("before-loss")),
            Err(HostError::internal("host event observation lagged")),
        ]));
        let reader = ProviderEventReader::observe(stream);
        let first = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("pull");
        assert_eq!(first.events.len(), 1);
        assert!(!first.has_more);
        assert_eq!(
            first.gap.as_ref().map(|gap| gap.reason),
            Some(ProviderEventBatchGapReason::Lagging)
        );

        let second = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("repeated pull");
        assert!(second.events.is_empty());
        assert!(!second.has_more);
        assert_eq!(
            second.gap.map(|gap| gap.reason),
            Some(ProviderEventBatchGapReason::Lagging),
            "the lagging gap repeats on every later pull"
        );
    }

    #[tokio::test]
    async fn deferred_event_is_delivered_on_the_next_pull_with_the_terminal() {
        let first = message(&"a".repeat(400));
        let second = message(&"b".repeat(400));
        let reader = ProviderEventReader::new(stream_of(vec![first, second, terminal()]));

        let batch = reader
            .next("op".to_string(), 16, 600)
            .await
            .expect("first pull");
        assert!(batch.gap.is_none());
        assert_eq!(batch.events.len(), 1);
        assert!(batch.has_more);

        let next = reader
            .next("op".to_string(), 16, 600)
            .await
            .expect("second pull");
        assert!(next.gap.is_none());
        assert!(next
            .events
            .iter()
            .any(|event| matches!(event, NexusProviderHostEvent::OpFinished { .. })));
        assert!(next.events.iter().any(
            |event| matches!(event, NexusProviderHostEvent::MessageDelta { text, .. } if text.len() == 400)
        ));
        assert!(!next.has_more);
    }

    #[tokio::test]
    async fn own_stream_eof_without_terminal_is_an_interrupted_gap() {
        let reader = ProviderEventReader::new(stream_of(vec![message("partial")]));
        let first = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("pull");
        assert_eq!(first.events.len(), 1);
        assert!(!first.has_more, "EOF without terminal claims no more data");
        let gap = first
            .gap
            .expect("EOF before terminal must surface a gap, never completion");
        assert_eq!(gap.reason, ProviderEventBatchGapReason::Interrupted);
        assert!(gap.resync_required);

        let second = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("later pull keeps the latched gap");
        assert!(second.events.is_empty());
        assert!(!second.has_more);
        assert_eq!(
            second.gap.map(|gap| gap.reason),
            Some(ProviderEventBatchGapReason::Interrupted)
        );
    }

    #[tokio::test]
    async fn status_events_are_delivered_before_terminal() {
        let status = HostEvent::Status(StatusEvent {
            session_id: Some("sess".to_string()),
            level: StatusLevel::Info,
            message: "ok".to_string(),
        });
        let reader = ProviderEventReader::new(stream_of(vec![status, terminal()]));
        let batch = reader
            .next("op".to_string(), 16, MAX_BYTES_PER_BATCH)
            .await
            .expect("pull");
        assert!(batch.gap.is_none());
        assert_eq!(batch.events.len(), 2);
        assert!(matches!(
            batch.events[0],
            NexusProviderHostEvent::Status { .. }
        ));
        assert!(matches!(
            batch.events[1],
            NexusProviderHostEvent::OpFinished { .. }
        ));
        assert!(!batch.has_more);
    }
}

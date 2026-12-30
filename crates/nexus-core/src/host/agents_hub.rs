//! Session/turn/approval/reclaim runtime over `agents-hub 0.6.2`.
//!
//! This module is the self-contained replacement wiring for the live
//! `nexus-agent-host` session runtime. It owns the [`AgentsHub`], the retained
//! product policy/config (session/op caps and timeouts) and the in-memory
//! session registry. `HostHandle` is switched to this runtime by a later task;
//! until then the existing `HostHandle`/`HostManager` path stays untouched.
//!
//! Retained guarantees:
//! - a session binds a verified [`SessionOwner`] and a canonical cwd inside the
//!   owner workspace; a foreign owner or out-of-workspace cwd is rejected
//!   before any provider effect;
//! - permission requests stay fail-closed (`PermissionMode::DenyAll` plus a
//!   deny-all approval handler);
//! - every turn maps through [`super::wire`] to exactly one `OpStarted`, then
//!   frames, then exactly one terminal (`OpFinished`/`OpFailed`), with no event
//!   after the terminal;
//! - close maps `ReclaimProof` to a retained confirmed/unconfirmed cleanup
//!   result; unconfirmed cleanup keeps the session entry retained and retryable
//!   and never reports success.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ::agents_hub::{
    AcpAgentSpec, AgentsHub, ApprovalDecision, ApprovalHandler, ApprovalRequest, Cleanup, DriverId,
    FrameSink, McpServer, McpTransport, ModelSelection, PermissionMode, ProbeEnv,
    ProfileBindingAdaptation, ReclaimProof, Refusal, Refused, RuntimeHandle, Session,
    SessionOptions, SessionProfile, TreeExit, TurnFrame, TurnRequest, VerifiedRuntime,
};
use async_trait::async_trait;
use nexus_contracts::generated::core::ProviderHostEvent;
#[cfg(test)]
use nexus_contracts::{CoreCloseReport, CoreCloseReportState};
use tokio::sync::{broadcast, watch};

use super::discovery;
use super::types::{
    AgentHostConfig, CapabilityDescriptor, CreateSessionRequest, HostContentBlock, HostError,
    HostEventStream, HostHealth, HostOperation, HostOperationId, HostResult, HostSession,
    HostSessionId, McpServerConfig, ProbeRequest, PromptPermissionScope, ProviderCatalogEntry,
    ProviderHealth, ProviderId, SessionOwner, SessionState,
};
use super::wire::{WireMapError, WireTurn};
use super::{HostRuntime, MAX_PENDING_MESSAGES_PER_OP};

/// Confirmed vs unconfirmed cleanup state of one session close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReclaimState {
    /// The owned tree is confirmed gone and cleanup finished (or was never
    /// needed because nothing was spawned).
    Confirmed,
    /// Cleanup could not be proven; the session stays retained for retry.
    Unconfirmed {
        /// Whether a later close attempt may still confirm cleanup.
        retryable: bool,
        /// Safe static diagnostic category (never raw provider text).
        detail: String,
    },
}

/// Retained cleanup result for one session close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupResult {
    /// Session whose cleanup was attempted.
    pub(crate) session_id: HostSessionId,
    /// Confirmed or unconfirmed cleanup state.
    pub(crate) state: ReclaimState,
}

impl CleanupResult {
    /// Whether cleanup was confirmed.
    pub(crate) const fn is_confirmed(&self) -> bool {
        matches!(&self.state, ReclaimState::Confirmed)
    }

    /// Map this result onto the retained close report shape: only a confirmed
    /// cleanup reports `closed`; an unconfirmed one reports `interrupted` with
    /// the retained session pending.
    #[cfg(test)]
    pub(crate) fn close_report(&self) -> CoreCloseReport {
        match &self.state {
            ReclaimState::Confirmed => CoreCloseReport {
                state: CoreCloseReportState::Closed,
                cleanup_confirmed: true,
                pending_operations: Vec::new(),
                reason: None,
            },
            ReclaimState::Unconfirmed { .. } => CoreCloseReport {
                state: CoreCloseReportState::Interrupted,
                cleanup_confirmed: false,
                pending_operations: vec![format!("session: {}", self.session_id)],
                reason: None,
            },
        }
    }
}

/// Deny-all approval handler retained for every session.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FailClosedApprovalHandler;

#[async_trait]
impl ApprovalHandler for FailClosedApprovalHandler {
    async fn approve(&self, _request: ApprovalRequest) -> Result<ApprovalDecision, Refused> {
        Ok(fail_closed_decision(&Ok(ApprovalDecision::DenyOnce)))
    }
}

/// Normalize any approval outcome to a fail-closed decision.
///
/// Only explicit deny/cancel decisions survive; a handler error, a timeout
/// refusal, a cancel request or any allow result becomes `DenyOnce`. A missing
/// handler is enforced by `agents-hub` itself and stays closed there.
pub(crate) const fn fail_closed_decision(
    result: &Result<ApprovalDecision, Refused>,
) -> ApprovalDecision {
    match result {
        Ok(ApprovalDecision::DenyAlways) => ApprovalDecision::DenyAlways,
        Ok(ApprovalDecision::Cancel) => ApprovalDecision::Cancel,
        _ => ApprovalDecision::DenyOnce,
    }
}

/// Outcome of a session's retained close owner.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CloseOutcome {
    /// Cleanup was confirmed; the session may be removed.
    Confirmed,
    /// Cleanup could not be confirmed; the session stays retained.
    Unconfirmed { retryable: bool, detail: String },
}

/// One live session entry in the runtime registry.
struct SessionEntry {
    provider_id: ProviderId,
    driver_id: Option<DriverId>,
    supports_persist_session: bool,
    owner: SessionOwner,
    session: Arc<dyn Session>,
    capabilities: CapabilityDescriptor,
    /// Creation time stamped once when the session opens.
    created_at: chrono::DateTime<chrono::Utc>,
    /// Every live operation on this session, in admission order.
    active_ops: Vec<HostOperationId>,
    closing: bool,
    /// The session's one retained close owner; shared across caller timeouts
    /// so a timed-out waiter never cancels an in-flight reclaim.
    close: Option<watch::Receiver<Option<CloseOutcome>>>,
}

#[derive(Default)]
struct RuntimeState {
    entries: HashMap<HostSessionId, SessionEntry>,
    /// Active operation id -> owning session, for operation-keyed cancel.
    operations: HashMap<HostOperationId, HostSessionId>,
    /// Opens admitted but not yet registered; counted against `max_sessions`.
    opening: usize,
    /// Latched by `shutdown()`: health reports not running and admission
    /// rejects new sessions or operations while cleanup may still be retried.
    shutdown: bool,
}

/// Hub/runtime holder owning the `agents-hub` hub, retained product config and
/// the in-memory session registry.
pub struct HubRuntime {
    hub: AgentsHub,
    config: AgentHostConfig,
    state: Arc<Mutex<RuntimeState>>,
    runtimes: Mutex<HashMap<String, RuntimeHandle>>,
    catalog: Arc<Mutex<discovery::ProviderCatalog>>,
    broadcast: broadcast::Sender<ProviderHostEvent>,
}

impl HubRuntime {
    /// Creates a runtime over an existing hub and retained product config.
    #[must_use]
    pub fn new(hub: AgentsHub, config: AgentHostConfig) -> Self {
        let (broadcast, _) = broadcast::channel(1024);
        Self {
            hub,
            config,
            state: Arc::new(Mutex::new(RuntimeState::default())),
            runtimes: Mutex::new(HashMap::new()),
            catalog: Arc::new(Mutex::new(discovery::ProviderCatalog::new())),
            broadcast,
        }
    }

    /// Registers a verified runtime handle under a product provider id.
    pub fn register_runtime(&self, provider_id: impl Into<String>, handle: RuntimeHandle) {
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(provider_id.into(), handle);
    }

    /// Replaces the retained provider catalog snapshot.
    pub fn set_catalog(&self, entries: Vec<ProviderCatalogEntry>) {
        *self.catalog.lock().unwrap_or_else(PoisonError::into_inner) =
            discovery::ProviderCatalog { entries };
    }

    /// Apply the bounded readiness-probe policy to the retained catalog.
    ///
    /// With a verified owner every registered runtime is probed once through
    /// `agents-hub` using the initialize budget; catalog health is replaced by
    /// the probe outcome. Entries without a registered runtime never stay
    /// ready. Without an owner every entry is marked
    /// `probe_context_unavailable` so stale readiness never survives a
    /// restart.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::PolicyDenied`] when the owner workspace escapes the
    /// host workspace boundary.
    pub async fn apply_readiness_probe(
        &self,
        probe_owner: Option<&SessionOwner>,
    ) -> HostResult<()> {
        if let Some(owner) = probe_owner {
            discovery::validate_probe_owner(owner, self.hub.cwd())?;
            let timeout_ms = discovery::probe_timeout_ms(&self.config.timeouts);
            let mut runtimes: Vec<(ProviderId, RuntimeHandle)> = self
                .runtimes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(id, handle)| (ProviderId::new(id.clone()), handle.clone()))
                .collect();
            runtimes.sort_by(|a, b| a.0 .0.cmp(&b.0 .0));
            let mut probed = Vec::with_capacity(runtimes.len());
            for (provider_id, runtime) in runtimes {
                let outcome = discovery::probe_runtime(
                    &self.hub,
                    &provider_id,
                    &runtime,
                    SessionProfile::Agentic,
                    None,
                    timeout_ms,
                )
                .await;
                probed.push((provider_id, outcome.health));
            }
            let mut catalog = self.catalog.lock().unwrap_or_else(PoisonError::into_inner);
            for entry in &mut catalog.entries {
                if let Some((_, health)) = probed.iter().find(|(id, _)| id == &entry.provider_id) {
                    entry.health = health.clone();
                } else {
                    entry.health.available = false;
                    entry.health.latency_ms = None;
                    if entry.health.message.is_none()
                        || entry.health.message.as_deref() == Some("initialize handshake succeeded")
                    {
                        entry.health.message = Some("bounded probe required".to_string());
                    }
                }
            }
        } else {
            let mut catalog = self.catalog.lock().unwrap_or_else(PoisonError::into_inner);
            for entry in &mut catalog.entries {
                discovery::mark_probe_context_unavailable(&mut entry.health);
            }
        }
        Ok(())
    }

    /// Runs agents-hub discovery and registers verified runtimes, plus enabled
    /// configured ACP and `native_cli` providers. Disabled configured ids are
    /// never registered.
    ///
    /// # Errors
    ///
    /// Returns a mapped host error when the manifest or discovery refuses.
    pub async fn start_discovery(&self) -> HostResult<()> {
        let manifest = self
            .hub
            .manifest()
            .map_err(|refused| refusal_to_host_error(&refused, "discovery"))?;
        let report = self
            .hub
            .discover_default()
            .await
            .map_err(|refused| refusal_to_host_error(&refused, "discovery"))?;
        let classification = report.classify(&manifest);
        let suppressed: HashSet<String> = self
            .config
            .providers
            .iter()
            .filter(|provider| !provider.enabled)
            .map(|provider| provider.provider_id().0)
            .collect();
        {
            let mut runtimes = self.runtimes.lock().unwrap_or_else(PoisonError::into_inner);
            for (entry_id, handle) in classification.verified {
                let product_id = discovery::product_provider_id(&entry_id);
                if suppressed.contains(product_id) {
                    continue;
                }
                runtimes.insert(product_id.to_string(), handle);
            }
        }
        let env = ProbeEnv::current();
        for provider in &self.config.providers {
            if !provider.enabled {
                continue;
            }
            let Some(command) = provider
                .command
                .as_deref()
                .map(str::trim)
                .filter(|command| !command.is_empty())
            else {
                continue;
            };
            match provider.protocol.as_str() {
                "acp" => {
                    let spec = AcpAgentSpec::new(provider.id.clone(), command)
                        .with_argv(provider.args.clone());
                    match self.hub.register_acp_agent(spec, &env).await {
                        Ok(handle) => self.register_runtime(provider.id.clone(), handle),
                        Err(refused) => tracing::warn!(
                            provider = %provider.id,
                            error = %refused,
                            "configured ACP provider could not be registered"
                        ),
                    }
                }
                "native_cli" => {
                    self.register_configured_native(provider.id.as_str(), command, &manifest, &env);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn register_configured_native(
        &self,
        provider_id: &str,
        command: &str,
        manifest: &::agents_hub::manifest::Manifest,
        env: &ProbeEnv,
    ) {
        let Some(entry) = manifest
            .entries
            .iter()
            .find(|entry| discovery::product_provider_id(&entry.id) == provider_id)
        else {
            tracing::warn!(
                provider = %provider_id,
                "configured native provider has no manifest binding"
            );
            return;
        };
        let dirs: Vec<PathBuf> = env
            .env
            .get("PATH")
            .map(|path| std::env::split_paths(std::ffi::OsStr::new(path)).collect())
            .or_else(|| std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()))
            .unwrap_or_default();
        let Some(resolved) =
            super::resolve_executable_in_dirs(command, &dirs, &super::path_extensions())
        else {
            tracing::warn!(
                provider = %provider_id,
                "configured native provider command could not be resolved"
            );
            return;
        };
        match VerifiedRuntime::verify(
            provider_id.to_string(),
            entry.bindings.clone(),
            None,
            &resolved,
        ) {
            Ok(verified) => {
                let handle = self.hub.registry().issue(verified);
                self.register_runtime(provider_id.to_string(), handle);
            }
            Err(refused) => tracing::warn!(
                provider = %provider_id,
                error = %refused,
                "configured native provider could not be registered"
            ),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Number of live sessions retained by this runtime.
    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.lock_state().entries.len()
    }

    /// Whether a session is currently retained (including unconfirmed close).
    #[cfg(test)]
    pub(crate) fn contains_session(&self, session_id: &HostSessionId) -> bool {
        self.lock_state().entries.contains_key(session_id)
    }

    /// The negotiated capability descriptor of a retained session.
    #[cfg(test)]
    pub(crate) fn session_capabilities(
        &self,
        session_id: &HostSessionId,
    ) -> Option<CapabilityDescriptor> {
        self.lock_state()
            .entries
            .get(session_id)
            .map(|entry| entry.capabilities.clone())
    }

    /// Whether a retained session's driver supports persistent sessions.
    #[must_use]
    pub fn session_supports_persist(&self, session_id: &HostSessionId) -> Option<bool> {
        self.lock_state()
            .entries
            .get(session_id)
            .map(|entry| entry.supports_persist_session)
    }

    /// Inspect the unified adaptation row for `provider_id` and `profile`.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::ProviderUnavailable`] when the provider runtime is
    /// not registered, or a mapped refusal from `agents-hub`.
    pub fn inspect_provider_profile(
        &self,
        provider_id: &ProviderId,
        profile: SessionProfile,
    ) -> HostResult<ProfileBindingAdaptation> {
        let runtime = self.resolve_runtime(provider_id)?;
        self.hub
            .inspect_profile(&runtime, profile)
            .map_err(|refused| refusal_to_host_error(&refused, "capability"))
    }

    /// List session profiles supported by registered drivers for `provider_id`.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::ProviderUnavailable`] when the provider runtime is
    /// not registered, or a mapped refusal from `agents-hub`.
    pub fn provider_supported_profiles(
        &self,
        provider_id: &ProviderId,
    ) -> HostResult<Vec<SessionProfile>> {
        let runtime = self.resolve_runtime(provider_id)?;
        self.hub
            .supported_profiles(&runtime)
            .map_err(|refused| refusal_to_host_error(&refused, "capability"))
    }

    /// Translate agents-hub capability support into the retained descriptor.
    ///
    /// Only proven `CapabilitySupport::Supported` capabilities become `true`;
    /// unproven or unsupported capabilities stay `false`.
    ///
    /// # Errors
    ///
    /// Returns the mapped host refusal when the runtime handle or agentic
    /// profile binding cannot be resolved.
    #[cfg(test)]
    pub(crate) fn negotiate_capabilities(
        &self,
        runtime: &RuntimeHandle,
    ) -> HostResult<CapabilityDescriptor> {
        if let Ok(adaptation) = self.hub.inspect_profile(runtime, SessionProfile::Agentic) {
            return Ok(CapabilityDescriptor::from_profile_binding_adaptation(
                &adaptation,
            ));
        }
        let support = self
            .hub
            .capability_support_for(runtime, SessionProfile::Agentic)
            .map_err(|refused| refusal_to_host_error(&refused, "capability"))?;
        Ok(discovery::capability_descriptor_from_support(&support))
    }

    fn reserve_opening(&self) -> HostResult<OpeningGuard> {
        let mut state = self.lock_state();
        if state.shutdown {
            return Err(HostError::internal("host not started"));
        }
        let limit = self.config.max_sessions;
        if state.entries.len() + state.opening >= limit {
            return Err(HostError::policy_denied(format!(
                "session limit reached ({limit})"
            )));
        }
        state.opening += 1;
        drop(state);
        Ok(OpeningGuard {
            state: Arc::clone(&self.state),
        })
    }

    fn ensure_provider_enabled(&self, provider_id: &ProviderId) -> HostResult<()> {
        if self
            .config
            .providers
            .iter()
            .any(|provider| provider.provider_id() == *provider_id && !provider.enabled)
        {
            return Err(HostError::policy_denied(format!(
                "provider '{}' is disabled",
                provider_id.0
            )));
        }
        Ok(())
    }

    fn resolve_runtime(&self, provider_id: &ProviderId) -> HostResult<RuntimeHandle> {
        self.runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&provider_id.0)
            .cloned()
            .ok_or_else(|| {
                HostError::provider_unavailable(
                    provider_id.clone(),
                    "provider runtime is not registered",
                )
            })
    }

    /// Validate ownership/workspace bounds and open a session through
    /// `agents-hub` with agentic profile, deny-all permissions and a fail-closed
    /// approval handler.
    ///
    /// # Errors
    ///
    /// Returns a policy/ownership refusal before any provider effect when the
    /// owner is blank, the owner workspace is outside the host workspace
    /// boundary, or the cwd is outside the owner workspace. Session caps,
    /// `agents-hub` open refusals and the retained session timeout are also
    /// returned as mapped [`HostError`] values.
    #[cfg(test)]
    pub(crate) async fn open_session(
        &self,
        runtime: &RuntimeHandle,
        owner: &SessionOwner,
        cwd: &Path,
    ) -> HostResult<HostSession> {
        self.open_session_row(
            runtime,
            ProviderId::new("agents-hub"),
            owner,
            cwd,
            None,
            &[],
        )
        .await
    }

    async fn open_session_row(
        &self,
        runtime: &RuntimeHandle,
        provider_id: ProviderId,
        owner: &SessionOwner,
        cwd: &Path,
        model: Option<&str>,
        mcp_servers: &[McpServerConfig],
    ) -> HostResult<HostSession> {
        let canonical_cwd = validate_session_owner(owner, cwd, self.hub.cwd())?;
        let _opening = self.reserve_opening()?;
        let mut overlay = provider_env(&self.config, &provider_id);
        let (servers, mcp_env) = session_mcp_servers(mcp_servers);
        overlay.extend(mcp_env);
        let mut options = session_options(&canonical_cwd, &self.config)
            .with_env(overlay)
            .with_mcp_servers(servers);
        if let Some(model) = model {
            options = options.with_model(Some(ModelSelection::new(model)));
        }
        let open = self.hub.open_session(runtime, options);
        let session =
            match tokio::time::timeout(self.config.timeouts.session_duration(), open).await {
                Ok(Ok(session)) => session,
                Ok(Err(refused)) => {
                    let error = refusal_to_host_error(&refused, "session");
                    invalidate_catalog_health(self.catalog.as_ref(), &provider_id, &error);
                    return Err(error);
                }
                Err(_) => {
                    let error = HostError::timeout("session", "session creation timed out");
                    invalidate_catalog_health(self.catalog.as_ref(), &provider_id, &error);
                    return Err(error);
                }
            };
        // Keep the opened session handle so callers can close it cleanly instead
        // of leaking the child process; degrade to a conservative capability descriptor.
        let adaptation = match self.hub.inspect_profile(runtime, SessionProfile::Agentic) {
            Ok(adaptation) => Some(adaptation),
            Err(refused) => {
                tracing::warn!(
                    target: "nexus_core::host::session",
                    provider = %provider_id,
                    refusal_code = refused.code.as_str(),
                    recovery_class = refused.code.recovery_class().as_str(),
                    stage = discovery::refusal_stage_or(&refused, "session"),
                    exit_code = refused.exit_code(),
                    protocol_code = refused.protocol_code(),
                    "profile inspection refused; using conservative capability descriptor"
                );
                None
            }
        };
        let driver_id = adaptation.as_ref().and_then(|row| row.driver);
        let supports_persist_session = adaptation
            .as_ref()
            .is_some_and(|row| row.supports_persist_session);
        let capabilities = adaptation.as_ref().map_or_else(
            || CapabilityDescriptor::from_capabilities(&session.capabilities()),
            |row| {
                CapabilityDescriptor::from_capabilities_and_adaptation(&session.capabilities(), row)
            },
        );
        let session: Arc<dyn Session> = Arc::from(session);
        let session_id = HostSessionId::new();
        let created_at = chrono::Utc::now();
        let entry = SessionEntry {
            provider_id: provider_id.clone(),
            driver_id,
            supports_persist_session,
            owner: owner.clone(),
            session,
            capabilities: capabilities.clone(),
            created_at,
            active_ops: Vec::new(),
            closing: false,
            close: None,
        };
        self.lock_state().entries.insert(session_id.clone(), entry);
        Ok(HostSession {
            id: session_id,
            provider_id,
            state: SessionState::Ready,
            created_at,
            active_op_id: None,
            active_op_ids: Vec::new(),
            negotiated_capabilities: capabilities,
            owner: owner.clone(),
            process_identity: None,
        })
    }

    /// Run one agentic turn and collect its retained wire events.
    ///
    /// Events are `OpStarted`, the mapped non-terminal frames, and exactly one
    /// terminal (`OpFinished` or `OpFailed`). A refused turn is represented by
    /// its `OpFailed` terminal; only pre-turn policy/state failures return
    /// `Err`.
    ///
    /// # Errors
    ///
    /// Returns a policy/state error when the session is unknown, closing or at
    /// its op cap.
    #[cfg(test)]
    pub(crate) async fn run_turn(
        &self,
        session_id: &HostSessionId,
        op_id: &HostOperationId,
        prompt: String,
    ) -> HostResult<Vec<ProviderHostEvent>> {
        let mut events = Vec::new();
        self.run_turn_emitting(session_id, op_id, prompt, |event| events.push(event))
            .await?;
        Ok(events)
    }

    /// Run one agentic turn, emitting each retained wire event to `on_event`.
    ///
    /// The sink latches the terminal through [`WireTurn`], so no frame can be
    /// emitted after the terminal and a duplicate terminal is rejected.
    ///
    /// # Errors
    ///
    /// Returns a policy/state error when the session is unknown, closing or at
    /// its op cap, or an internal error if a duplicate terminal is observed.
    #[cfg(test)]
    pub(crate) async fn run_turn_emitting<F>(
        &self,
        session_id: &HostSessionId,
        op_id: &HostOperationId,
        prompt: String,
        mut on_event: F,
    ) -> HostResult<()>
    where
        F: FnMut(ProviderHostEvent) + Send,
    {
        let (session, guard, provider_id) = self.begin_operation(session_id, op_id)?;
        run_turn_emitting_with(
            TurnTarget {
                broadcast: self.broadcast.clone(),
                provider_id,
                catalog: self.catalog.clone(),
                session_id,
                op_id,
            },
            session,
            guard,
            prompt,
            move |event| {
                on_event(event);
                Ok(())
            },
            None,
        )
        .await
    }

    fn begin_operation(
        &self,
        session_id: &HostSessionId,
        op_id: &HostOperationId,
    ) -> HostResult<(Arc<dyn Session>, ActiveOpGuard, ProviderId)> {
        let mut state = self.lock_state();
        if state.shutdown {
            return Err(HostError::internal("host not started"));
        }
        let max_ops = self.config.max_ops_per_session;
        let session = {
            let entry = state.entries.get_mut(session_id).ok_or_else(|| {
                HostError::internal(format!("no provider mapped for session {session_id}"))
            })?;
            if entry.closing {
                return Err(HostError::policy_denied(format!(
                    "session {session_id} is closing"
                )));
            }
            if entry.active_ops.len() >= max_ops {
                return Err(HostError::policy_denied(format!(
                    "session {session_id} op limit reached ({max_ops})"
                )));
            }
            entry.active_ops.push(op_id.clone());
            let provider_id = entry.provider_id.clone();
            (Arc::clone(&entry.session), provider_id)
        };
        state.operations.insert(op_id.clone(), session_id.clone());
        drop(state);
        Ok((
            session.0,
            ActiveOpGuard {
                state: Arc::clone(&self.state),
                session_id: session_id.clone(),
                op_id: op_id.clone(),
            },
            session.1,
        ))
    }

    fn validate_session_prompt_scope(
        &self,
        session_id: &HostSessionId,
        permission_scope: Option<PromptPermissionScope>,
    ) -> HostResult<()> {
        let target = {
            let state = self.lock_state();
            if state.shutdown {
                return Err(HostError::internal("host not started"));
            }
            state
                .entries
                .get(session_id)
                .map(|entry| (entry.provider_id.clone(), entry.driver_id))
        };
        if let Some((provider_id, driver_id)) = target {
            validate_prompt_permission_scope(&provider_id, driver_id, permission_scope)?;
        }
        Ok(())
    }

    fn session_handle(&self, session_id: &HostSessionId) -> HostResult<Arc<dyn Session>> {
        self.lock_state()
            .entries
            .get(session_id)
            .map(|entry| Arc::clone(&entry.session))
            .ok_or_else(|| {
                HostError::internal(format!("no provider mapped for session {session_id}"))
            })
    }

    /// Request cancellation of the session's active turn through `agents-hub`.
    ///
    /// # Errors
    ///
    /// Returns the mapped host refusal when the session is unknown or
    /// cancellation cannot be confirmed.
    pub(crate) async fn cancel_session(&self, session_id: &HostSessionId) -> HostResult<()> {
        let session = self.session_handle(session_id)?;
        session
            .cancel()
            .await
            .map_err(|refused| refusal_to_host_error(&refused, "cancel"))
    }

    /// Request cancellation for one operation id recorded by [`Self::exec`].
    ///
    /// # Errors
    ///
    /// Returns the mapped host refusal when the session is unknown or the
    /// cancellation cannot be confirmed.
    pub async fn cancel_operation(&self, op_id: &HostOperationId) -> HostResult<()> {
        let session_id = self.lock_state().operations.get(op_id).cloned();
        let Some(session_id) = session_id else {
            return Ok(());
        };
        self.cancel_session(&session_id).await
    }

    /// Close a session and map the `agents-hub` reclaim proof to a retained
    /// cleanup result.
    ///
    /// A confirmed cleanup removes the session entry and reports `confirmed`.
    /// An unconfirmed proof or a close refusal keeps the session entry retained
    /// (with new operations rejected) and reports `unconfirmed`; calling
    /// [`Self::close_session`] again retries cleanup.
    ///
    /// The close itself runs as ONE retained owner per session and every
    /// caller waits at most the configured `shutdown_ms` budget: a waiter that
    /// times out reports `unconfirmed` WITHOUT cancelling the in-flight
    /// reclaim, so a retry observes the same shared completion (the retained
    /// cleanup-ownership contract).
    ///
    /// # Errors
    ///
    /// Returns an error only when the session id is unknown.
    pub(crate) async fn close_session(
        &self,
        session_id: &HostSessionId,
    ) -> HostResult<CleanupResult> {
        let mut rx = {
            let mut state = self.lock_state();
            let entry = state.entries.get_mut(session_id).ok_or_else(|| {
                HostError::internal(format!("no provider mapped for session {session_id}"))
            })?;
            entry.closing = true;
            let rx = if let Some(rx) = entry.close.as_ref() {
                rx.clone()
            } else {
                let session = Arc::clone(&entry.session);
                let (tx, rx) = watch::channel(None);
                tokio::spawn(async move {
                    let outcome = close_outcome(session).await;
                    let _ = tx.send(Some(outcome));
                });
                entry.close = Some(rx.clone());
                rx
            };
            drop(state);
            rx
        };
        let waited = tokio::time::timeout(self.config.timeouts.shutdown_duration(), async {
            rx.wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|value| (*value).clone())
                .unwrap_or_else(|| CloseOutcome::Unconfirmed {
                    retryable: true,
                    detail: "close owner ended without a result".to_owned(),
                })
        })
        .await;
        let state = match waited {
            Ok(CloseOutcome::Confirmed) => {
                self.lock_state().entries.remove(session_id);
                ReclaimState::Confirmed
            }
            Ok(CloseOutcome::Unconfirmed { retryable, detail }) => {
                self.clear_completed_close(session_id);
                ReclaimState::Unconfirmed { retryable, detail }
            }
            Err(_) => ReclaimState::Unconfirmed {
                retryable: true,
                detail: "close was not confirmed within the shutdown budget".to_owned(),
            },
        };
        Ok(CleanupResult {
            session_id: session_id.clone(),
            state,
        })
    }

    /// Drop a completed close owner after an observed unconfirmed result so a
    /// later close retries `Session::close`; an in-flight owner is retained.
    fn clear_completed_close(&self, session_id: &HostSessionId) {
        let mut state = self.lock_state();
        if let Some(entry) = state.entries.get_mut(session_id) {
            if entry.close.as_ref().is_some_and(|rx| rx.borrow().is_some()) {
                entry.close = None;
            }
        }
    }

    /// Attempt to close every retained session, returning one cleanup result
    /// per session. Unconfirmed entries stay retained for a later retry.
    pub(crate) async fn close_all_sessions(&self) -> Vec<CleanupResult> {
        let ids: Vec<HostSessionId> = self.lock_state().entries.keys().cloned().collect();
        let mut results = Vec::with_capacity(ids.len());
        for session_id in ids {
            if let Ok(result) = self.close_session(&session_id).await {
                results.push(result);
            }
        }
        results
    }

    #[cfg(test)]
    fn insert_test_session(&self, owner: SessionOwner, session: Arc<dyn Session>) -> HostSessionId {
        let session_id = HostSessionId::new();
        let capabilities = CapabilityDescriptor::from_capabilities(&session.capabilities());
        self.lock_state().entries.insert(
            session_id.clone(),
            SessionEntry {
                provider_id: ProviderId::new("test"),
                driver_id: None,
                supports_persist_session: false,
                owner,
                session,
                capabilities,
                created_at: chrono::Utc::now(),
                active_ops: Vec::new(),
                closing: false,
                close: None,
            },
        );
        session_id
    }
}

#[async_trait]
impl HostRuntime for HubRuntime {
    async fn create_session(&self, request: CreateSessionRequest) -> HostResult<HostSession> {
        if self.lock_state().shutdown {
            return Err(HostError::internal("host not started"));
        }
        self.ensure_provider_enabled(&request.provider_id)?;
        let runtime = self.resolve_runtime(&request.provider_id)?;
        let row = self
            .open_session_row(
                &runtime,
                request.provider_id,
                &request.owner,
                &request.cwd,
                request.model.as_deref(),
                &request.mcp_servers,
            )
            .await?;
        Ok(row)
    }

    async fn exec(
        &self,
        session_id: HostSessionId,
        op: HostOperation,
    ) -> HostResult<HostEventStream> {
        match op {
            HostOperation::Prompt {
                op_id,
                content,
                permission_scope,
            } => {
                self.validate_session_prompt_scope(&session_id, permission_scope)?;
                let prompt = prompt_text(content);
                let (session, guard, provider_id) = self.begin_operation(&session_id, &op_id)?;
                let broadcast = self.broadcast.clone();
                let catalog = Arc::clone(&self.catalog);
                // One slot beyond the pending window is reserved for the
                // terminal so an overflowing non-terminal burst cannot leave
                // the turn without its single terminal event.
                let (tx, rx) = tokio::sync::mpsc::channel(MAX_PENDING_MESSAGES_PER_OP + 1);
                // Dropping the stream drops this sender, so the spawned turn
                // observes receiver closure and cancels the abandoned provider
                // work instead of running it to completion silently.
                let (receiver_closed_tx, receiver_closed_rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let _ = run_turn_emitting_with(
                        TurnTarget {
                            broadcast,
                            provider_id,
                            catalog,
                            session_id: &session_id,
                            op_id: &op_id,
                        },
                        session,
                        guard,
                        prompt,
                        move |event| {
                            if !is_terminal_wire_event(&event) && tx.capacity() <= 1 {
                                return Err(Refused::new(
                                    Refusal::Internal,
                                    "event delivery queue full",
                                ));
                            }
                            match tx.try_send(Ok(event)) {
                                Ok(()) => Ok(()),
                                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Err(
                                    Refused::new(Refusal::Internal, "event delivery queue full"),
                                ),
                                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                    Err(Refused::new(Refusal::Cancelled, "event stream dropped"))
                                }
                            }
                        },
                        Some(receiver_closed_rx),
                    )
                    .await;
                });
                let stream = futures_util::stream::unfold(
                    (rx, Some(receiver_closed_tx)),
                    |(mut rx, guard)| async move { rx.recv().await.map(|item| (item, (rx, guard))) },
                );
                Ok(Box::pin(stream))
            }
            HostOperation::SetModel { op_id, model } => {
                let (session, guard, _provider_id) = self.begin_operation(&session_id, &op_id)?;
                session
                    .set_model(ModelSelection::new(model))
                    .await
                    .map_err(|refused| refusal_to_host_error(&refused, "set_model"))?;
                let started = ProviderHostEvent::OpStarted(
                    nexus_contracts::generated::core::provider_host_event::ProviderHostEventOpStarted {
                        session_id: session_id.to_string(),
                        op_id: op_id.to_string(),
                    },
                );
                let finished = ProviderHostEvent::OpFinished(
                    nexus_contracts::generated::core::provider_host_event::ProviderHostEventOpFinished {
                        session_id: session_id.to_string(),
                        op_id: op_id.to_string(),
                        reason: nexus_contracts::generated::core::provider_host_event::ProviderHostEventFinishReason::EndTurn,
                    },
                );
                let events = vec![Ok(started), Ok(finished)].into_iter();
                let stream = futures_util::stream::unfold(
                    (events, guard),
                    |(mut events, guard)| async move {
                        events.next().map(|item| (item, (events, guard)))
                    },
                );
                Ok(Box::pin(stream))
            }
            HostOperation::SetMode { .. } => Err(HostError::capability_unsupported(
                ProviderId::new("agents-hub"),
                "set_mode",
                "agents-hub does not expose session mode switching",
            )),
        }
    }

    async fn cancel(&self, op_id: HostOperationId) -> HostResult<()> {
        self.cancel_operation(&op_id).await
    }

    async fn health(&self) -> HostResult<HostHealth> {
        let state = self.lock_state();
        Ok(HostHealth {
            running: !state.shutdown,
            active_sessions: state.entries.len(),
            active_operations: state
                .entries
                .values()
                .map(|entry| entry.active_ops.len())
                .sum(),
        })
    }

    async fn shutdown(&self) -> HostResult<()> {
        self.lock_state().shutdown = true;
        let results = self.close_all_sessions().await;
        let unconfirmed: Vec<String> = results
            .iter()
            .filter(|result| !result.is_confirmed())
            .map(|result| result.session_id.to_string())
            .collect();
        if unconfirmed.is_empty() {
            Ok(())
        } else {
            Err(HostError::cleanup_unconfirmed(format!(
                "sessions could not confirm cleanup: {}",
                unconfirmed.join(", ")
            )))
        }
    }

    async fn shutdown_session(&self, session_id: HostSessionId) -> HostResult<()> {
        let result = self.close_session(&session_id).await?;
        if result.is_confirmed() {
            Ok(())
        } else {
            Err(HostError::cleanup_unconfirmed(format!(
                "session {session_id} cleanup unconfirmed"
            )))
        }
    }

    async fn list_sessions(&self) -> HostResult<Vec<HostSession>> {
        let state = self.lock_state();
        Ok(state
            .entries
            .iter()
            .map(|(session_id, entry)| HostSession {
                id: session_id.clone(),
                provider_id: entry.provider_id.clone(),
                state: if entry.closing {
                    SessionState::Stopping
                } else if let Some(op_id) = entry.active_ops.first() {
                    SessionState::Busy(op_id.clone())
                } else {
                    SessionState::Ready
                },
                created_at: entry.created_at,
                active_op_id: entry.active_ops.first().cloned(),
                active_op_ids: entry.active_ops.clone(),
                negotiated_capabilities: entry.capabilities.clone(),
                owner: entry.owner.clone(),
                process_identity: None,
            })
            .collect())
    }

    async fn provider_catalog(&self) -> HostResult<discovery::ProviderCatalog> {
        Ok(self
            .catalog
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    async fn probe_provider(
        &self,
        provider_id: ProviderId,
        request: ProbeRequest,
    ) -> HostResult<ProviderHealth> {
        discovery::validate_probe_owner(&request.owner, self.hub.cwd())?;
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&provider_id.0)
            .cloned()
            .ok_or_else(|| {
                HostError::provider_unavailable(provider_id.clone(), "provider not registered")
            })?;
        let outcome = discovery::probe_runtime(
            &self.hub,
            &provider_id,
            &runtime,
            SessionProfile::Agentic,
            None,
            request.timeout_ms.max(1),
        )
        .await;
        let health = outcome.health;
        let mut catalog = self.catalog.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = catalog
            .entries
            .iter_mut()
            .find(|entry| entry.provider_id == provider_id)
        {
            entry.health = health.clone();
        }
        drop(catalog);
        Ok(health)
    }

    fn subscribe_events(
        &self,
        _session_id: HostSessionId,
    ) -> broadcast::Receiver<ProviderHostEvent> {
        self.broadcast.subscribe()
    }

    fn agent_config(&self) -> AgentHostConfig {
        self.config.clone()
    }
}

/// Admission reservation for one in-flight open; dropping it releases the
/// session-cap slot even when the open future is cancelled.
struct OpeningGuard {
    state: Arc<Mutex<RuntimeState>>,
}

impl Drop for OpeningGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.opening = state.opening.saturating_sub(1);
    }
}

/// Active-operation accounting; dropping it releases the session's op slot.
struct ActiveOpGuard {
    state: Arc<Mutex<RuntimeState>>,
    session_id: HostSessionId,
    op_id: HostOperationId,
}

impl Drop for ActiveOpGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.operations.remove(&self.op_id);
        if let Some(entry) = state.entries.get_mut(&self.session_id) {
            entry.active_ops.retain(|op_id| op_id != &self.op_id);
        }
    }
}

struct TurnTarget<'a> {
    broadcast: broadcast::Sender<ProviderHostEvent>,
    provider_id: ProviderId,
    catalog: Arc<Mutex<discovery::ProviderCatalog>>,
    session_id: &'a HostSessionId,
    op_id: &'a HostOperationId,
}

async fn run_turn_emitting_with<F>(
    target: TurnTarget<'_>,
    session: Arc<dyn Session>,
    _guard: ActiveOpGuard,
    prompt: String,
    mut on_event: F,
    mut receiver_closed: Option<tokio::sync::oneshot::Receiver<()>>,
) -> HostResult<()>
where
    F: FnMut(ProviderHostEvent) -> Result<(), Refused> + Send,
{
    let TurnTarget {
        broadcast,
        provider_id,
        catalog,
        session_id,
        op_id,
    } = target;
    let mut turn = WireTurn::new(session_id.to_string(), op_id.to_string());
    let mut send = |event: ProviderHostEvent| -> Result<(), Refused> {
        let _ = broadcast.send(event.clone());
        on_event(event)
    };
    if send(turn.op_started()).is_err() {
        return Ok(());
    }
    let result = {
        let mut sink = WireSink {
            turn: &mut turn,
            emit: &mut send,
        };
        let turn_future = session.turn(TurnRequest::Agentic { prompt }, &mut sink);
        tokio::pin!(turn_future);
        tokio::select! {
            result = &mut turn_future => result,
            () = wait_for_receiver_closed(&mut receiver_closed) => {
                if session.cancel().await.is_err() {
                    let _ = session.close().await;
                }
                Err(Refused::new(Refusal::Cancelled, "event stream dropped"))
            }
        }
    };
    if let Err(refused) = &result {
        let error = refusal_to_host_error(refused, "prompt");
        invalidate_catalog_health(catalog.as_ref(), &provider_id, &error);
    }
    let terminal = turn
        .finish(result)
        .map_err(|_| HostError::internal("agents-hub turn produced a duplicate terminal"))?;
    send(terminal).map_err(|refused| refusal_to_host_error(&refused, "terminal"))?;
    Ok(())
}

const fn is_terminal_wire_event(event: &ProviderHostEvent) -> bool {
    matches!(
        event,
        ProviderHostEvent::OpFinished(_)
            | ProviderHostEvent::OpFailed(_)
            | ProviderHostEvent::SessionStopped(_)
    )
}

async fn wait_for_receiver_closed(receiver: &mut Option<tokio::sync::oneshot::Receiver<()>>) {
    match receiver {
        Some(receiver) => {
            let _ = receiver.await;
        }
        None => std::future::pending::<()>().await,
    }
}

struct WireSink<'a, F: FnMut(ProviderHostEvent) -> Result<(), Refused>> {
    turn: &'a mut WireTurn,
    emit: &'a mut F,
}

impl<F> FrameSink for WireSink<'_, F>
where
    F: FnMut(ProviderHostEvent) -> Result<(), Refused> + Send,
{
    fn push(&mut self, frame: TurnFrame) -> Result<(), Refused> {
        match self.turn.frame(&frame) {
            Ok(Some(event)) => (self.emit)(event),
            Ok(None) => Ok(()),
            Err(WireMapError::AfterTerminal | WireMapError::DuplicateTerminal) => Err(
                Refused::new(Refusal::ProtocolError, "frame emitted after turn terminal"),
            ),
        }
    }
}

/// Validate a verified session owner and its canonical cwd before any spawn.
///
/// Mirrors the retained Host admission order: the owner workspace and the cwd
/// must both resolve under the host workspace boundary, and the cwd must be
/// inside the owner workspace. A blank creator id is rejected as policy-denied.
///
/// # Errors
///
/// Returns `policy_denied` for a blank creator, a non-resolvable or escaping
/// workspace/cwd, or an owner workspace outside the host boundary;
/// `owner_workspace_mismatch` when the cwd is outside the owner workspace.
pub(crate) fn validate_session_owner(
    owner: &SessionOwner,
    cwd: &Path,
    workspace_root: &Path,
) -> HostResult<PathBuf> {
    if owner.creator_id.trim().is_empty() {
        return Err(HostError::policy_denied(
            "session owner creator_id must not be blank",
        ));
    }
    let owner_workspace =
        discovery::validate_workspace_path_under(&owner.workspace_root, workspace_root)?;
    let canonical_cwd = discovery::validate_workspace_path_under(cwd, workspace_root)?;
    if !canonical_cwd.starts_with(&owner_workspace) {
        return Err(HostError::owner_workspace_mismatch(format!(
            "session cwd '{}' is outside verified Creator workspace '{}'",
            canonical_cwd.display(),
            owner_workspace.display()
        )));
    }
    Ok(canonical_cwd)
}

/// Configured environment overlay for one provider id (empty when unconfigured).
fn provider_env(config: &AgentHostConfig, provider_id: &ProviderId) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = config
        .providers
        .iter()
        .find(|provider| provider.enabled && provider.provider_id() == *provider_id)
        .map_or_default(|provider| {
            provider
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        });
    env.sort();
    env
}

/// Convert retained MCP server descriptors into `agents-hub` session options,
/// returning the env overlay needed by stdio servers.
fn session_mcp_servers(configs: &[McpServerConfig]) -> (Vec<McpServer>, Vec<(String, String)>) {
    let mut servers = Vec::with_capacity(configs.len());
    let mut env = Vec::new();
    for config in configs {
        match config {
            McpServerConfig::Http { name, url } => servers.push(McpServer::new(
                name.clone(),
                McpTransport::Http {
                    url: url.clone(),
                    header_env_keys: Vec::new(),
                },
            )),
            McpServerConfig::Sse { name, url } => servers.push(McpServer::new(
                name.clone(),
                McpTransport::Sse {
                    url: url.clone(),
                    header_env_keys: Vec::new(),
                },
            )),
            McpServerConfig::Stdio {
                name,
                command,
                args,
                env: server_env,
            } => {
                let mut env_keys: Vec<String> = server_env.keys().cloned().collect();
                env_keys.sort();
                for key in &env_keys {
                    env.push((key.clone(), server_env[key].clone()));
                }
                servers.push(McpServer::new(
                    name.clone(),
                    McpTransport::Stdio {
                        command: command.to_string_lossy().into_owned(),
                        args: args.clone(),
                        env_keys,
                    },
                ));
            }
        }
    }
    (servers, env)
}

/// Build the retained agentic session options with deny-all permissions and a
/// fail-closed approval handler.
pub(crate) fn session_options(cwd: &Path, config: &AgentHostConfig) -> SessionOptions {
    let prompt_timeout = Duration::from_millis(config.timeouts.prompt_ms);
    SessionOptions::new(cwd)
        .with_profile(SessionProfile::Agentic)
        .with_permission_mode(PermissionMode::DenyAll)
        .with_approval_handler(Some(Arc::new(FailClosedApprovalHandler)))
        .with_timeout((config.timeouts.prompt_ms > 0).then_some(prompt_timeout))
}

/// Whether a reclaim proof confirms the owned tree is gone and cleanup
/// finished (or was never needed for a never-spawned tree).
pub(crate) const fn reclaim_confirmed(proof: &ReclaimProof) -> bool {
    let tree_gone = matches!(&proof.tree_exit, TreeExit::Gone | TreeExit::ZombiesOnly);
    match &proof.cleanup {
        Cleanup::Done { .. } => tree_gone,
        Cleanup::NotNeeded => proof.pgid.is_none() && matches!(&proof.tree_exit, TreeExit::Gone),
        _ => false,
    }
}

fn invalidate_catalog_health(
    catalog: &Mutex<discovery::ProviderCatalog>,
    provider_id: &ProviderId,
    error: &HostError,
) -> bool {
    let mut catalog = catalog.lock().unwrap_or_else(PoisonError::into_inner);
    catalog
        .entries
        .iter_mut()
        .find(|entry| &entry.provider_id == provider_id)
        .is_some_and(|entry| discovery::invalidate_health(&mut entry.health, error))
}

async fn close_outcome(session: Arc<dyn Session>) -> CloseOutcome {
    match session.close().await {
        Ok(proof) if reclaim_confirmed(&proof) => CloseOutcome::Confirmed,
        Ok(proof) => CloseOutcome::Unconfirmed {
            retryable: true,
            detail: reclaim_unconfirmed_detail(&proof),
        },
        Err(refused) => CloseOutcome::Unconfirmed {
            retryable: !matches!(refused.code, Refusal::HandleClosed),
            detail: discovery::safe_refusal_message(&refused),
        },
    }
}

fn reclaim_unconfirmed_detail(proof: &ReclaimProof) -> String {
    match &proof.cleanup {
        Cleanup::Failed { .. } => "cleanup failed".to_owned(),
        Cleanup::Done { .. } => match &proof.tree_exit {
            TreeExit::Alive { .. } => "descendants_alive".to_owned(),
            TreeExit::Unverified => "reclaim_unverified".to_owned(),
            _ => "reclaim_unconfirmed".to_owned(),
        },
        _ => "reclaim_unverified".to_owned(),
    }
}

/// Validate an explicit [`PromptPermissionScope`] before admitting a turn.
///
/// ACP enforces `PermissionMode::DenyAll` with a fail-closed approval handler
/// and ignores explicit scopes. Claude/Codex native providers reject any
/// explicit scope. DSH and all other providers allow only the all-false
/// deny-all scope.
pub(crate) fn validate_prompt_permission_scope(
    provider_id: &ProviderId,
    driver_id: Option<DriverId>,
    scope: Option<PromptPermissionScope>,
) -> HostResult<()> {
    let Some(scope) = scope else {
        return Ok(());
    };
    if matches!(driver_id, Some(DriverId::Acp)) {
        return Ok(());
    }
    if matches!(driver_id, Some(DriverId::Claude | DriverId::Codex))
        || matches!(provider_id.0.as_str(), "claude-native" | "codex-native")
    {
        return Err(HostError::capability_unsupported(
            provider_id.clone(),
            "permission_scope",
            "claude/codex native providers reject explicit PromptPermissionScope",
        ));
    }
    if matches!(driver_id, Some(DriverId::Dsh)) || provider_id.0 == "dsh-native" {
        return if !scope.allow_read && !scope.allow_write && !scope.allow_destructive {
            Ok(())
        } else {
            Err(HostError::capability_unsupported(
                provider_id.clone(),
                "permission_scope",
                "dsh native provider accepts only the all-false deny-all PromptPermissionScope",
            ))
        };
    }
    if !scope.allow_read && !scope.allow_write && !scope.allow_destructive {
        Ok(())
    } else {
        Err(HostError::capability_unsupported(
            provider_id.clone(),
            "permission_scope",
            "provider enforces DenyAll and rejects non-deny-all PromptPermissionScope",
        ))
    }
}

fn prompt_text(content: Vec<HostContentBlock>) -> String {
    content
        .into_iter()
        .filter_map(|block| match block {
            HostContentBlock::Text { text } => Some(text),
            HostContentBlock::ResourceLink { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Enable Linux `PR_SET_CHILD_SUBREAPER` so orphan provider descendants are
/// reparented to this host for deterministic reclaim.
///
/// # Errors
///
/// Returns a mapped [`HostError`] on Linux when the syscall is refused (for
/// example under seccomp). Always returns `Ok(())` on non-Linux platforms.
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::missing_const_for_fn) // Linux invokes PR_SET_CHILD_SUBREAPER; keep signature consistent
)]
pub fn enable_host_child_subreaper() -> HostResult<()> {
    #[cfg(target_os = "linux")]
    {
        ::agents_hub::enable_child_subreaper()
            .map_err(|refused| refusal_to_host_error(&refused, "reclaim"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

/// Validate a structured-output JSON schema against `agents-hub`'s portable
/// strict-object subset.
///
/// # Errors
///
/// Returns a mapped [`HostError`] when the schema leaves the portable subset.
pub fn validate_structured_output_schema(schema: &serde_json::Value) -> HostResult<()> {
    ::agents_hub::validate_portable_output_schema(schema)
        .map_err(|refused| refusal_to_host_error(&refused, "schema_validation"))
}

fn refusal_to_host_error(refused: &Refused, fallback_stage: &str) -> HostError {
    let stage = discovery::refusal_stage_or(refused, fallback_stage);
    tracing::warn!(
        target: "nexus_core::host::refusal",
        refusal_code = refused.code.as_str(),
        recovery_class = refused.code.recovery_class().as_str(),
        stage = stage,
        exit_code = refused.exit_code(),
        protocol_code = refused.protocol_code(),
        prompt_dispatched = refused.prompt_dispatched,
        "agents-hub refused operation"
    );
    let message = discovery::safe_refusal_message(refused);
    let diagnostic = discovery::format_sanitized_diagnostic(refused);
    let message_with_diagnostic = discovery::safe_refusal_message_with_diagnostic(refused);
    match refused.code {
        Refusal::Timeout => HostError::timeout(stage, message_with_diagnostic),
        Refusal::SpawnFailed => HostError::launch_failed("agents-hub", message, Some(diagnostic)),
        Refusal::Cancelled => HostError::cancelled(message_with_diagnostic),
        Refusal::DescendantsAlive | Refusal::ReclaimUnverified => {
            HostError::cleanup_unconfirmed(message_with_diagnostic)
        }
        Refusal::InvalidInput => HostError::policy_denied(message_with_diagnostic),
        Refusal::Unsupported | Refusal::CapabilityUnproven => {
            HostError::capability_unsupported("agents-hub", stage, message_with_diagnostic)
        }
        Refusal::NotInstalled
        | Refusal::UntrustedFile
        | Refusal::UnknownRuntime
        | Refusal::HandleClosed => {
            HostError::provider_unavailable("agents-hub", message_with_diagnostic)
        }
        _ => HostError::protocol_error(message, Some(diagnostic)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::host::types::{
        DiscoverySource, LaunchStrategy, ProtocolKind, ProviderHealth, TrustLevel,
    };
    use agents_hub::{
        AbortObservation, ApprovalKind, Attestation, Capabilities, CapabilitySupport,
        CapabilitySupportSet, Driver, DriverId, FailureStage, HostAuthStatus, LeaderExit,
        ProbeReport, ProfileBinding, PureReasoningSupport, ReclaimReason, RuntimeRegistry, Sdk,
        SessionHandle, SessionOptions, StopReason, StructuredShotSupport, Survivor, ToolCallStatus,
        Transport, TurnOutcome, VerifiedRuntime,
    };
    use nexus_contracts::generated::core::provider_host_event::ProviderHostEventFinishReason;

    fn temp_runtime(root: &Path, config: AgentHostConfig) -> HubRuntime {
        HubRuntime::new(AgentsHub::with_drivers(Vec::new(), root), config)
    }

    fn owner(creator: &str, workspace_root: &Path) -> SessionOwner {
        SessionOwner {
            creator_id: creator.to_owned(),
            workspace_root: workspace_root.to_path_buf(),
            orchestration_run_id: None,
        }
    }

    fn confirmed_proof() -> ReclaimProof {
        ReclaimProof::new(
            Some(42),
            ReclaimReason::Shutdown,
            LeaderExit::Exited,
            TreeExit::Gone,
            AbortObservation::NotRequested,
            Cleanup::Done {
                escalated_to_kill: false,
            },
        )
    }

    fn never_spawned_proof() -> ReclaimProof {
        ReclaimProof::new(
            None,
            ReclaimReason::Shutdown,
            LeaderExit::NotObserved,
            TreeExit::Gone,
            AbortObservation::NotRequested,
            Cleanup::NotNeeded,
        )
    }

    fn alive_proof() -> ReclaimProof {
        ReclaimProof::new(
            Some(42),
            ReclaimReason::Shutdown,
            LeaderExit::Exited,
            TreeExit::Alive {
                survivors: vec![Survivor::new(43, 42, "child")],
            },
            AbortObservation::Requested,
            Cleanup::Done {
                escalated_to_kill: true,
            },
        )
    }

    fn failed_proof() -> ReclaimProof {
        ReclaimProof::new(
            Some(42),
            ReclaimReason::Shutdown,
            LeaderExit::NotObserved,
            TreeExit::Gone,
            AbortObservation::Requested,
            Cleanup::Failed {
                detail: "cleanup failed".to_owned(),
            },
        )
    }

    fn is_terminal(event: &ProviderHostEvent) -> bool {
        matches!(
            event,
            ProviderHostEvent::OpFinished(_)
                | ProviderHostEvent::OpFailed(_)
                | ProviderHostEvent::SessionStopped(_)
        )
    }

    struct MockSession {
        handle: SessionHandle,
        capabilities: Capabilities,
        frames: Vec<TurnFrame>,
        stop: StopReason,
        turn_refusal: Option<(Refusal, String)>,
        set_model_supported: bool,
        hang_turn: bool,
        close_delay: Duration,
        turn_started: Arc<tokio::sync::Notify>,
        cancel_results: Mutex<VecDeque<Result<(), Refused>>>,
        close_results: Mutex<VecDeque<Result<ReclaimProof, Refused>>>,
        cancelled: AtomicBool,
        closed: AtomicBool,
    }

    impl MockSession {
        fn new(frames: Vec<TurnFrame>, stop: StopReason) -> Self {
            Self {
                handle: SessionHandle::mint(),
                capabilities: Capabilities {
                    streaming: true,
                    cancel: true,
                    permission_policy: false,
                    mcp_injection: false,
                    resume: true,
                },
                frames,
                stop,
                turn_refusal: None,
                set_model_supported: false,
                hang_turn: false,
                close_delay: Duration::ZERO,
                turn_started: Arc::new(tokio::sync::Notify::new()),
                cancel_results: Mutex::new(VecDeque::new()),
                close_results: Mutex::new(VecDeque::new()),
                cancelled: AtomicBool::new(false),
                closed: AtomicBool::new(false),
            }
        }

        fn with_turn_refusal(mut self, code: Refusal, message: &str) -> Self {
            self.turn_refusal = Some((code, message.to_owned()));
            self
        }

        const fn with_hanging_turn(mut self) -> Self {
            self.hang_turn = true;
            self
        }

        const fn with_close_delay(mut self, delay: Duration) -> Self {
            self.close_delay = delay;
            self
        }

        const fn with_set_model_supported(mut self) -> Self {
            self.set_model_supported = true;
            self
        }

        fn with_cancel_results(self, results: Vec<Result<(), Refused>>) -> Self {
            *self.cancel_results.lock().expect("cancel results") = results.into();
            self
        }

        fn with_close_results(self, results: Vec<Result<ReclaimProof, Refused>>) -> Self {
            *self.close_results.lock().expect("close results") = results.into();
            self
        }
    }

    #[async_trait]
    impl Session for MockSession {
        fn id(&self) -> SessionHandle {
            self.handle.clone()
        }

        fn capabilities(&self) -> Capabilities {
            self.capabilities
        }

        async fn attest(&self) -> Result<Attestation, Refused> {
            Err(Refusal::Unsupported.into())
        }

        async fn turn(
            &self,
            _request: TurnRequest,
            sink: &mut dyn FrameSink,
        ) -> Result<TurnOutcome, Refused> {
            if self.hang_turn {
                self.turn_started.notify_one();
                return std::future::pending::<Result<TurnOutcome, Refused>>().await;
            }
            for frame in &self.frames {
                sink.push(frame.clone())?;
            }
            if let Some((code, message)) = &self.turn_refusal {
                return Err(Refused::new(*code, message.clone()));
            }
            Ok(TurnOutcome {
                stop: self.stop,
                usage: None,
            })
        }

        async fn set_model(&self, _selection: ModelSelection) -> Result<(), Refused> {
            if self.set_model_supported {
                Ok(())
            } else {
                Err(Refusal::Unsupported.into())
            }
        }

        async fn cancel(&self) -> Result<(), Refused> {
            self.cancelled.store(true, Ordering::SeqCst);
            self.cancel_results
                .lock()
                .expect("cancel results")
                .pop_front()
                .unwrap_or(Ok(()))
        }

        async fn close(&self) -> Result<ReclaimProof, Refused> {
            self.closed.store(true, Ordering::SeqCst);
            if !self.close_delay.is_zero() {
                tokio::time::sleep(self.close_delay).await;
            }
            self.close_results
                .lock()
                .expect("close results")
                .pop_front()
                .unwrap_or(Ok(confirmed_proof()))
        }
    }

    #[tokio::test]
    async fn ownership_rejects_cwd_outside_workspace_and_foreign_owner_before_spawn() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let host_root = tmp.path().join("host");
        let creator_ws = host_root.join("creator-a");
        let other_ws = host_root.join("creator-b");
        std::fs::create_dir_all(&creator_ws).expect("creator ws");
        std::fs::create_dir_all(&other_ws).expect("other ws");
        let runtime = temp_runtime(&host_root, AgentHostConfig::default());
        let handle = RuntimeHandle::mint();
        let valid_owner = owner("creator-a", &creator_ws);

        let err = runtime
            .open_session(&handle, &valid_owner, &other_ws)
            .await
            .expect_err("cwd outside owner workspace must be rejected");
        assert_eq!(err.category(), "owner_workspace_mismatch");
        assert_eq!(runtime.session_count(), 0);

        let foreign_root = tmp.path().join("foreign");
        std::fs::create_dir_all(&foreign_root).expect("foreign root");
        let foreign_owner = owner("creator-x", &foreign_root);
        let err = runtime
            .open_session(&handle, &foreign_owner, &foreign_root)
            .await
            .expect_err("foreign owner must be rejected");
        assert_eq!(err.category(), "policy_denied");

        let blank_owner = owner("   ", &creator_ws);
        let err = runtime
            .open_session(&handle, &blank_owner, &creator_ws)
            .await
            .expect_err("blank creator must be rejected");
        assert_eq!(err.category(), "policy_denied");

        let traversal = creator_ws.join("..").join("creator-b");
        let err = runtime
            .open_session(&handle, &valid_owner, &traversal)
            .await
            .expect_err("traversal cwd must be rejected");
        assert_eq!(err.category(), "policy_denied");

        assert_eq!(runtime.session_count(), 0);
    }

    #[tokio::test]
    async fn approval_handler_denies_every_request_and_errors_stay_closed() {
        let handler = FailClosedApprovalHandler;
        for kind in [
            ApprovalKind::ToolCall,
            ApprovalKind::CommandExecution,
            ApprovalKind::FileChange,
            ApprovalKind::Permissions,
            ApprovalKind::UserInput,
            ApprovalKind::Other,
        ] {
            let request = ApprovalRequest::new("req-1", kind, "test");
            let decision = handler
                .approve(request)
                .await
                .expect("deny is not an error");
            assert!(matches!(decision, ApprovalDecision::DenyOnce));
        }

        assert!(matches!(
            fail_closed_decision(&Err(Refused::new(Refusal::Timeout, "timeout"))),
            ApprovalDecision::DenyOnce
        ));
        assert!(matches!(
            fail_closed_decision(&Ok(ApprovalDecision::AllowOnce)),
            ApprovalDecision::DenyOnce
        ));
        assert!(matches!(
            fail_closed_decision(&Ok(ApprovalDecision::AllowAlways)),
            ApprovalDecision::DenyOnce
        ));
        assert!(matches!(
            fail_closed_decision(&Ok(ApprovalDecision::Cancel)),
            ApprovalDecision::Cancel
        ));
        assert!(matches!(
            fail_closed_decision(&Ok(ApprovalDecision::DenyAlways)),
            ApprovalDecision::DenyAlways
        ));
    }

    #[test]
    fn session_options_are_agentic_deny_all_with_fail_closed_handler() {
        let config = AgentHostConfig::default();
        let options = session_options(Path::new("/tmp/work"), &config);
        assert!(matches!(options.profile, SessionProfile::Agentic));
        assert!(matches!(options.permission_mode, PermissionMode::DenyAll));
        assert!(options.approval_handler.is_some());
        assert_eq!(
            options.timeout,
            Some(Duration::from_millis(config.timeouts.prompt_ms))
        );
        assert_eq!(options.cwd, PathBuf::from("/tmp/work"));
    }

    #[tokio::test]
    async fn turn_maps_frames_to_wire_events_with_exactly_one_terminal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let session = MockSession::new(
            vec![
                TurnFrame::Text {
                    delta: "hello".into(),
                },
                TurnFrame::Thought {
                    delta: "think".into(),
                },
                TurnFrame::ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    input: serde_json::json!({"path": "a"}),
                },
                TurnFrame::ToolCallUpdate {
                    id: "call-1".into(),
                    output: "done".into(),
                    status: Some(ToolCallStatus::Completed),
                    is_error: Some(false),
                    exit_code: Some(0),
                    diff: None,
                },
                TurnFrame::Status {
                    message: "working".into(),
                },
                TurnFrame::Plan {
                    text: "plan".into(),
                },
            ],
            StopReason::EndTurn,
        );
        let session_id =
            runtime.insert_test_session(owner("creator-a", tmp.path()), Arc::new(session));
        let op_id = HostOperationId::new();

        let events = runtime
            .run_turn(&session_id, &op_id, "prompt".into())
            .await
            .expect("turn succeeds");

        assert!(matches!(
            events.first(),
            Some(ProviderHostEvent::OpStarted(_))
        ));
        assert_eq!(events.iter().filter(|event| is_terminal(event)).count(), 1);
        assert!(events.last().is_some_and(is_terminal));
        assert!(matches!(
            &events[1],
            ProviderHostEvent::MessageDelta(event) if event.text == "hello"
        ));
        assert!(matches!(
            &events[2],
            ProviderHostEvent::ThoughtDelta(event) if event.text == "think"
        ));
        assert!(matches!(
            &events[3],
            ProviderHostEvent::ToolCall(event)
                if event.tool_call_id == "call-1" && event.tool_name == "read"
        ));
        assert!(matches!(
            &events[4],
            ProviderHostEvent::ToolCallUpdate(event) if event.content == "done"
        ));
        assert!(matches!(
            &events[5],
            ProviderHostEvent::Status(event) if event.message == "working"
        ));
        assert!(matches!(
            &events[6],
            ProviderHostEvent::PlanUpdate(event) if event.content == "plan"
        ));
        match events.last().expect("terminal") {
            ProviderHostEvent::OpFinished(event) => {
                assert_eq!(event.session_id, session_id.to_string());
                assert_eq!(event.op_id, op_id.to_string());
                assert!(matches!(
                    event.reason,
                    ProviderHostEventFinishReason::EndTurn
                ));
            }
            other => panic!("expected OpFinished, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn refused_turn_emits_one_failed_terminal_after_partial_frames() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let session = MockSession::new(
            vec![TurnFrame::Text {
                delta: "partial".into(),
            }],
            StopReason::EndTurn,
        )
        .with_turn_refusal(Refusal::Timeout, "deadline elapsed");
        let session_id =
            runtime.insert_test_session(owner("creator-a", tmp.path()), Arc::new(session));
        let op_id = HostOperationId::new();

        let events = runtime
            .run_turn(&session_id, &op_id, "prompt".into())
            .await
            .expect("refused turn is still a terminal event stream");

        assert!(matches!(
            events.first(),
            Some(ProviderHostEvent::OpStarted(_))
        ));
        assert!(matches!(
            &events[1],
            ProviderHostEvent::MessageDelta(event) if event.text == "partial"
        ));
        assert_eq!(events.iter().filter(|event| is_terminal(event)).count(), 1);
        match events.last().expect("terminal") {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.session_id, session_id.to_string());
                assert_eq!(event.op_id, op_id.to_string());
                assert_eq!(event.error_category, "timeout");
                assert_eq!(event.error_message, "deadline elapsed");
            }
            other => panic!("expected OpFailed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn every_active_operation_is_tracked_when_session_allows_multiple_ops() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let config = AgentHostConfig {
            max_ops_per_session: 2,
            ..AgentHostConfig::default()
        };
        let runtime = temp_runtime(tmp.path(), config);
        let mock = Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn).with_hanging_turn());
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock);
        let first = HostOperationId::new();
        let second = HostOperationId::new();
        let stream_a = runtime
            .exec(
                session_id.clone(),
                HostOperation::Prompt {
                    op_id: first.clone(),
                    content: vec![HostContentBlock::Text {
                        text: "first".to_string(),
                    }],
                    permission_scope: None,
                },
            )
            .await
            .expect("first op starts");
        let stream_b = runtime
            .exec(
                session_id.clone(),
                HostOperation::Prompt {
                    op_id: second.clone(),
                    content: vec![HostContentBlock::Text {
                        text: "second".to_string(),
                    }],
                    permission_scope: None,
                },
            )
            .await
            .expect("second op starts");

        let sessions = runtime.list_sessions().await.expect("sessions");
        let session = sessions
            .iter()
            .find(|session| session.id == session_id)
            .expect("session row");
        assert_eq!(session.active_op_ids, vec![first.clone(), second.clone()]);
        assert_eq!(session.active_op_id.as_ref(), Some(&first));
        assert!(matches!(&session.state, SessionState::Busy(op) if op == &first));
        assert!(session.has_active_op(&first));
        assert!(session.has_active_op(&second));
        assert_eq!(runtime.health().await.expect("health").active_operations, 2);
        let err = runtime
            .exec(
                session_id.clone(),
                HostOperation::Prompt {
                    op_id: HostOperationId::new(),
                    content: vec![],
                    permission_scope: None,
                },
            )
            .await
            .err()
            .expect("the session op limit still bounds concurrent ops");
        assert_eq!(err.category(), "policy_denied");

        drop(stream_a);
        drop(stream_b);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let sessions = runtime.list_sessions().await.expect("sessions");
                if sessions
                    .iter()
                    .all(|session| session.active_op_ids.is_empty())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both op slots are released");
    }

    #[tokio::test]
    async fn close_timeout_keeps_the_retained_owner_and_retry_confirms() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let config = AgentHostConfig {
            timeouts: crate::host::types::TimeoutConfig {
                shutdown_ms: 20,
                ..crate::host::types::TimeoutConfig::default()
            },
            ..AgentHostConfig::default()
        };
        let runtime = temp_runtime(tmp.path(), config);
        let mock = Arc::new(
            MockSession::new(Vec::new(), StopReason::EndTurn)
                .with_close_delay(Duration::from_millis(80)),
        );
        let session: Arc<dyn Session> = mock.clone();
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), session);

        let first = runtime
            .close_session(&session_id)
            .await
            .expect("first close");
        assert!(
            !first.is_confirmed(),
            "a close past the budget is unconfirmed"
        );
        assert!(matches!(
            &first.state,
            ReclaimState::Unconfirmed {
                retryable: true,
                ..
            }
        ));
        assert!(
            runtime.contains_session(&session_id),
            "the session stays retained while the close owner runs"
        );

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let retry = runtime
                    .close_session(&session_id)
                    .await
                    .expect("retry close");
                if retry.is_confirmed() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the retained close owner confirms on retry");
        assert!(!runtime.contains_session(&session_id));
        assert!(mock.closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancel_and_close_keep_unconfirmed_cleanup_retained_until_confirmed() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let mock = Arc::new(
            MockSession::new(Vec::new(), StopReason::EndTurn)
                .with_cancel_results(vec![
                    Err(Refused::new(Refusal::Timeout, "cancel deadline")),
                    Ok(()),
                ])
                .with_close_results(vec![
                    Err(Refused::new(Refusal::ReclaimUnverified, "reclaim")),
                    Ok(alive_proof()),
                    Ok(confirmed_proof()),
                ]),
        );
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock.clone());

        let err = runtime
            .cancel_session(&session_id)
            .await
            .expect_err("first cancel refusal");
        assert_eq!(err.category(), "operation_timeout");
        assert!(mock.cancelled.load(Ordering::SeqCst));
        runtime
            .cancel_session(&session_id)
            .await
            .expect("second cancel confirms");

        let result = runtime
            .close_session(&session_id)
            .await
            .expect("close result");
        assert!(!result.is_confirmed());
        assert!(matches!(
            result.state,
            ReclaimState::Unconfirmed {
                retryable: true,
                ..
            }
        ));
        let report = result.close_report();
        assert!(!report.cleanup_confirmed);
        assert!(matches!(report.state, CoreCloseReportState::Interrupted));
        assert!(runtime.contains_session(&session_id));

        let result = runtime
            .close_session(&session_id)
            .await
            .expect("retry close result");
        assert!(!result.is_confirmed());
        assert!(matches!(
            &result.state,
            ReclaimState::Unconfirmed { retryable: true, detail } if detail == "descendants_alive"
        ));
        assert!(runtime.contains_session(&session_id));

        let result = runtime
            .close_session(&session_id)
            .await
            .expect("confirmed close result");
        assert!(result.is_confirmed());
        assert!(!runtime.contains_session(&session_id));
        let report = result.close_report();
        assert!(report.cleanup_confirmed);
        assert!(matches!(report.state, CoreCloseReportState::Closed));
        assert!(mock.closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn set_model_uses_caller_op_id_and_maps_unsupported_to_capability_unsupported() {
        use futures_util::StreamExt;

        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let supported = runtime.insert_test_session(
            owner("creator-a", tmp.path()),
            Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn).with_set_model_supported()),
        );
        let op_id = HostOperationId::new();
        let mut stream = runtime
            .exec(
                supported.clone(),
                HostOperation::SetModel {
                    op_id: op_id.clone(),
                    model: "model-b".into(),
                },
            )
            .await
            .expect("supported set_model starts");
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("event"));
        }
        assert_eq!(events.len(), 2);
        match &events[0] {
            ProviderHostEvent::OpStarted(event) => assert_eq!(event.op_id, op_id.to_string()),
            other => panic!("expected OpStarted, got {other:?}"),
        }
        match &events[1] {
            ProviderHostEvent::OpFinished(event) => assert_eq!(event.op_id, op_id.to_string()),
            other => panic!("expected OpFinished, got {other:?}"),
        }

        let unsupported = runtime.insert_test_session(
            owner("creator-a", tmp.path()),
            Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn)),
        );
        let err = runtime
            .exec(
                unsupported,
                HostOperation::SetModel {
                    op_id: HostOperationId::new(),
                    model: "model-b".into(),
                },
            )
            .await
            .err()
            .expect("unsupported set_model is refused");
        assert_eq!(err.category(), "capability_unsupported");
    }

    #[test]
    fn reclaim_proof_requires_gone_tree_and_finished_cleanup() {
        assert!(reclaim_confirmed(&confirmed_proof()));
        assert!(reclaim_confirmed(&never_spawned_proof()));
        assert!(!reclaim_confirmed(&alive_proof()));
        assert!(!reclaim_confirmed(&failed_proof()));
        assert!(!reclaim_confirmed(&ReclaimProof::new(
            Some(1),
            ReclaimReason::Shutdown,
            LeaderExit::NotObserved,
            TreeExit::Gone,
            AbortObservation::NotRequested,
            Cleanup::NotNeeded,
        )));
        assert!(!reclaim_confirmed(&ReclaimProof::new(
            None,
            ReclaimReason::Shutdown,
            LeaderExit::NotObserved,
            TreeExit::Unverified,
            AbortObservation::NotRequested,
            Cleanup::NotNeeded,
        )));
    }

    #[tokio::test]
    async fn session_and_op_caps_are_enforced_before_provider_work() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let config = AgentHostConfig {
            max_sessions: 0,
            ..AgentHostConfig::default()
        };
        let runtime = temp_runtime(tmp.path(), config);
        let err = runtime
            .open_session(
                &RuntimeHandle::mint(),
                &owner("creator-a", tmp.path()),
                tmp.path(),
            )
            .await
            .expect_err("session cap must reject before open");
        assert_eq!(err.category(), "policy_denied");

        let config = AgentHostConfig {
            max_ops_per_session: 0,
            ..AgentHostConfig::default()
        };
        let runtime = temp_runtime(tmp.path(), config);
        let session_id = runtime.insert_test_session(
            owner("creator-a", tmp.path()),
            Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn)),
        );
        let capabilities = runtime
            .session_capabilities(&session_id)
            .expect("session capabilities");
        assert!(capabilities.text_prompt);
        assert!(capabilities.streaming);
        assert!(capabilities.cancellation);
        assert!(capabilities.session_restore);
        assert!(!capabilities.structured_tool_calls);
        assert!(!capabilities.mcp_http);
        assert!(!capabilities.set_model);

        let err = runtime
            .run_turn(&session_id, &HostOperationId::new(), "prompt".into())
            .await
            .expect_err("op cap must reject before turn");
        assert_eq!(err.category(), "policy_denied");
    }

    #[test]
    fn negotiate_capabilities_maps_unknown_runtime_refusal() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let err = runtime
            .negotiate_capabilities(&RuntimeHandle::mint())
            .expect_err("unknown runtime must be refused");
        assert_eq!(err.category(), "provider_unavailable");
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, contents).expect("write fixture");
        let mut perms = std::fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("set executable");
    }

    #[cfg(not(unix))]
    fn write_executable(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write fixture");
    }

    #[derive(Default)]
    struct CapturedOpen {
        canonical: Option<PathBuf>,
        env: Vec<(String, String)>,
        mcp_servers: Vec<(String, String)>,
    }

    struct ProbeDriver {
        host_auth: HostAuthStatus,
        probe_error: Option<Refusal>,
        open_refusal: Option<Refusal>,
        turn_refusal: Option<Refusal>,
        transport: Transport,
        captured: Arc<Mutex<CapturedOpen>>,
    }

    impl ProbeDriver {
        fn ready() -> Self {
            Self {
                host_auth: HostAuthStatus::Ready,
                probe_error: None,
                open_refusal: None,
                turn_refusal: None,
                transport: Transport::Acp { args: Vec::new() },
                captured: Arc::new(Mutex::new(CapturedOpen::default())),
            }
        }

        fn with_transport(mut self, transport: Transport) -> Self {
            self.transport = transport;
            self
        }

        fn captured(&self) -> Arc<Mutex<CapturedOpen>> {
            Arc::clone(&self.captured)
        }

        fn with_probe_error(mut self, code: Refusal) -> Self {
            self.probe_error = Some(code);
            self
        }

        fn with_open_refusal(mut self, code: Refusal) -> Self {
            self.open_refusal = Some(code);
            self
        }

        fn with_turn_refusal(mut self, code: Refusal) -> Self {
            self.turn_refusal = Some(code);
            self
        }
    }

    #[async_trait]
    impl Driver for ProbeDriver {
        fn id(&self) -> DriverId {
            DriverId::Acp
        }

        fn transport(&self) -> Transport {
            self.transport.clone()
        }

        fn declared(&self) -> Capabilities {
            Capabilities {
                streaming: true,
                cancel: true,
                permission_policy: false,
                mcp_injection: false,
                resume: true,
            }
        }

        fn supports_session_env(&self) -> bool {
            true
        }

        fn support(&self) -> CapabilitySupportSet {
            let mut declared = self.declared();
            declared.mcp_injection = true;
            CapabilitySupportSet::from_capabilities(declared)
        }

        async fn probe(
            &self,
            runtime: &RuntimeHandle,
            _registry: &RuntimeRegistry,
            profile: SessionProfile,
        ) -> Result<ProbeReport, Refused> {
            if let Some(code) = self.probe_error {
                return Err(Refused::new(code, "mock probe refusal"));
            }
            let declared = self.declared();
            Ok(ProbeReport::new(
                runtime.clone(),
                DriverId::Acp,
                profile,
                declared,
                CapabilitySupportSet::from_capabilities(declared),
                vec![SessionProfile::Agentic],
                PureReasoningSupport::all(CapabilitySupport::ProtocolUnsupported),
                StructuredShotSupport::all(CapabilitySupport::ProtocolUnsupported),
                self.host_auth,
                Duration::from_millis(1),
            ))
        }

        async fn open(
            &self,
            runtime: &RuntimeHandle,
            registry: &RuntimeRegistry,
            options: SessionOptions,
        ) -> Result<Box<dyn Session>, Refused> {
            if let Some(code) = self.open_refusal {
                return Err(Refused::new(code, "mock open refusal"));
            }
            if let Ok(verified) = registry.resolve(runtime) {
                if let Ok(mut captured) = self.captured.lock() {
                    captured.canonical = Some(verified.canonical.clone());
                    captured.env = options.env.clone();
                    captured.mcp_servers = options
                        .mcp_servers
                        .iter()
                        .map(|server| {
                            let transport = match &server.transport {
                                McpTransport::Stdio {
                                    command,
                                    args,
                                    env_keys,
                                } => format!(
                                    "stdio:{command}:{}:{}",
                                    args.join(","),
                                    env_keys.join(",")
                                ),
                                McpTransport::Http { url, .. } => format!("http:{url}"),
                                McpTransport::Sse { url, .. } => format!("sse:{url}"),
                                _ => "unknown".to_string(),
                            };
                            (server.name.clone(), transport)
                        })
                        .collect();
                }
            }
            let mut session = MockSession::new(Vec::new(), StopReason::EndTurn);
            if let Some(code) = self.turn_refusal {
                session = session.with_turn_refusal(code, "mock turn refusal");
            }
            Ok(Box::new(session))
        }
    }

    fn catalog_entry(provider_id: &ProviderId) -> ProviderCatalogEntry {
        ProviderCatalogEntry {
            provider_id: provider_id.clone(),
            display_name: provider_id.0.clone(),
            protocol_kind: ProtocolKind::Acp,
            launch: LaunchStrategy::Acp {
                command: "/bin/true".to_string(),
                args: Vec::new(),
                env: HashMap::new(),
            },
            source: DiscoverySource::Config,
            trust: TrustLevel::Explicit,
            capabilities: CapabilityDescriptor::acp_full(),
            health: discovery::candidate_unavailable_health(
                provider_id,
                "configured candidate; bounded probe required",
            ),
        }
    }

    fn probed_runtime(root: &Path, driver: ProbeDriver) -> (HubRuntime, ProviderId) {
        probed_runtime_with_config(root, driver, AgentHostConfig::default())
    }

    fn probed_runtime_with_config(
        root: &Path,
        driver: ProbeDriver,
        config: AgentHostConfig,
    ) -> (HubRuntime, ProviderId) {
        let path = root.join("mock-agent");
        write_executable(&path, "stub executable\n");
        let driver: Arc<dyn Driver> = Arc::new(driver);
        let binding = ProfileBinding::new(
            "agentic".to_string(),
            vec![SessionProfile::Agentic],
            driver.transport(),
        );
        let verified = VerifiedRuntime::verify("mock-acp".to_string(), vec![binding], None, &path)
            .expect("verify fixture runtime");
        let hub = AgentsHub::with_drivers(vec![driver], root.to_path_buf());
        let handle = hub.registry().issue(verified);
        let runtime = HubRuntime::new(hub, config);
        let provider_id = ProviderId::new("mock-acp");
        runtime.register_runtime(provider_id.0.clone(), handle);
        runtime.set_catalog(vec![catalog_entry(&provider_id)]);
        (runtime, provider_id)
    }

    fn create_request(
        provider_id: &ProviderId,
        owner: &SessionOwner,
        cwd: &Path,
    ) -> CreateSessionRequest {
        CreateSessionRequest {
            provider_id: provider_id.clone(),
            cwd: cwd.to_path_buf(),
            model: None,
            mode: None,
            mcp_servers: Vec::new(),
            metadata: serde_json::Value::Null,
            owner: owner.clone(),
        }
    }

    async fn catalog_health(runtime: &HubRuntime, provider_id: &ProviderId) -> ProviderHealth {
        runtime
            .provider_catalog()
            .await
            .expect("catalog")
            .find(provider_id)
            .expect("provider in catalog")
            .health
            .clone()
    }

    #[tokio::test]
    async fn readiness_probe_updates_catalog_health_and_ownerless_marks_unavailable() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let (runtime, provider_id) = probed_runtime(&root, ProbeDriver::ready());
        let probe_owner = owner("creator-a", &root);

        runtime
            .apply_readiness_probe(Some(&probe_owner))
            .await
            .expect("probe");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(health.available);
        assert!(health.latency_ms.is_some());
        assert_eq!(
            health.message.as_deref(),
            Some("initialize handshake succeeded")
        );

        runtime
            .apply_readiness_probe(None)
            .await
            .expect("ownerless probe");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(!health.available);
        assert!(health.latency_ms.is_none());
        assert_eq!(health.message.as_deref(), Some("probe_context_unavailable"));
    }

    #[tokio::test]
    async fn readiness_probe_keeps_unavailable_host_auth_and_refusal_unavailable() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let probe_owner = owner("creator-a", &root);

        let (runtime, provider_id) = probed_runtime(
            &root,
            ProbeDriver {
                host_auth: HostAuthStatus::Unavailable,
                ..ProbeDriver::ready()
            },
        );
        runtime
            .apply_readiness_probe(Some(&probe_owner))
            .await
            .expect("probe");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(!health.available);
        assert_eq!(health.message.as_deref(), Some("host_auth_unavailable"));

        let (runtime, provider_id) = probed_runtime(
            &root,
            ProbeDriver::ready().with_probe_error(Refusal::ReclaimUnverified),
        );
        runtime
            .apply_readiness_probe(Some(&probe_owner))
            .await
            .expect("probe");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(!health.available);
        assert_eq!(health.message.as_deref(), Some("cleanup unconfirmed"));

        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let foreign = owner("creator-a", &outside);
        let err = runtime
            .apply_readiness_probe(Some(&foreign))
            .await
            .expect_err("foreign owner workspace must be refused");
        assert_eq!(err.category(), "policy_denied");
    }

    #[tokio::test]
    async fn launch_class_failure_invalidates_health_and_prompt_timeout_does_not() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let owner = owner("creator-a", &root);

        let (runtime, provider_id) = probed_runtime(
            &root,
            ProbeDriver::ready().with_open_refusal(Refusal::SpawnFailed),
        );
        runtime
            .apply_readiness_probe(Some(&owner))
            .await
            .expect("probe");
        assert!(catalog_health(&runtime, &provider_id).await.available);
        let err = runtime
            .create_session(create_request(&provider_id, &owner, &root))
            .await
            .expect_err("launch failure must be refused");
        assert_eq!(err.category(), "launch_failed");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(!health.available);
        assert_eq!(health.message.as_deref(), Some("launch failed"));

        let (runtime, provider_id) = probed_runtime(
            &root,
            ProbeDriver::ready().with_turn_refusal(Refusal::Timeout),
        );
        runtime
            .apply_readiness_probe(Some(&owner))
            .await
            .expect("probe");
        let session = runtime
            .create_session(create_request(&provider_id, &owner, &root))
            .await
            .expect("session");
        let events = runtime
            .run_turn(&session.id, &HostOperationId::new(), "prompt".into())
            .await
            .expect("prompt timeout maps to a terminal event");
        assert!(events.iter().any(is_terminal));
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(
            health.available,
            "a prompt-content timeout must not invalidate a probed-ready provider"
        );

        let (runtime, provider_id) = probed_runtime(
            &root,
            ProbeDriver::ready().with_turn_refusal(Refusal::DescendantsAlive),
        );
        runtime
            .apply_readiness_probe(Some(&owner))
            .await
            .expect("probe");
        let session = runtime
            .create_session(create_request(&provider_id, &owner, &root))
            .await
            .expect("session");
        runtime
            .run_turn(&session.id, &HostOperationId::new(), "prompt".into())
            .await
            .expect("cleanup failure maps to a terminal event");
        let health = catalog_health(&runtime, &provider_id).await;
        assert!(!health.available);
        assert_eq!(health.message.as_deref(), Some("cleanup unconfirmed"));
    }

    #[tokio::test]
    async fn configured_native_provider_command_env_and_mcp_reach_opened_session() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let fixture = root.join("custom-claude");
        write_executable(&fixture, "#!/bin/sh\nexit 0\n");
        let canonical = std::fs::canonicalize(&fixture).expect("canonical");
        let config = AgentHostConfig {
            providers: vec![crate::host::types::ProviderConfig {
                id: "claude-native".to_string(),
                protocol: "native_cli".to_string(),
                command: Some(fixture.to_string_lossy().into_owned()),
                args: Vec::new(),
                env: HashMap::from([("CLAUDE_FIXTURE".to_string(), "enabled".to_string())]),
                enabled: true,
            }],
            ..AgentHostConfig::default()
        };
        let driver = ProbeDriver::ready().with_transport(Transport::NativeSdk {
            sdk: Sdk::Claude,
            args: Vec::new(),
        });
        let captured = driver.captured();
        let mut manifest = ::agents_hub::Discovery::builtin_manifest().expect("builtin manifest");
        for entry in &mut manifest.entries {
            if entry.id == "claude" {
                entry.command = Some("nexus-nonexistent-claude-fixture".to_string());
            }
        }
        let driver: Arc<dyn Driver> = Arc::new(driver);
        let hub = AgentsHub::with_drivers(vec![driver], root.clone()).with_manifest(manifest);
        let runtime = HubRuntime::new(hub, config);
        runtime.start_discovery().await.expect("discovery");

        let owner = owner("creator-a", &root);
        let mut request = create_request(&ProviderId::new("claude-native"), &owner, &root);
        request.mcp_servers = vec![
            McpServerConfig::Http {
                name: "probe-http".to_string(),
                url: "https://mcp.example/mcp".to_string(),
            },
            McpServerConfig::Stdio {
                name: "probe-stdio".to_string(),
                command: PathBuf::from("mcp-child"),
                args: vec!["--stdio".to_string()],
                env: HashMap::from([("PROBE_MARKER".to_string(), "1".to_string())]),
            },
        ];
        let session = runtime
            .create_session(request)
            .await
            .expect("configured native provider opens a session");
        assert_eq!(session.provider_id.0, "claude-native");

        let captured = captured.lock().expect("capture");
        assert_eq!(captured.canonical.as_deref(), Some(canonical.as_path()));
        assert_eq!(
            captured.env,
            vec![
                ("CLAUDE_FIXTURE".to_string(), "enabled".to_string()),
                ("PROBE_MARKER".to_string(), "1".to_string()),
            ]
        );
        assert_eq!(
            captured.mcp_servers,
            vec![
                (
                    "probe-http".to_string(),
                    "http:https://mcp.example/mcp".to_string()
                ),
                (
                    "probe-stdio".to_string(),
                    "stdio:mcp-child:--stdio:PROBE_MARKER".to_string()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn disabled_provider_cannot_start_by_known_id() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let config = AgentHostConfig {
            providers: vec![crate::host::types::ProviderConfig {
                id: "mock-acp".to_string(),
                protocol: "acp".to_string(),
                command: Some("/bin/true".to_string()),
                args: Vec::new(),
                env: HashMap::new(),
                enabled: false,
            }],
            ..AgentHostConfig::default()
        };
        let (runtime, provider_id) =
            probed_runtime_with_config(&root, ProbeDriver::ready(), config);
        let owner = owner("creator-a", &root);
        let err = runtime
            .create_session(create_request(&provider_id, &owner, &root))
            .await
            .expect_err("a disabled provider must not start");
        assert_eq!(err.category(), "policy_denied");
        assert_eq!(runtime.session_count(), 0);
    }

    #[tokio::test]
    async fn dropping_prompt_stream_cancels_abandoned_turn() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let mock = Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn).with_hanging_turn());
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock.clone());
        let op_id = HostOperationId::new();
        let stream = runtime
            .exec(
                session_id,
                HostOperation::Prompt {
                    op_id,
                    content: vec![HostContentBlock::Text {
                        text: "prompt".to_string(),
                    }],
                    permission_scope: None,
                },
            )
            .await
            .expect("prompt stream starts");
        tokio::time::timeout(Duration::from_secs(2), mock.turn_started.notified())
            .await
            .expect("turn must start");
        drop(stream);

        tokio::time::timeout(Duration::from_secs(2), async {
            while !mock.cancelled.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("dropping the stream must cancel the abandoned turn");

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let sessions = runtime.list_sessions().await.expect("sessions");
                if sessions
                    .iter()
                    .all(|session| session.active_op_id.is_none())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the operation slot must be released after cancellation");
    }

    #[tokio::test]
    async fn overflowing_turn_still_delivers_one_terminal_event() {
        use futures_util::StreamExt;

        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let frames: Vec<TurnFrame> = (0..(MAX_PENDING_MESSAGES_PER_OP + 8))
            .map(|index| TurnFrame::Text {
                delta: format!("delta-{index}"),
            })
            .collect();
        let mock = Arc::new(MockSession::new(frames, StopReason::EndTurn));
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock);
        let op_id = HostOperationId::new();
        let stream = runtime
            .exec(
                session_id.clone(),
                HostOperation::Prompt {
                    op_id: op_id.clone(),
                    content: vec![HostContentBlock::Text {
                        text: "prompt".to_string(),
                    }],
                    permission_scope: None,
                },
            )
            .await
            .expect("prompt stream starts");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let sessions = runtime.list_sessions().await.expect("sessions");
                if sessions
                    .iter()
                    .all(|session| session.active_op_ids.is_empty())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the overflowing turn finishes without blocking on the full queue");
        let events: Vec<ProviderHostEvent> = stream
            .map(|item| item.expect("stream item"))
            .collect()
            .await;
        assert!(
            matches!(events.first(), Some(ProviderHostEvent::OpStarted(_))),
            "turn starts with OpStarted: {} events",
            events.len()
        );
        assert_eq!(
            events.iter().filter(|event| is_terminal(event)).count(),
            1,
            "exactly one terminal after overflow"
        );
        assert!(
            events.last().is_some_and(is_terminal),
            "the terminal is the last event"
        );
        assert!(
            matches!(
                events.last(),
                Some(ProviderHostEvent::OpFailed(failed))
                    if failed.error_category == "provider_error"
            ),
            "overflow maps to one provider_error terminal: {:?}",
            events.last()
        );
    }

    #[tokio::test]
    async fn shutdown_latches_not_running_and_refuses_new_admission() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let mock = Arc::new(
            MockSession::new(Vec::new(), StopReason::EndTurn)
                .with_close_results(vec![Ok(alive_proof())]),
        );
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock);
        let err = runtime
            .shutdown()
            .await
            .expect_err("an unconfirmed close is reported");
        assert_eq!(err.category(), "cleanup_unconfirmed");
        let health = runtime.health().await.expect("health");
        assert!(!health.running, "shutdown latches the runtime not running");
        assert_eq!(
            health.active_sessions, 1,
            "the unconfirmed session stays retained"
        );

        let provider = ProviderId::new("mock-acp");
        let create = runtime
            .create_session(create_request(
                &provider,
                &owner("creator-a", tmp.path()),
                tmp.path(),
            ))
            .await
            .expect_err("a shut-down runtime refuses new sessions");
        assert_eq!(create.category(), "internal_host_error");
        assert!(
            create.to_string().contains("host not started"),
            "unexpected create error: {create}"
        );

        let exec = runtime
            .exec(
                session_id,
                HostOperation::Prompt {
                    op_id: HostOperationId::new(),
                    content: vec![HostContentBlock::Text {
                        text: "prompt".to_string(),
                    }],
                    permission_scope: None,
                },
            )
            .await
            .err()
            .expect("a shut-down runtime refuses new operations");
        assert_eq!(exec.category(), "internal_host_error");
        assert!(
            exec.to_string().contains("host not started"),
            "unexpected exec error: {exec}"
        );
    }

    #[tokio::test]
    async fn list_sessions_keeps_the_session_creation_timestamp() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let session_id = runtime.insert_test_session(
            owner("creator-a", tmp.path()),
            Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn)),
        );
        let first = runtime.list_sessions().await.expect("sessions");
        tokio::time::sleep(Duration::from_millis(2)).await;
        let second = runtime.list_sessions().await.expect("sessions");
        let first_row = first
            .iter()
            .find(|session| session.id == session_id)
            .expect("session row");
        let second_row = second
            .iter()
            .find(|session| session.id == session_id)
            .expect("session row");
        assert_eq!(
            first_row.created_at, second_row.created_at,
            "list_sessions must not fabricate created_at per query"
        );
    }

    #[test]
    fn refusal_to_host_error_preserves_failure_stage_and_diagnostic_codes() {
        let secret = "SECRET_PROMPT_SENTINEL_REFUSAL_883";
        for stage in FailureStage::ALL {
            let refused = Refused::new(Refusal::ProtocolError, secret).with_diagnostic(
                ::agents_hub::DiagnosticContext::new(*stage)
                    .with_exit_code(137)
                    .with_protocol_code(-32099),
            );
            let error = refusal_to_host_error(&refused, "fallback");
            assert_eq!(error.failure_stage(), Some(stage.as_str()));
            let source = error.diagnostic_source().expect("diagnostic source");
            assert!(source.contains("code=PROTOCOL_ERROR"));
            assert!(source.contains("exit_code=137"));
            assert!(source.contains("protocol_code=-32099"));
            assert!(!error.to_string().contains(secret));
        }

        let spawn = refusal_to_host_error(
            &Refused::new(Refusal::SpawnFailed, secret).with_diagnostic(
                ::agents_hub::DiagnosticContext::new(FailureStage::Spawn).with_exit_code(127),
            ),
            "fallback",
        );
        assert_eq!(spawn.category(), "launch_failed");
        assert_eq!(spawn.failure_stage(), Some("spawn"));
        assert!(!spawn.to_string().contains(secret));

        let timeout = refusal_to_host_error(
            &Refused::new(Refusal::Timeout, secret).with_stage(FailureStage::SessionNew),
            "fallback",
        );
        assert_eq!(timeout.category(), "operation_timeout");
        assert_eq!(timeout.failure_stage(), Some("session_new"));
        assert!(!timeout.to_string().contains(secret));
    }

    #[test]
    fn prompt_permission_scope_validation_is_fail_closed() {
        let deny_all = PromptPermissionScope {
            allow_read: false,
            allow_write: false,
            allow_destructive: false,
        };
        let allow_read = PromptPermissionScope {
            allow_read: true,
            allow_write: false,
            allow_destructive: false,
        };

        for (provider, driver) in [
            ("mock-acp", Some(DriverId::Acp)),
            ("claude-native", Some(DriverId::Claude)),
            ("codex-native", Some(DriverId::Codex)),
            ("dsh-native", Some(DriverId::Dsh)),
            ("pi", Some(DriverId::PiRpc)),
            ("test", None),
        ] {
            assert!(
                validate_prompt_permission_scope(&ProviderId::new(provider), driver, None).is_ok(),
                "None scope allowed for {provider}"
            );
        }

        // ACP ignores explicit PromptPermissionScope (enforces DenyAll internally).
        assert!(validate_prompt_permission_scope(
            &ProviderId::new("mock-acp"),
            Some(DriverId::Acp),
            Some(allow_read)
        )
        .is_ok());

        // Claude/Codex reject ANY explicit scope including deny-all.
        for (provider, driver) in [
            ("claude-native", Some(DriverId::Claude)),
            ("codex-native", Some(DriverId::Codex)),
            ("claude-native", None),
            ("codex-native", None),
        ] {
            let err = validate_prompt_permission_scope(
                &ProviderId::new(provider),
                driver,
                Some(deny_all),
            )
            .expect_err("claude/codex must reject explicit scope");
            assert_eq!(err.category(), "capability_unsupported");
        }

        // DSH, PiRpc, OmpRpc, OmpStructuredShot, and unknown drivers allow only deny-all.
        for (provider, driver) in [
            ("dsh-native", Some(DriverId::Dsh)),
            ("dsh-native", None),
            ("pi", Some(DriverId::PiRpc)),
            ("omp", Some(DriverId::OmpRpc)),
            ("omp", Some(DriverId::OmpStructuredShot)),
            ("test", None),
        ] {
            assert!(
                validate_prompt_permission_scope(
                    &ProviderId::new(provider),
                    driver,
                    Some(deny_all)
                )
                .is_ok(),
                "all-false deny-all allowed for {provider}"
            );
            let err = validate_prompt_permission_scope(
                &ProviderId::new(provider),
                driver,
                Some(allow_read),
            )
            .expect_err("non-deny-all scope must be rejected");
            assert_eq!(err.category(), "capability_unsupported");
        }
    }

    #[tokio::test]
    async fn rejected_permission_scope_consumes_no_op_slot_and_never_calls_turn() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let runtime = temp_runtime(tmp.path(), AgentHostConfig::default());
        let mock = Arc::new(MockSession::new(Vec::new(), StopReason::EndTurn).with_hanging_turn());
        let session_id = runtime.insert_test_session(owner("creator-a", tmp.path()), mock.clone());

        let err = runtime
            .exec(
                session_id.clone(),
                HostOperation::Prompt {
                    op_id: HostOperationId::new(),
                    content: vec![HostContentBlock::Text {
                        text: "prompt".to_string(),
                    }],
                    permission_scope: Some(PromptPermissionScope {
                        allow_read: true,
                        allow_write: false,
                        allow_destructive: false,
                    }),
                },
            )
            .await
            .err()
            .expect("non-deny-all scope must fail closed");
        assert_eq!(err.category(), "capability_unsupported");
        assert_eq!(runtime.health().await.expect("health").active_operations, 0);
        let sessions = runtime.list_sessions().await.expect("sessions");
        let session = sessions
            .iter()
            .find(|entry| entry.id == session_id)
            .expect("session row");
        assert_eq!(session.active_op_ids, Vec::<HostOperationId>::new());
        assert!(!mock.cancelled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn open_session_records_driver_and_supports_persist_session() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let (runtime, provider_id) = probed_runtime(&root, ProbeDriver::ready());
        let owner = owner("creator-a", &root);

        assert_eq!(
            runtime
                .provider_supported_profiles(&provider_id)
                .expect("supported profiles"),
            vec![SessionProfile::Agentic]
        );
        let adaptation = runtime
            .inspect_provider_profile(&provider_id, SessionProfile::Agentic)
            .expect("inspect profile");
        assert_eq!(adaptation.driver, Some(DriverId::Acp));

        let session = runtime
            .create_session(create_request(&provider_id, &owner, &root))
            .await
            .expect("open session");
        assert_eq!(runtime.session_supports_persist(&session.id), Some(false));
        let state = runtime.lock_state();
        let entry = state.entries.get(&session.id).expect("entry");
        assert_eq!(entry.driver_id, Some(DriverId::Acp));
        assert!(!entry.supports_persist_session);
        drop(state);
    }

    #[test]
    fn subreaper_and_portable_output_schema_helpers() {
        assert!(enable_host_child_subreaper().is_ok());

        let valid = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "note": { "type": ["string", "null"] },
                "tags": { "type": "array", "items": { "type": "string" } },
                "nested": {
                    "type": "object",
                    "properties": { "ok": { "type": "boolean" } },
                    "required": ["ok"],
                    "additionalProperties": false
                }
            },
            "required": ["name", "note", "tags", "nested"],
            "additionalProperties": false
        });
        assert!(validate_structured_output_schema(&valid).is_ok());

        for invalid in [
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "$ref": "#/$defs/x" } },
                "required": ["x"],
                "additionalProperties": false
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "oneOf": [{ "type": "string" }] } },
                "required": ["x"],
                "additionalProperties": false
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "anyOf": [{ "type": "string" }] } },
                "required": ["x"],
                "additionalProperties": false
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "allOf": [{ "type": "string" }] } },
                "required": ["x"],
                "additionalProperties": false
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "const": "a" } },
                "required": ["x"],
                "additionalProperties": false
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "additionalProperties": false
            }),
            serde_json::json!({ "type": "array", "items": { "type": "string" } }),
        ] {
            let err = validate_structured_output_schema(&invalid)
                .expect_err("invalid schema must be rejected");
            assert_eq!(err.category(), "policy_denied");
        }
    }

    type CapturedTraceEvents = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

    struct LifecycleCaptureVisitor(Vec<(String, String)>);
    impl tracing::field::Visit for LifecycleCaptureVisitor {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push((field.name().to_owned(), value.to_owned()));
        }
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }
        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    struct LifecycleCaptureSubscriber {
        events: CapturedTraceEvents,
    }
    impl tracing::Subscriber for LifecycleCaptureSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = LifecycleCaptureVisitor(Vec::new());
            event.record(&mut visitor);
            self.events
                .lock()
                .expect("lock")
                .push((event.metadata().target().to_owned(), visitor.0));
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn agents_hub_tracing_open_and_close_emit_closed_set_events_without_secret_echo() {
        let secret = "SECRET_PROMPT_SENTINEL_LIFECYCLE_419";
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace");
        let (runtime, provider_id) = probed_runtime(&root, ProbeDriver::ready());
        let session_owner = owner("creator-a", &root);

        let events = Arc::new(Mutex::new(Vec::new()));
        let dispatch = tracing::Dispatch::new(LifecycleCaptureSubscriber {
            events: Arc::clone(&events),
        });
        // Hold a second live Dispatch so tracing-core's `has_just_one`
        // fast-path stays false; otherwise a concurrent test thread with
        // NoSubscriber registering a callsite overwrites its interest to
        // `never` and hides events from this thread-local subscriber.
        let _multi_dispatch_guard = tracing::Dispatch::new(LifecycleCaptureSubscriber {
            events: Arc::new(Mutex::new(Vec::new())),
        });
        let _guard = tracing::dispatcher::set_default(&dispatch);
        tracing::callsite::rebuild_interest_cache();

        let session = runtime
            .create_session(create_request(&provider_id, &session_owner, &root))
            .await
            .expect("open session");
        let _ = runtime
            .run_turn(&session.id, &HostOperationId::new(), secret.to_string())
            .await
            .expect("turn");
        let close = runtime.close_session(&session.id).await.expect("close");
        assert!(close.is_confirmed());

        let captured = events.lock().expect("lock");
        let hub_ops: Vec<String> = captured
            .iter()
            .filter(|(target, _)| target == "agents_hub")
            .filter_map(|(_, fields)| {
                fields
                    .iter()
                    .find(|(key, _)| key == "operation")
                    .map(|(_, value)| value.clone())
            })
            .collect();
        assert!(
            hub_ops.iter().any(|op| op == "open"),
            "expected agents_hub open event: {hub_ops:?}"
        );
        assert!(
            hub_ops.iter().any(|op| op == "turn"),
            "expected agents_hub turn event: {hub_ops:?}"
        );
        assert!(
            hub_ops.iter().any(|op| op == "close"),
            "expected agents_hub close event: {hub_ops:?}"
        );
        for (_, fields) in captured.iter() {
            for (_, value) in fields {
                assert!(
                    !value.contains(secret),
                    "agents_hub tracing leaked prompt sentinel: {value}"
                );
            }
        }
    }
}

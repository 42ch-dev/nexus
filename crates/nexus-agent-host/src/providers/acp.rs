//! ACP provider adapter — wraps `nexus-acp-host` behind `ProviderAdapter`. See docs/specs/agents/agent-host.md.
//!
//! Translates ACP SDK lifecycle into the normalized `ProviderAdapter` trait:
//!
//! ```text
//! probe       → health check (initialize handshake + immediate teardown)
//! launch      → initialize + create_session
//! execute     → stream_prompt → HostEvent stream
//! cancel      → NexusAcpClient::cancel
//! shutdown    → drop session
//! ```

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use tokio::sync::{Mutex, RwLock};

use nexus_acp_host::{
    AcpError, AcpPermissionOutcome, AcpSdkAdapter, AcpStreamUpdate, AgentSpawner, LocalSetBridge,
    ManagedAcpProcess, NexusAcpClient, PromptTermination, PromptTerminationHook,
};
use nexus_contracts::local::acp::{
    NexusConfigOption, NexusConfigOptionCategory, NexusContentBlock, NexusInitializeRequest,
    NexusNewSessionRequest, NexusPromptRequest, NexusSessionCreated, NexusSessionId,
    NexusSetConfigOptionRequest,
};

use crate::capability::model::{
    CapabilityDescriptor, FinishReason, HostContentBlock, HostEvent, HostEventStream,
    ManagedSessionHandle, OperationFailedEvent, OperationFinishedEvent, OperationStartedEvent,
    PlanUpdateEvent, ProtocolKind, ProviderDescriptor, ProviderHealth, TextDeltaEvent,
    ToolCallEvent, ToolCallUpdateEvent,
};
use crate::config::{ProviderConfig, TimeoutConfig};
use crate::error::{HostError, HostResult};
use crate::ids::{HostOperationId, HostSessionId, ProviderId};
use crate::policy::permission::{HostPermissionResolver, PermissionOutcome};
use crate::ProviderAdapter;

/// Synchronous ACP permission callback: `(request session id, tool description)`.
type AcpPermissionHandler = Arc<dyn Fn(&str, &str) -> AcpPermissionOutcome + Send + Sync>;

/// The operation that owns a session's permission authority and its scope.
///
/// Keeping the operation ID in the same lock as the scope makes revocation
/// atomic: a late lifecycle signal from an earlier operation cannot clear a
/// successor's authority.
#[derive(Debug, Default)]
struct PromptAuthority {
    operation_id: Option<String>,
    scope: Option<crate::capability::model::PromptPermissionScope>,
}

/// Shared per-session permission authority slot.
type PermissionScopeSlot = std::sync::Arc<std::sync::Mutex<PromptAuthority>>;

fn authority_lock(slot: &PermissionScopeSlot) -> std::sync::MutexGuard<'_, PromptAuthority> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Internal state tracked per active ACP session.
struct ConnectedAcpSession {
    /// The SDK client bound to this session's owned subprocess.
    client: Arc<AcpSdkAdapter>,
    /// The exact owned child process for this Host session.
    process: Arc<Mutex<ManagedAcpProcess>>,
    /// The ACP session ID (from the SDK).
    acp_session_id: NexusSessionId,
    /// Configuration options exposed by the agent at session creation.
    /// Used for dynamic model switching via `set_config_option`.
    config_options: Option<Vec<NexusConfigOption>>,
    /// Active operation identity and narrowing scope (A1).
    /// The permission handler reads the scope per tool call; the SDK producer's
    /// termination hook revokes only the owning operation.
    active_permission_scope: PermissionScopeSlot,
    /// Map of active operation IDs to their cancel signal.
    /// Wave 1 enforces one op per session; this field supports future multi-op.
    #[allow(dead_code)]
    active_ops: HashMap<HostOperationId, tokio::sync::watch::Sender<bool>>,
}

/// ACP provider adapter.
///
/// Wraps a generic configured ACP launch recipe (`ProviderConfig {
/// protocol = "acp", command, args, env }`) and implements the
/// [`ProviderAdapter`] trait. The provider registers a **recipe only** at
/// construction — no client, no subprocess, no download. Each Host session
/// lazily spawns its own owned ACP child (bound to the verified Creator
/// workspace cwd) on first `launch`; distinct Host sessions/Creators never
/// share a process lifetime.
pub struct AcpProvider {
    /// Provider ID for this adapter.
    provider_id: ProviderId,
    /// Display name for this provider.
    display_name: String,
    /// The configured launch recipe (command/args/env). No process at boot.
    recipe: ProviderConfig,
    /// Active sessions: host session ID → connected ACP session.
    sessions: Arc<RwLock<HashMap<HostSessionId, ConnectedAcpSession>>>,
    /// Timeout configuration for stage-level enforcement.
    timeouts: TimeoutConfig,
    /// Permission resolver used to evaluate ACP permission requests.
    permission_resolver: HostPermissionResolver,
    /// Shared environment `LocalSet` bridge (one OS thread per native env).
    localset_bridge: LocalSetBridge,
}

impl AcpProvider {
    /// Create a new ACP provider adapter from a generic launch recipe.
    ///
    /// Validates protocol/enabled/nonempty command and stores the recipe
    /// only — no client/process is spawned at boot or catalog load. The
    /// first `launch` for a Host session lazily spawns the owned child.
    ///
    /// # Errors
    ///
    /// Returns `HostError` when the config is not an enabled ACP provider
    /// with a nonempty launch command.
    pub fn from_config(
        config: ProviderConfig,
        timeouts: TimeoutConfig,
        permission_resolver: HostPermissionResolver,
        localset_bridge: LocalSetBridge,
    ) -> HostResult<Self> {
        if config.protocol != "acp" {
            return Err(HostError::internal(format!(
                "provider '{}' is not an ACP provider (protocol '{}')",
                config.id, config.protocol
            )));
        }
        if !config.enabled {
            return Err(HostError::provider_unavailable(
                config.id,
                "provider is disabled",
            ));
        }
        if config.command.as_deref().is_none_or(str::is_empty) {
            return Err(HostError::internal(format!(
                "provider '{}' has no launch command",
                config.id
            )));
        }
        let provider_id = ProviderId::new(&config.id);
        let display_name = config.id.clone();
        Ok(Self {
            provider_id,
            display_name,
            recipe: config,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            timeouts,
            permission_resolver,
            localset_bridge,
        })
    }

    /// End the operation's permission authority before any peer I/O.
    ///
    /// Every path that terminates or fails the operation calls this first so a
    /// still-connected peer cannot receive an approval during cancellation,
    /// shutdown, setup failure, or a setup/streaming timeout.
    fn end_permission_authority(scope: &PermissionScopeSlot) {
        *authority_lock(scope) = PromptAuthority::default();
    }

    /// Revoke authority only when `operation_id` still owns it.
    fn revoke_if_owned(scope: &PermissionScopeSlot, operation_id: &str) {
        let mut guard = authority_lock(scope);
        if guard.operation_id.as_deref() == Some(operation_id) {
            *guard = PromptAuthority::default();
        }
    }

    /// SDK producer lifecycle hook for one operation.
    ///
    /// The producer fires this on completion, failure, or a dropped receiver,
    /// independently of consumer stream polling.
    fn termination_hook(
        scope: &PermissionScopeSlot,
        operation_id: String,
    ) -> PromptTerminationHook {
        let scope = scope.clone();
        Arc::new(move |_reason: PromptTermination| {
            Self::revoke_if_owned(&scope, &operation_id);
        })
    }

    /// Build the permission handler closure for a session's SDK adapter.
    ///
    /// A positive answer requires every host-trusted input to agree; the
    /// peer's tool title/kind is never used as authorization:
    /// - the request must name this session's live ACP session ID;
    /// - an active operation scope must exist and authorize *every* risk
    ///   category (with no host-trusted classification of the operation, a
    ///   narrower scope cannot prove the category it allows);
    /// - the host resolver must allow an unclassified operation
    ///   (`unknown_tool_risk = "allow"`); the default config denies.
    ///
    /// An unreadable or absent scope and a scope lock already held both deny.
    /// Every request is decided statelessly; nothing is persisted.
    fn build_permission_handler(
        &self,
        active_permission_scope: PermissionScopeSlot,
        acp_session_id: String,
    ) -> AcpPermissionHandler {
        let resolver = self.permission_resolver.clone();
        Arc::new(move |request_session_id: &str, _tool_name: &str| {
            if request_session_id != acp_session_id {
                return AcpPermissionOutcome::Deny;
            }
            let Ok(authority) = active_permission_scope.try_lock() else {
                return AcpPermissionOutcome::Deny;
            };
            let Some(scope) = authority.scope else {
                return AcpPermissionOutcome::Deny;
            };
            drop(authority);
            if !(scope.allow_read && scope.allow_write && scope.allow_destructive) {
                return AcpPermissionOutcome::Deny;
            }
            match resolver.resolve(None) {
                PermissionOutcome::Allow => AcpPermissionOutcome::Approve,
                // No interactive Ask surface exists; anything not allowed denies.
                PermissionOutcome::Ask | PermissionOutcome::Deny => AcpPermissionOutcome::Deny,
            }
        })
    }

    /// Lazily spawn the owned ACP child for a session and connect the SDK.
    ///
    /// Spawns the recipe command/args/env in the validated Creator workspace
    /// cwd (never the daemon cwd), wires the permission handler, performs the
    /// initialize handshake, and creates the ACP session. The exact owned
    /// child is stored in the session state for bounded cancel/shutdown/reap.
    #[allow(clippy::too_many_lines)] // sequential spawn/handshake/session setup; splitting obscures the single connection path
    async fn connect_session(
        &self,
        spec: &crate::capability::model::LaunchSpec,
    ) -> HostResult<ConnectedAcpSession> {
        let launch_dur = self.timeouts.launch_duration();

        let owner_workspace = crate::config::validate_workspace_path(&spec.owner.workspace_root)?;
        let cwd = crate::config::validate_workspace_path_under(&spec.cwd, &owner_workspace)?;

        let command = self.recipe.command.clone().unwrap_or_default();
        let args: Vec<&str> = self.recipe.args.iter().map(String::as_str).collect();
        let env: Vec<(&str, &str)> = self
            .recipe
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let spawner = AgentSpawner::new(cwd.clone());
        let (child, stdin, stdout) = spawner
            .spawn_with_env_policy(&command, &args, &env, false)
            .map_err(|e| {
                HostError::launch_failed(
                    self.provider_id.clone(),
                    "ACP process spawn failed",
                    Some(e.to_string()),
                )
            })?;

        let agent_path = std::path::PathBuf::from(&command);
        let mut owned_process =
            ManagedAcpProcess::new(self.provider_id.0.clone(), child, agent_path.clone());
        let client = AcpSdkAdapter::with_connection(
            self.provider_id.0.clone(),
            agent_path,
            stdin,
            stdout,
            self.localset_bridge.clone(),
        );

        let active_permission_scope: PermissionScopeSlot =
            std::sync::Arc::new(std::sync::Mutex::new(PromptAuthority::default()));
        let client_arc = Arc::new(client);

        let session_result: HostResult<NexusSessionCreated> = async {
            let connected = tokio::time::timeout(launch_dur, async {
                loop {
                    if client_arc.is_connected().await {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await;
            if connected.is_err() {
                return Err(HostError::launch_failed(
                    self.provider_id.clone(),
                    "ACP SDK connection not established within launch timeout",
                    None,
                ));
            }

            let init_request = NexusInitializeRequest::new().client_info(
                nexus_contracts::local::acp::NexusAgentInfo {
                    name: "nexus42".to_string(),
                    title: Some("Nexus Agent Host".to_string()),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                },
            );
            let init_result = tokio::select! {
                biased;
                result = tokio::time::timeout(launch_dur, client_arc.initialize(init_request)) => {
                    result
                        .map_err(|_| {
                            HostError::timeout(
                                "launch",
                                format!(
                                    "ACP initialize handshake timed out after {}ms",
                                    self.timeouts.launch_ms
                                ),
                            )
                            .with_provider(self.provider_id.clone())
                        })?
                        .map_err(|e| {
                            HostError::launch_failed(
                                self.provider_id.clone(),
                                "ACP initialize handshake failed",
                                Some(e.to_string()),
                            )
                        })?
                }
                status = owned_process.observe_exit() => {
                    return Err(HostError::launch_failed(
                        self.provider_id.clone(),
                        "ACP process exited during initialize handshake",
                        Some(status.map_or_else(|e| e.to_string(), |status| status.to_string())),
                    ));
                }
            };
            let _ = init_result;

            let acp_request = NexusNewSessionRequest::new(cwd);
            tokio::select! {
                biased;
                result = tokio::time::timeout(
                    self.timeouts.session_duration(),
                    client_arc.create_session(acp_request),
                ) => {
                    result
                        .map_err(|_| {
                            HostError::timeout(
                                "launch",
                                format!(
                                    "ACP session creation timed out after {}ms",
                                    self.timeouts.session_ms
                                ),
                            )
                            .with_provider(self.provider_id.clone())
                        })?
                        .map_err(|e| {
                            HostError::launch_failed(
                                self.provider_id.clone(),
                                "ACP session creation failed",
                                Some(e.to_string()),
                            )
                        })
                }
                status = owned_process.observe_exit() => {
                    Err(HostError::launch_failed(
                        self.provider_id.clone(),
                        "ACP process exited during session creation",
                        Some(status.map_or_else(|e| e.to_string(), |status| status.to_string())),
                    ))
                }
            }
        }
        .await;

        let session_created = match session_result {
            Ok(created) => created,
            Err(error) => match owned_process
                .terminate(self.timeouts.shutdown_duration())
                .await
            {
                Ok(()) => return Err(error),
                // Group liveness could not be proven (survivors, or an
                // identity that cannot be proven): the documented distinction
                // between "cleanly torn down" and "tree possibly still alive"
                // (L2 Issue 4) must survive the classification.
                Err(reap_err @ AcpError::CleanupUnconfirmed { .. }) => {
                    tracing::warn!(
                        provider_id = %self.provider_id,
                        error = %reap_err,
                        "launch failure left owned ACP process group liveness unconfirmed"
                    );
                    return Err(HostError::cleanup_unconfirmed(format!(
                        "launch of '{}' failed ({error}) and owned ACP process cleanup is unconfirmed: {reap_err}",
                        self.provider_id
                    ))
                    .with_provider(self.provider_id.clone()));
                }
                Err(reap_err) => {
                    tracing::warn!(
                        provider_id = %self.provider_id,
                        error = %reap_err,
                        "launch failure left owned ACP process unconfirmed reaped"
                    );
                    return Err(error);
                }
            },
        };

        let process = Arc::new(Mutex::new(owned_process));

        // Registered only once the live ACP session ID is known: a permission
        // request for any other session on this connection must not authorize.
        client_arc
            .set_permission_handler(self.build_permission_handler(
                active_permission_scope.clone(),
                session_created.session_id.to_string(),
            ))
            .await;

        Ok(ConnectedAcpSession {
            client: client_arc,
            process,
            acp_session_id: session_created.session_id,
            config_options: session_created.config_options,
            active_permission_scope,
            active_ops: HashMap::new(),
        })
    }

    /// Convert host content blocks to ACP content blocks.
    fn to_acp_content(blocks: &[HostContentBlock]) -> Vec<NexusContentBlock> {
        blocks
            .iter()
            .map(|block| match block {
                HostContentBlock::Text { text } => {
                    NexusContentBlock::Text(nexus_contracts::local::acp::NexusTextContent {
                        text: text.clone(),
                    })
                }
                HostContentBlock::ResourceLink { name, uri } => NexusContentBlock::ResourceLink(
                    nexus_contracts::local::acp::NexusResourceLink {
                        name: name.clone(),
                        uri: uri.clone(),
                    },
                ),
            })
            .collect()
    }

    /// Create a stream that emits `OpStarted` followed by `OpFailed`.
    ///
    /// Used when `execute()` encounters an error (timeout, protocol error)
    /// to ensure the session state machine always receives a terminal event.
    /// Without this, the session stays stuck in `Busy` (QC3 F-001).
    fn make_error_stream(
        session_id: HostSessionId,
        op_id: HostOperationId,
        error_category: &str,
        error_message: String,
    ) -> HostEventStream {
        futures_util::stream::iter(vec![
            Ok(HostEvent::OpStarted(OperationStartedEvent {
                op_id: op_id.clone(),
                session_id: session_id.clone(),
            })),
            Ok(HostEvent::OpFailed(OperationFailedEvent {
                session_id,
                op_id,
                error_category: error_category.to_string(),
                error_message,
            })),
        ])
        .boxed()
    }

    /// Convert an `AcpStreamUpdate` to a `HostEvent`.
    #[allow(clippy::too_many_lines)] // exhaustive per-variant event mapping; a helper per variant would add noise
    fn stream_update_to_event(
        update: AcpStreamUpdate,
        session_id: &HostSessionId,
        op_id: &HostOperationId,
    ) -> HostEvent {
        match update {
            AcpStreamUpdate::TextDelta { text, .. } => HostEvent::MessageDelta(TextDeltaEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                text,
            }),
            AcpStreamUpdate::ThoughtDelta { text, .. } => HostEvent::ThoughtDelta(TextDeltaEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                text,
            }),
            AcpStreamUpdate::ToolCall {
                tool_call_id,
                tool_name,
                ..
            } => HostEvent::ToolCall(ToolCallEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                tool_call_id,
                tool_name,
            }),
            AcpStreamUpdate::ToolCallUpdate {
                tool_call_id,
                content,
                ..
            } => HostEvent::ToolCallUpdate(ToolCallUpdateEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                tool_call_id,
                content,
            }),
            AcpStreamUpdate::PlanUpdate { content, .. } => HostEvent::PlanUpdate(PlanUpdateEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                content,
            }),
            AcpStreamUpdate::Stopped {
                stop_reason: reason,
                ..
            } => match reason {
                nexus_contracts::local::acp::NexusStopReason::EndTurn => {
                    HostEvent::OpFinished(OperationFinishedEvent {
                        session_id: session_id.clone(),
                        op_id: op_id.clone(),
                        reason: FinishReason::EndTurn,
                    })
                }
                nexus_contracts::local::acp::NexusStopReason::Cancelled => {
                    HostEvent::OpFinished(OperationFinishedEvent {
                        session_id: session_id.clone(),
                        op_id: op_id.clone(),
                        reason: FinishReason::Cancelled,
                    })
                }
                nexus_contracts::local::acp::NexusStopReason::Refusal => {
                    HostEvent::OpFailed(OperationFailedEvent {
                        session_id: session_id.clone(),
                        op_id: op_id.clone(),
                        error_category: "refusal".to_string(),
                        error_message: "agent refused the request".to_string(),
                    })
                }
                nexus_contracts::local::acp::NexusStopReason::MaxTokens => {
                    HostEvent::OpFinished(OperationFinishedEvent {
                        session_id: session_id.clone(),
                        op_id: op_id.clone(),
                        reason: FinishReason::MaxTokens,
                    })
                }
                nexus_contracts::local::acp::NexusStopReason::MaxTurnRequests => {
                    HostEvent::OpFinished(OperationFinishedEvent {
                        session_id: session_id.clone(),
                        op_id: op_id.clone(),
                        reason: FinishReason::MaxTurnRequests,
                    })
                }
            },
            AcpStreamUpdate::Failed {
                error_category,
                error_message,
                ..
            } => HostEvent::OpFailed(OperationFailedEvent {
                session_id: session_id.clone(),
                op_id: op_id.clone(),
                error_category,
                error_message,
            }),
            AcpStreamUpdate::PermissionResult {
                tool_name,
                approved,
                ..
            } => {
                // This provides observability into tool permission evaluation.
                HostEvent::ToolCallUpdate(ToolCallUpdateEvent {
                    session_id: session_id.clone(),
                    op_id: op_id.clone(),
                    tool_call_id: format!("perm-{tool_name}"),
                    content: if approved {
                        format!("Permission approved: {tool_name}")
                    } else {
                        format!("Permission denied: {tool_name}")
                    },
                })
            }
        }
    }

    /// Handle `SetMode` operation via the stable `session/set_mode` RPC.
    async fn handle_set_mode(
        &self,
        session: &ManagedSessionHandle,
        mode: String,
    ) -> HostResult<HostEventStream> {
        let (client, acp_session_id) = {
            let sessions = self.sessions.read().await;
            let state = sessions.get(&session.session_id).ok_or_else(|| {
                HostError::internal(format!(
                    "session {} not found in ACP provider",
                    session.session_id
                ))
            })?;
            let out = (Arc::clone(&state.client), state.acp_session_id.clone());
            drop(sessions); // release read guard before awaiting client RPC
            out
        };

        client.set_mode(acp_session_id, mode).await.map_err(|e| {
            HostError::capability_unsupported(
                self.provider_id.clone(),
                "set_mode",
                format!("ACP set_mode failed: {e}"),
            )
        })?;

        let op_id = HostOperationId::new();
        let stream =
            futures_util::stream::iter(vec![Ok(HostEvent::OpFinished(OperationFinishedEvent {
                session_id: session.session_id.clone(),
                op_id,
                reason: FinishReason::EndTurn,
            }))])
            .boxed();

        Ok(stream)
    }

    /// Handle `SetModel` operation via `set_config_option` with dynamic discovery.
    ///
    /// Searches the session's `config_options` for an option with
    /// `category == Model`. If found, uses its `id` as the `config_id` in
    /// `set_config_option`. If not found (agent does not expose model config),
    /// returns `CapabilityUnsupported`.
    async fn handle_set_model(
        &self,
        session: &ManagedSessionHandle,
        model: String,
    ) -> HostResult<HostEventStream> {
        let (client, acp_session_id, model_config_id) = {
            let sessions = self.sessions.read().await;
            let state = sessions.get(&session.session_id).ok_or_else(|| {
                HostError::internal(format!(
                    "session {} not found in ACP provider",
                    session.session_id
                ))
            })?;

            let config_id = state.config_options.as_ref().and_then(|opts| {
                opts.iter().find_map(|opt| {
                    if opt.category.as_ref()? == &NexusConfigOptionCategory::Model {
                        Some(opt.id.clone())
                    } else {
                        None
                    }
                })
            });

            let out = (
                Arc::clone(&state.client),
                state.acp_session_id.clone(),
                config_id,
            );
            drop(sessions); // release read guard before awaiting client RPC
            out
        };

        let Some(config_id) = model_config_id else {
            return Err(HostError::capability_unsupported(
                self.provider_id.clone(),
                "set_model",
                "No model config option discovered for this session's agent",
            ));
        };

        let request = NexusSetConfigOptionRequest::new(acp_session_id, config_id, model);

        match client.set_config_option(request).await {
            Ok(_) => {
                let op_id = HostOperationId::new();
                let stream = futures_util::stream::iter(vec![Ok(HostEvent::OpFinished(
                    OperationFinishedEvent {
                        session_id: session.session_id.clone(),
                        op_id,
                        reason: FinishReason::EndTurn,
                    },
                ))])
                .boxed();

                Ok(stream)
            }
            Err(e) => {
                let op_id = HostOperationId::new();
                let session_id = session.session_id.clone();
                let provider_id = self.provider_id.clone();
                let error_msg = e.to_string();

                tracing::warn!(
                    provider_id = %provider_id,
                    session_id = %session_id,
                    error = %error_msg,
                    "set_config_option for model failed"
                );

                let stream = futures_util::stream::iter(vec![
                    Ok(HostEvent::Status(crate::capability::model::StatusEvent {
                        session_id: Some(session_id.clone()),
                        level: crate::capability::model::StatusLevel::Warning,
                        message: format!("SetModel failed: {error_msg}"),
                    })),
                    Ok(HostEvent::OpFailed(OperationFailedEvent {
                        session_id,
                        op_id,
                        error_category: "set_model_failed".to_string(),
                        error_message: format!("set_config_option for model failed: {error_msg}"),
                    })),
                ])
                .boxed();

                Ok(stream)
            }
        }
    }
}

#[async_trait]
impl ProviderAdapter for AcpProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider_id: self.provider_id.clone(),
            display_name: self.display_name.clone(),
            protocol_kind: ProtocolKind::Acp,
            capabilities: CapabilityDescriptor::acp_full(),
        }
    }

    async fn probe(
        &self,
        request: crate::capability::model::ProbeRequest,
    ) -> HostResult<ProviderHealth> {
        let provider_id = self.provider_id.clone();
        let launch_dur = std::time::Duration::from_millis(request.timeout_ms);
        let cwd = crate::config::validate_workspace_path_under(
            &request.cwd,
            &request.owner.workspace_root,
        )?;

        let spec = crate::capability::model::LaunchSpec {
            cwd,
            model: None,
            mode: None,
            mcp_servers: vec![],
            owner: request.owner.clone(),
        };

        let close_grace = self.timeouts.shutdown_duration();

        let health = match tokio::time::timeout(launch_dur, async {
            let connected = self.connect_session(&spec).await?;
            let mut process = connected.process.lock().await;
            connected.client.abort_connection_loop();
            drop(connected.client);
            process.shutdown(close_grace).await.map_err(|e| {
                HostError::cleanup_unconfirmed(format!("ACP probe cleanup unconfirmed: {e}"))
                    .with_provider(self.provider_id.clone())
            })?;
            drop(process);
            std::result::Result::<(), HostError>::Ok(())
        })
        .await
        {
            Ok(Ok(())) => ProviderHealth {
                provider_id,
                available: true,
                latency_ms: None,
                message: Some("initialize handshake succeeded".to_string()),
            },
            Ok(Err(error)) => ProviderHealth {
                provider_id,
                available: false,
                latency_ms: None,
                message: Some(format!("initialize handshake failed: {}", error.category())),
            },
            Err(_) => ProviderHealth {
                provider_id,
                available: false,
                latency_ms: None,
                message: Some("initialize handshake timed out".to_string()),
            },
        };
        Ok(health)
    }

    async fn launch(
        &self,
        spec: crate::capability::model::LaunchSpec,
    ) -> HostResult<ManagedSessionHandle> {
        let connected = self.connect_session(&spec).await?;

        let process_identity = connected.process.lock().await.birth().map(|birth| {
            crate::capability::model::OwnedProcessIdentity {
                pid: birth.pid,
                process_birth: Some(birth.start_tick.to_string()),
                group_id: Some(birth.pid.to_string()),
            }
        });

        let host_session_id = HostSessionId::new();

        {
            let mut sessions = self.sessions.write().await;
            sessions.insert(host_session_id.clone(), connected);
        }

        Ok(ManagedSessionHandle {
            provider_id: self.provider_id.clone(),
            session_id: host_session_id,
            capabilities: CapabilityDescriptor::acp_full(),
            process_identity,
        })
    }

    // Splitting would reduce clarity of timeout/error path logic.
    #[allow(clippy::too_many_lines)]
    async fn execute(
        &self,
        session: &ManagedSessionHandle,
        op: crate::capability::model::HostOperation,
    ) -> HostResult<HostEventStream> {
        let (op_id, content_blocks, permission_scope) = match op {
            crate::capability::model::HostOperation::Prompt {
                op_id,
                content,
                permission_scope,
            } => (op_id, content, permission_scope),
            crate::capability::model::HostOperation::SetMode { mode } => {
                return self.handle_set_mode(session, mode).await;
            }
            crate::capability::model::HostOperation::SetModel { model } => {
                return self.handle_set_model(session, model).await;
            }
        };

        let (client, acp_session_id, active_permission_scope, process) = {
            let sessions = self.sessions.read().await;
            match sessions.get(&session.session_id) {
                Some(s) => (
                    Arc::clone(&s.client),
                    s.acp_session_id.clone(),
                    s.active_permission_scope.clone(),
                    Arc::clone(&s.process),
                ),
                None => {
                    return Ok(Self::make_error_stream(
                        session.session_id.clone(),
                        op_id,
                        "session_not_found",
                        format!("session {} not found in ACP provider", session.session_id),
                    ));
                }
            }
        };

        let operation_id = op_id.to_string();
        *authority_lock(&active_permission_scope) = PromptAuthority {
            operation_id: Some(operation_id.clone()),
            scope: permission_scope,
        };
        let termination_hook =
            Self::termination_hook(&active_permission_scope, operation_id.clone());

        let acp_sid_for_cancel = acp_session_id.clone();
        let prompt_request = NexusPromptRequest {
            session_id: acp_session_id,
            prompt: Self::to_acp_content(&content_blocks),
        };

        let prompt_dur = self.timeouts.prompt_duration();

        let rx = match tokio::time::timeout(
            prompt_dur,
            client.stream_prompt(prompt_request, Some(termination_hook)),
        )
        .await
        {
            Ok(Ok(receiver)) => receiver,
            Ok(Err(e)) => {
                tracing::warn!(
                    provider_id = %self.provider_id,
                    session_id = %session.session_id,
                    error = %e,
                    "ACP stream_prompt failed"
                );
                Self::revoke_if_owned(&active_permission_scope, &operation_id);
                return Ok(Self::make_error_stream(
                    session.session_id.clone(),
                    op_id,
                    "protocol_error",
                    format!("ACP stream_prompt failed: {e}"),
                ));
            }
            Err(_) => {
                // Timeout on stream setup — best-effort cancel the orphaned ACP
                // session before emitting OpFailed (QC3 F-002). The cancel is
                // bounded independently so a stalled control connection can
                // never block the promised terminal failure (L2 Issue 3).
                tracing::warn!(
                    provider_id = %self.provider_id,
                    session_id = %session.session_id,
                    acp_session_id = %acp_sid_for_cancel.0,
                    timeout_ms = self.timeouts.prompt_ms,
                    "stream_prompt setup timed out, sending best-effort cancel"
                );
                Self::revoke_if_owned(&active_permission_scope, &operation_id);
                match tokio::time::timeout(
                    self.timeouts.shutdown_duration(),
                    client.cancel(acp_sid_for_cancel),
                )
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(cancel_err)) => {
                        tracing::warn!(
                            error = %cancel_err,
                            "Best-effort cancel failed on stream setup timeout"
                        );
                    }
                    Err(_) => {
                        tracing::warn!("Best-effort cancel timed out on stream setup timeout");
                    }
                }
                return Ok(Self::make_error_stream(
                    session.session_id.clone(),
                    op_id,
                    "operation_timeout",
                    format!(
                        "stream_prompt setup timed out after {}ms",
                        self.timeouts.prompt_ms
                    ),
                ));
            }
        };

        let session_id = session.session_id.clone();
        let shutdown_dur = self.timeouts.shutdown_duration();
        let started = futures_util::stream::once({
            let op_id = op_id.clone();
            let session_id = session_id.clone();
            async move {
                Ok(HostEvent::OpStarted(OperationStartedEvent {
                    op_id,
                    session_id,
                }))
            }
        });

        let updates = futures_util::stream::unfold(
            Some((
                rx,
                client,
                acp_sid_for_cancel,
                session_id,
                op_id,
                self.provider_id.clone(),
                prompt_dur,
                shutdown_dur,
                active_permission_scope,
                process,
            )),
            |state| async move {
                let (
                    mut rx,
                    client,
                    acp_sid,
                    session_id,
                    op_id,
                    provider_id,
                    dur,
                    cancel_dur,
                    scope,
                    process,
                ) = state?;
                let op_key = op_id.to_string();

                let recv_result = 'recv: {
                    let recv_started = Instant::now();
                    let poll_slice = Duration::from_millis(200);
                    loop {
                        {
                            let mut owned = process.lock().await;
                            if owned.poll_exit().is_some() {
                                Self::revoke_if_owned(&scope, &op_key);
                                return Some((
                                    Ok(HostEvent::OpFailed(OperationFailedEvent {
                                        session_id,
                                        op_id,
                                        error_category: "provider_eof".to_string(),
                                        error_message: "ACP owned child exited during streaming"
                                            .to_string(),
                                    })),
                                    None,
                                ));
                            }
                        }
                        let elapsed = recv_started.elapsed();
                        if elapsed >= dur {
                            break 'recv Err(());
                        }
                        let wait = poll_slice.min(dur.saturating_sub(elapsed));
                        if let Ok(update) = tokio::time::timeout(wait, rx.recv()).await {
                            break 'recv Ok(update);
                        }
                    }
                };

                match recv_result {
                    Ok(Some(update)) => {
                        let event = Self::stream_update_to_event(update, &session_id, &op_id);
                        let terminal =
                            matches!(event, HostEvent::OpFinished(_) | HostEvent::OpFailed(_));
                        if terminal {
                            Self::revoke_if_owned(&scope, &op_key);
                        }
                        let next = if terminal {
                            None
                        } else {
                            Some((
                                rx,
                                client,
                                acp_sid,
                                session_id,
                                op_id,
                                provider_id,
                                dur,
                                cancel_dur,
                                scope,
                                process,
                            ))
                        };
                        Some((Ok(event), next))
                    }
                    Ok(None) => {
                        Self::revoke_if_owned(&scope, &op_key);
                        Some((
                            Ok(HostEvent::OpFailed(OperationFailedEvent {
                                session_id,
                                op_id,
                                error_category: "protocol_eof".to_string(),
                                error_message: "ACP prompt stream closed without a stop reason"
                                    .to_string(),
                            })),
                            None,
                        ))
                    }
                    Err(()) => {
                        tracing::warn!(
                            provider_id = %provider_id,
                            session_id = %session_id,
                            "ACP prompt stream timed out; sending best-effort cancel"
                        );
                        Self::revoke_if_owned(&scope, &op_key);
                        match tokio::time::timeout(cancel_dur, client.cancel(acp_sid)).await {
                            Ok(Ok(_)) => {}
                            Ok(Err(cancel_err)) => {
                                tracing::warn!(
                                    error = %cancel_err,
                                    "Best-effort cancel failed on streaming timeout"
                                );
                            }
                            Err(_) => {
                                tracing::warn!("Best-effort cancel timed out on streaming timeout");
                            }
                        }
                        Some((
                            Ok(HostEvent::OpFailed(OperationFailedEvent {
                                session_id,
                                op_id,
                                error_category: "streaming_timeout".to_string(),
                                error_message: format!(
                                    "streaming timed out: no event within {}ms budget",
                                    dur.as_millis()
                                ),
                            })),
                            None,
                        ))
                    }
                }
            },
        );

        let stream = started.chain(updates).boxed();

        Ok(stream)
    }

    async fn cancel(
        &self,
        session: &ManagedSessionHandle,
        _op_id: HostOperationId,
    ) -> HostResult<()> {
        let (client, acp_session_id, scope) = {
            let sessions = self.sessions.read().await;
            let state = sessions.get(&session.session_id).ok_or_else(|| {
                HostError::internal(format!(
                    "session {} not found for cancel",
                    session.session_id
                ))
            })?;
            let out = (
                Arc::clone(&state.client),
                state.acp_session_id.clone(),
                state.active_permission_scope.clone(),
            );
            drop(sessions); // release read guard before awaiting client RPC
            out
        };

        // Authority ends before the peer can answer the cancel notification.
        Self::end_permission_authority(&scope);
        client
            .cancel(acp_session_id)
            .await
            .map_err(|e| HostError::protocol_error("cancel failed", Some(e.to_string())))?;

        Ok(())
    }

    async fn shutdown(&self, session: ManagedSessionHandle) -> HostResult<()> {
        let shutdown_dur = self.timeouts.shutdown_duration();
        let shutdown_deadline = Instant::now() + shutdown_dur;
        let cancel_budget = Duration::from_secs(2).min(shutdown_dur);
        {
            let connected = {
                let sessions = self.sessions.read().await;
                match sessions.get(&session.session_id) {
                    Some(s) => (
                        Arc::clone(&s.client),
                        s.acp_session_id.clone(),
                        s.active_permission_scope.clone(),
                    ),
                    None => {
                        return Ok(());
                    }
                }
            };
            // Authority ends before the peer can answer the cancel notification.
            Self::end_permission_authority(&connected.2);
            let cancel_result =
                tokio::time::timeout(cancel_budget, connected.0.cancel(connected.1)).await;
            match cancel_result {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    tracing::warn!(
                        session_id = %session.session_id,
                        provider_id = %self.provider_id,
                        error = %e,
                        "cooperative ACP cancel failed; proceeding to owned process-tree cleanup"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        session_id = %session.session_id,
                        provider_id = %self.provider_id,
                        "cooperative ACP cancel timed out; proceeding to owned process-tree cleanup"
                    );
                }
            }
        }

        // Take ownership of the exact connected session and run the owned
        // process-tree termination/reap. On success the session entry is
        // removed; on unconfirmed cleanup the entry is RETAINED in the
        // registry so a later ownership-safe retry can complete (L2
        // Issue 3) and the failure is a typed error, never a clean stop.
        let connected = {
            let mut sessions = self.sessions.write().await;
            sessions.remove(&session.session_id)
        };
        let Some(connected) = connected else {
            tracing::warn!(
                session_id = %session.session_id,
                provider_id = %self.provider_id,
                "ACP session not found for shutdown; nothing to reap"
            );
            return Ok(());
        };

        connected.client.abort_connection_loop();

        let process_budget = shutdown_deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(500));
        let process = Arc::clone(&connected.process);
        let shutdown_result = {
            let mut owned = process.lock().await;
            owned.shutdown(process_budget).await
        };
        match shutdown_result {
            Ok(()) => {
                tracing::info!(
                    session_id = %session.session_id,
                    provider_id = %self.provider_id,
                    "ACP session shutdown complete (owned process tree reaped)"
                );
                Ok(())
            }
            Err(e) => {
                tracing::warn!(
                    session_id = %session.session_id,
                    provider_id = %self.provider_id,
                    error = %e,
                    "ACP owned process-tree shutdown unconfirmed"
                );
                self.sessions
                    .write()
                    .await
                    .insert(session.session_id.clone(), connected);
                Err(HostError::cleanup_unconfirmed(format!(
                    "ACP session {} cleanup unconfirmed: {e}",
                    session.session_id
                ))
                .with_provider(self.provider_id.clone())
                .with_session(session.session_id.clone()))
            }
        }
    }

    fn capabilities(&self) -> CapabilityDescriptor {
        CapabilityDescriptor::acp_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_returns_acp_full() {
        use crate::config::PolicyConfig;

        let provider = AcpProvider::from_config(
            acp_config("test-acp", Some("mock-acp"), true),
            TimeoutConfig::default(),
            HostPermissionResolver::new(&PolicyConfig::default()),
            LocalSetBridge::new(),
        )
        .expect("valid ACP provider config");

        let descriptor = ProviderAdapter::descriptor(&provider);
        assert_eq!(descriptor.provider_id, ProviderId::new("test-acp"));
        assert_eq!(descriptor.display_name, "test-acp");
        assert_eq!(descriptor.protocol_kind, ProtocolKind::Acp);
        assert!(descriptor.capabilities.streaming);
        assert!(descriptor.capabilities.cancellation);
        assert!(descriptor.capabilities.text_prompt);
    }

    #[test]
    fn content_block_conversion() {
        let host_blocks = vec![
            HostContentBlock::Text {
                text: "Hello".to_string(),
            },
            HostContentBlock::ResourceLink {
                name: Some("file.rs".to_string()),
                uri: "file:///test.rs".to_string(),
            },
        ];

        let acp_blocks = AcpProvider::to_acp_content(&host_blocks);
        assert_eq!(acp_blocks.len(), 2);

        match &acp_blocks[0] {
            NexusContentBlock::Text(t) => assert_eq!(t.text, "Hello"),
            NexusContentBlock::ResourceLink(_) => panic!("expected Text block"),
        }

        match &acp_blocks[1] {
            NexusContentBlock::ResourceLink(r) => {
                assert_eq!(r.uri, "file:///test.rs");
            }
            NexusContentBlock::Text(_) => panic!("expected ResourceLink block"),
        }
    }

    #[test]
    fn stream_update_text_delta_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::TextDelta {
            session_id: "test".to_string(),
            text: "Hello world".to_string(),
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::MessageDelta(delta) => {
                assert_eq!(delta.text, "Hello world");
                assert_eq!(delta.session_id, session_id);
                assert_eq!(delta.op_id, op_id);
            }
            _ => panic!("expected MessageDelta event"),
        }
    }

    /// A3 / R-V1196-ACP-INCOMPLETE-MAPPING — the adapter's classification of
    /// every real provider stop reason.
    ///
    /// The input of each case is the actual [`AcpStreamUpdate`] that
    /// `NexusAcpClient::stream_prompt` produces from the wire, never a
    /// synthetically built `HostEvent`, so the cases prove the adapter's own
    /// projection. The two real resource limits must be emitted as
    /// `OpFinished(MaxTokens | MaxTurnRequests)`: those are exactly the inputs
    /// the pre-existing core terminal matrix folds into its `incomplete` row
    /// (`nexus-core` `character_terminal_outcome`). A provider-side refusal
    /// after the run started, an explicit `Failed`, and every other fault stay
    /// failures, and `Cancelled` is never `EndTurn`.
    #[test]
    fn stream_update_limit_and_failure_classification() {
        use nexus_contracts::local::acp::NexusStopReason;

        /// The consumer-visible class of one projected event.
        #[derive(Debug, PartialEq, Eq)]
        enum Classification {
            /// A named terminal reason: the provider said why the turn ended.
            Finished(FinishReason),
            /// The categoryless failure row, carrying its error category.
            Faulted(String),
            /// Any non-terminal projection (must never appear here).
            Progress(&'static str),
        }

        fn classify(event: HostEvent) -> Classification {
            match event {
                HostEvent::OpFinished(finished) => Classification::Finished(finished.reason),
                HostEvent::OpFailed(failed) => Classification::Faulted(failed.error_category),
                _ => Classification::Progress("non-terminal"),
            }
        }

        let stopped = |stop_reason| AcpStreamUpdate::Stopped {
            session_id: "test-session".to_string(),
            stop_reason,
        };

        let cases = [
            (
                "end_turn",
                stopped(NexusStopReason::EndTurn),
                Classification::Finished(FinishReason::EndTurn),
            ),
            (
                "max_tokens",
                stopped(NexusStopReason::MaxTokens),
                Classification::Finished(FinishReason::MaxTokens),
            ),
            (
                "max_turn_requests",
                stopped(NexusStopReason::MaxTurnRequests),
                Classification::Finished(FinishReason::MaxTurnRequests),
            ),
            (
                "refusal",
                stopped(NexusStopReason::Refusal),
                Classification::Faulted("refusal".to_string()),
            ),
            (
                "cancelled",
                stopped(NexusStopReason::Cancelled),
                Classification::Finished(FinishReason::Cancelled),
            ),
            (
                "protocol failure",
                AcpStreamUpdate::Failed {
                    session_id: "test-session".to_string(),
                    error_category: "protocol_error".to_string(),
                    error_message: "prompt failed".to_string(),
                },
                Classification::Faulted("protocol_error".to_string()),
            ),
        ];

        for (name, update, expected) in cases {
            let session_id = HostSessionId::new();
            let op_id = HostOperationId::new();
            let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);
            assert_eq!(classify(event), expected, "stop reason {name}");
        }
    }

    #[test]
    fn stream_update_permission_approved_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::PermissionResult {
            session_id: "test".to_string(),
            tool_name: "file_read".to_string(),
            approved: true,
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::ToolCallUpdate(tc) => {
                assert_eq!(tc.session_id, session_id);
                assert_eq!(tc.op_id, op_id);
                assert_eq!(tc.tool_call_id, "perm-file_read");
                assert!(tc.content.contains("approved"));
                assert!(tc.content.contains("file_read"));
            }
            _ => panic!("expected ToolCallUpdate event"),
        }
    }

    #[test]
    fn stream_update_permission_denied_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::PermissionResult {
            session_id: "test".to_string(),
            tool_name: "file_delete".to_string(),
            approved: false,
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::ToolCallUpdate(tc) => {
                assert_eq!(tc.tool_call_id, "perm-file_delete");
                assert!(tc.content.contains("denied"));
                assert!(tc.content.contains("file_delete"));
            }
            _ => panic!("expected ToolCallUpdate event"),
        }
    }

    #[test]
    fn stream_update_thought_delta_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::ThoughtDelta {
            session_id: "test".to_string(),
            text: "Let me think about this...".to_string(),
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::ThoughtDelta(delta) => {
                assert_eq!(delta.text, "Let me think about this...");
                assert_eq!(delta.session_id, session_id);
                assert_eq!(delta.op_id, op_id);
            }
            _ => panic!("expected ThoughtDelta event"),
        }
    }

    #[test]
    fn stream_update_tool_call_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::ToolCall {
            session_id: "test".to_string(),
            tool_call_id: "tc-123".to_string(),
            tool_name: "file_read".to_string(),
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::ToolCall(tc) => {
                assert_eq!(tc.tool_call_id, "tc-123");
                assert_eq!(tc.tool_name, "file_read");
                assert_eq!(tc.session_id, session_id);
                assert_eq!(tc.op_id, op_id);
            }
            _ => panic!("expected ToolCall event"),
        }
    }

    #[test]
    fn stream_update_tool_call_update_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::ToolCallUpdate {
            session_id: "test".to_string(),
            tool_call_id: "tc-456".to_string(),
            content: "File contents: ...".to_string(),
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::ToolCallUpdate(tc) => {
                assert_eq!(tc.tool_call_id, "tc-456");
                assert_eq!(tc.content, "File contents: ...");
            }
            _ => panic!("expected ToolCallUpdate event"),
        }
    }

    #[test]
    fn stream_update_plan_update_to_event() {
        let session_id = HostSessionId::new();
        let op_id = HostOperationId::new();

        let update = AcpStreamUpdate::PlanUpdate {
            session_id: "test".to_string(),
            content: "Step 1; Step 2; Step 3".to_string(),
        };

        let event = AcpProvider::stream_update_to_event(update, &session_id, &op_id);

        match event {
            HostEvent::PlanUpdate(plan) => {
                assert_eq!(plan.content, "Step 1; Step 2; Step 3");
                assert_eq!(plan.session_id, session_id);
                assert_eq!(plan.op_id, op_id);
            }
            _ => panic!("expected PlanUpdate event"),
        }
    }

    //
    // The permission handler is installed once the live ACP session ID exists
    // and answers each request statelessly. It is synchronous
    // (`Fn(&str, &str) -> AcpPermissionOutcome`) so it CANNOT hang or timeout.
    // A positive answer needs the request session to match the live session,
    // an active all-category scope, and host config that allows unclassified
    // operations. The peer's tool title/kind is never an authorization input.
    //
    // The SDK's `on_receive_request` handler calls this closure on the
    // LocalSet bridge thread and sends the response back to the agent.
    // No infinite wait is possible because:
    // 1. The handler callback is synchronous
    // 2. If no handler is registered, the SDK denies by default
    // 3. The `stream_prompt` streaming path uses cumulative timeouts (D-004)
    //
    // Timeout/cancel path: If the agent does not process the permission
    // response in time, the streaming timeout (prompt_ms) fires and emits
    // OpFailed. The host then sends a best-effort cancel (QC3 F-002).

    const SESSION: &str = "acp-session-1";

    fn provider_with_policy(unknown_tool_risk: &str) -> AcpProvider {
        use crate::config::PolicyConfig;

        AcpProvider::from_config(
            acp_config("test-acp", Some("mock-acp"), true),
            TimeoutConfig::default(),
            HostPermissionResolver::new(&PolicyConfig {
                unknown_tool_risk: unknown_tool_risk.to_string(),
                ..PolicyConfig::default()
            }),
            LocalSetBridge::new(),
        )
        .expect("valid recipe")
    }

    fn all_scope() -> crate::capability::model::PromptPermissionScope {
        crate::capability::model::PromptPermissionScope {
            allow_read: true,
            allow_write: true,
            allow_destructive: true,
        }
    }

    fn authority(
        operation_id: Option<&str>,
        scope: Option<crate::capability::model::PromptPermissionScope>,
    ) -> PermissionScopeSlot {
        Arc::new(std::sync::Mutex::new(PromptAuthority {
            operation_id: operation_id.map(str::to_string),
            scope,
        }))
    }

    #[test]
    fn permission_denies_without_an_active_scope() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-1"), None);
        let handler = provider.build_permission_handler(active_scope, SESSION.to_string());

        assert_eq!(
            handler(SESSION, "file_read"),
            AcpPermissionOutcome::Deny,
            "no active prompt scope must never authorize, even when host config allows"
        );
    }

    #[test]
    fn permission_denies_when_scope_narrows_any_category() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(
            Some("op-1"),
            Some(crate::capability::model::PromptPermissionScope {
                allow_read: true,
                allow_write: false,
                allow_destructive: false,
            }),
        );
        let handler = provider.build_permission_handler(active_scope, SESSION.to_string());

        assert_eq!(
            handler(SESSION, "file_read"),
            AcpPermissionOutcome::Deny,
            "an unclassified operation cannot prove it fits a narrower scope"
        );
    }

    #[test]
    fn permission_denies_when_peer_description_would_claim_read() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-1"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope, SESSION.to_string());

        // The peer's title/kind are advisory observability only; host config is
        // the default-deny decision here.
        assert_eq!(
            provider_with_policy("deny").build_permission_handler(
                authority(Some("op-1"), Some(all_scope())),
                SESSION.to_string(),
            )(SESSION, "read_file"),
            AcpPermissionOutcome::Deny,
            "a read-looking peer title must not override host policy"
        );
        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve
        );
    }

    #[test]
    fn permission_denies_for_a_mismatched_acp_session() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-1"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope, SESSION.to_string());

        assert_eq!(
            handler("stale-acp-session", "write_file"),
            AcpPermissionOutcome::Deny,
            "a request for another session must not authorize"
        );
        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve
        );
    }

    #[test]
    fn ending_authority_denies_the_live_session() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-a"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope.clone(), SESSION.to_string());

        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve
        );

        // Every terminal/failure path calls this helper before peer I/O.
        AcpProvider::end_permission_authority(&active_scope);

        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Deny,
            "authority ends with the operation even for the matching live session"
        );
    }

    #[test]
    fn producer_completion_denies_the_same_session_grant() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-a"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope.clone(), SESSION.to_string());
        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve
        );

        // The SDK producer fires this when it observes the terminal response,
        // with no consumer poll in between.
        let hook = AcpProvider::termination_hook(&active_scope, "op-a".to_string());
        hook(PromptTermination::Completed);

        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Deny,
            "a completed turn must not keep its grant on the live session"
        );
    }

    #[test]
    fn dropped_receiver_denies_the_same_session_grant() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-a"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope.clone(), SESSION.to_string());
        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve
        );

        let hook = AcpProvider::termination_hook(&active_scope, "op-a".to_string());
        hook(PromptTermination::ReceiverDropped);

        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Deny,
            "a dropped receiver ends the operation's authority"
        );
    }

    #[test]
    fn late_termination_signal_does_not_revoke_the_next_operation() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-a"), Some(all_scope()));
        let hook_a = AcpProvider::termination_hook(&active_scope, "op-a".to_string());

        // The successor operation starts before A's late lifecycle signal.
        *authority_lock(&active_scope) = PromptAuthority {
            operation_id: Some("op-b".to_string()),
            scope: Some(all_scope()),
        };
        hook_a(PromptTermination::Completed);

        let handler = provider.build_permission_handler(active_scope, SESSION.to_string());
        assert_eq!(
            handler(SESSION, "write_file"),
            AcpPermissionOutcome::Approve,
            "a late signal from operation A must not revoke operation B"
        );
    }

    #[test]
    fn permission_scope_lock_contention_denies() {
        let provider = provider_with_policy("allow");
        let active_scope = authority(Some("op-1"), Some(all_scope()));
        let handler = provider.build_permission_handler(active_scope.clone(), SESSION.to_string());

        assert_eq!(handler(SESSION, "file_read"), AcpPermissionOutcome::Approve);
        let _guard = authority_lock(&active_scope);
        assert_eq!(
            handler(SESSION, "file_read"),
            AcpPermissionOutcome::Deny,
            "an unreadable active scope must fail closed"
        );
    }

    fn acp_config(id: &str, command: Option<&str>, enabled: bool) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            protocol: "acp".to_string(),
            command: command.map(str::to_string),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled,
        }
    }

    #[test]
    fn from_config_accepts_enabled_acp_recipe() {
        let provider = AcpProvider::from_config(
            acp_config("test-acp", Some("mock-acp"), true),
            TimeoutConfig::default(),
            HostPermissionResolver::new(&crate::config::PolicyConfig::default()),
            LocalSetBridge::new(),
        )
        .expect("valid recipe accepted");
        assert_eq!(provider.provider_id.0, "test-acp");
        assert_eq!(provider.display_name, "test-acp");
        assert!(provider.sessions.try_read().unwrap().is_empty());
    }

    #[test]
    fn from_config_rejects_disabled_provider() {
        let err = AcpProvider::from_config(
            acp_config("test-acp", Some("mock-acp"), false),
            TimeoutConfig::default(),
            HostPermissionResolver::new(&crate::config::PolicyConfig::default()),
            LocalSetBridge::new(),
        )
        .err()
        .expect("disabled provider refused");
        assert_eq!(err.category(), "provider_unavailable");
    }

    #[test]
    fn from_config_rejects_missing_command() {
        let err = AcpProvider::from_config(
            acp_config("test-acp", None, true),
            TimeoutConfig::default(),
            HostPermissionResolver::new(&crate::config::PolicyConfig::default()),
            LocalSetBridge::new(),
        )
        .err()
        .expect("missing command refused");
        assert_eq!(err.category(), "internal_host_error");
    }

    #[test]
    fn from_config_rejects_non_acp_protocol() {
        let mut config = acp_config("test-acp", Some("mock-acp"), true);
        config.protocol = "native_cli".to_string();
        let err = AcpProvider::from_config(
            config,
            TimeoutConfig::default(),
            HostPermissionResolver::new(&crate::config::PolicyConfig::default()),
            LocalSetBridge::new(),
        )
        .err()
        .expect("non-acp protocol refused");
        assert_eq!(err.category(), "internal_host_error");
    }
}

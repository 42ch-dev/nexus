//! `ProviderPort` over the attached Host runtime — the provider-only raw lane
//! used when no JS provider callbacks were installed.
//!
//! Matches the pre-replacement `ProviderPortAdapter` wire behavior: probe,
//! launch, execute, cancel and shutdown delegate to the current runtime in the
//! shared [`HostRuntimeSlot`] (so a reload is followed). Execute parses the
//! operation from the payload, runs it through [`HostRuntime::exec`], and
//! registers the returned stream in a [`ProviderEventReader`] keyed by the
//! operation id so `next` streams the wire events through exactly one terminal.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use futures_util::StreamExt;
use nexus_contracts::provider_call::ProviderCallMethod;
use nexus_contracts::{
    CoreError, CoreErrorCode, ProviderCall, ProviderEventBatch, ProviderReply, ProviderReplyHealth,
};
use nexus_provider_ports::{ProviderPort, ProviderResult};
use uuid::Uuid;

use super::types::{
    CreateSessionRequest, HostEvent, HostEventStream, HostOperation, HostOperationId,
    HostSessionId, LaunchSpec, ProbeRequest, ProviderHealth, ProviderId,
};
use super::{host_error_to_core_error, HostRuntimeSlot, ProviderEventReader};

/// One registered operation stream, bound to its owning session for cleanup.
struct OperationEntry {
    session_id: HostSessionId,
    reader: Arc<ProviderEventReader>,
}

/// Registered operations for the slot generation they were opened on.
struct OperationTable {
    generation: u64,
    entries: HashMap<String, OperationEntry>,
}

/// Pull-based provider port backed by the current Host runtime slot.
pub struct HostProviderPort {
    runtime: HostRuntimeSlot,
    operations: Mutex<OperationTable>,
}

impl HostProviderPort {
    /// Creates a port that follows `runtime` across reloads.
    #[must_use]
    pub fn new(runtime: HostRuntimeSlot) -> Self {
        let generation = runtime.generation();
        Self {
            runtime,
            operations: Mutex::new(OperationTable {
                generation,
                entries: HashMap::new(),
            }),
        }
    }

    /// Drop every registered operation when the slot's runtime was replaced.
    fn sync_generation(&self) {
        let generation = self.runtime.generation();
        let mut table = self
            .operations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if table.generation != generation {
            table.entries.clear();
            table.generation = generation;
        }
    }

    /// Remove every operation registered for one session.
    fn forget_session(&self, session_id: &HostSessionId) {
        let mut table = self
            .operations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        table
            .entries
            .retain(|_, entry| &entry.session_id != session_id);
    }

    /// Remove one completed operation entry when it still owns the slot.
    fn forget_operation(&self, operation_id: &str, reader: &Arc<ProviderEventReader>) {
        let mut table = self
            .operations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if table
            .entries
            .get(operation_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.reader, reader))
        {
            table.entries.remove(operation_id);
        }
    }

    /// Verify the provider is in the current runtime catalog.
    async fn ensure_provider(&self, provider_id: &ProviderId) -> ProviderResult<()> {
        let catalog = self
            .runtime
            .current()
            .provider_catalog()
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        if catalog.find(provider_id).is_none() {
            return Err(CoreError {
                code: CoreErrorCode::NotFound,
                message: format!("provider {provider_id} not registered"),
                details: serde_json::Map::default(),
                http_status: Some(404),
            });
        }
        Ok(())
    }

    async fn call_probe(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let provider_id = ProviderId::new(
            request
                .payload
                .get("provider_id")
                .and_then(|value| value.as_str())
                .ok_or_else(|| invalid_input("probe requires provider_id"))?,
        );
        self.ensure_provider(&provider_id).await?;
        let probe: ProbeRequest =
            serde_json::from_value(serde_json::Value::Object(request.payload))
                .map_err(|e| invalid_input(format!("probe payload: {e}")))?;
        let health = self
            .runtime
            .current()
            .probe_provider(provider_id, probe)
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        Ok(ProviderReply {
            request_id: request.request_id,
            ok: true,
            operation_id: None,
            session_id: None,
            health: Some(health_to_wire(health)),
            error: None,
        })
    }

    async fn call_launch(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let provider_id = ProviderId::new(
            request
                .payload
                .get("provider_id")
                .and_then(|value| value.as_str())
                .ok_or_else(|| invalid_input("launch requires provider_id"))?,
        );
        self.ensure_provider(&provider_id).await?;
        let spec: LaunchSpec = serde_json::from_value(serde_json::Value::Object(request.payload))
            .map_err(|e| invalid_input(format!("launch payload: {e}")))?;
        let session = self
            .runtime
            .current()
            .create_session(CreateSessionRequest {
                provider_id,
                cwd: spec.cwd,
                model: spec.model,
                mode: spec.mode,
                mcp_servers: spec.mcp_servers,
                metadata: serde_json::Value::Object(serde_json::Map::default()),
                owner: spec.owner,
            })
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        Ok(ProviderReply {
            request_id: request.request_id,
            ok: true,
            operation_id: None,
            session_id: Some(session.id.to_string()),
            health: None,
            error: None,
        })
    }

    async fn call_execute(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let session_raw = request
            .session_id
            .as_deref()
            .ok_or_else(|| invalid_input("execute requires session_id"))?;
        let session_id = parse_session_id(session_raw)?;
        let op: HostOperation = serde_json::from_value(serde_json::Value::Object(request.payload))
            .map_err(|e| invalid_input(format!("execute payload: {e}")))?;
        let control = !matches!(&op, HostOperation::Prompt { .. });
        let op_id = match &op {
            HostOperation::Prompt { op_id, .. } | HostOperation::SetModel { op_id, .. } => {
                Some(op_id.clone())
            }
            HostOperation::SetMode { .. } => None,
        };
        let runtime = self.runtime.current();
        let stream = runtime
            .exec(session_id.clone(), op)
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        let op_id = match op_id {
            Some(op_id) => op_id,
            None => runtime
                .list_sessions()
                .await
                .map_err(|err| host_error_to_core_error(&err))?
                .into_iter()
                .find(|session| session.id == session_id)
                .and_then(|session| session.active_op_id)
                .ok_or_else(|| internal_error("control operation has no active host identity"))?,
        };
        let stream = if control {
            let wire_id = op_id.to_string();
            Box::pin(stream.map(move |event| {
                event.map(|mut event| {
                    match &mut event {
                        HostEvent::OpStarted(event) => event.op_id.clone_from(&wire_id),
                        HostEvent::OpFinished(event) => event.op_id.clone_from(&wire_id),
                        HostEvent::OpFailed(event) => event.op_id.clone_from(&wire_id),
                        _ => {}
                    }
                    event
                })
            })) as HostEventStream
        } else {
            stream
        };
        self.operations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .insert(
                op_id.to_string(),
                OperationEntry {
                    session_id: session_id.clone(),
                    reader: Arc::new(ProviderEventReader::new(stream)),
                },
            );
        Ok(ProviderReply {
            request_id: request.request_id,
            ok: true,
            operation_id: Some(op_id.to_string()),
            session_id: Some(session_id.to_string()),
            health: None,
            error: None,
        })
    }

    async fn call_cancel(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let op_raw = request
            .operation_id
            .as_deref()
            .ok_or_else(|| invalid_input("cancel requires operation_id"))?;
        let op_id = parse_operation_id(op_raw)?;
        let op_id_str = op_id.to_string();
        let runtime = self.runtime.current();
        let sessions = runtime
            .list_sessions()
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        if let Some(session) = sessions
            .iter()
            .find(|session| session.has_active_op(&op_id))
        {
            if !session.negotiated_capabilities.cancellation {
                return Err(CoreError {
                    code: CoreErrorCode::NotSupported,
                    message: "provider does not support cancellation".into(),
                    details: serde_json::Map::default(),
                    http_status: Some(400),
                });
            }
        }
        runtime
            .cancel(op_id)
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        Ok(ProviderReply {
            request_id: request.request_id,
            ok: true,
            operation_id: Some(op_id_str),
            session_id: request.session_id.clone(),
            health: None,
            error: None,
        })
    }

    async fn call_shutdown(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        let session_raw = request
            .session_id
            .as_deref()
            .ok_or_else(|| invalid_input("shutdown requires session_id"))?;
        let session_id = parse_session_id(session_raw)?;
        self.runtime
            .current()
            .shutdown_session(session_id.clone())
            .await
            .map_err(|err| host_error_to_core_error(&err))?;
        self.forget_session(&session_id);
        Ok(ProviderReply {
            request_id: request.request_id,
            ok: true,
            operation_id: None,
            session_id: Some(session_id.to_string()),
            health: None,
            error: None,
        })
    }
}

fn health_to_wire(health: ProviderHealth) -> ProviderReplyHealth {
    ProviderReplyHealth {
        provider_id: health.provider_id.to_string(),
        available: health.available,
        latency_ms: health.latency_ms,
        message: health.message,
    }
}

fn parse_session_id(raw: &str) -> ProviderResult<HostSessionId> {
    Uuid::parse_str(raw)
        .map(HostSessionId)
        .map_err(|e| invalid_input(format!("session_id: {e}")))
}

fn parse_operation_id(raw: &str) -> ProviderResult<HostOperationId> {
    Uuid::parse_str(raw)
        .map(HostOperationId)
        .map_err(|e| invalid_input(format!("operation_id: {e}")))
}

fn invalid_input(message: impl Into<String>) -> CoreError {
    CoreError {
        code: CoreErrorCode::InvalidInput,
        message: message.into(),
        details: serde_json::Map::default(),
        http_status: Some(400),
    }
}

fn internal_error(message: impl Into<String>) -> CoreError {
    CoreError {
        code: CoreErrorCode::Internal,
        message: message.into(),
        details: serde_json::Map::default(),
        http_status: Some(500),
    }
}

#[async_trait]
impl ProviderPort for HostProviderPort {
    async fn call(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
        self.sync_generation();
        match request.method {
            ProviderCallMethod::Probe => self.call_probe(request).await,
            ProviderCallMethod::Launch => self.call_launch(request).await,
            ProviderCallMethod::Execute => self.call_execute(request).await,
            ProviderCallMethod::Cancel => self.call_cancel(request).await,
            ProviderCallMethod::Shutdown => self.call_shutdown(request).await,
        }
    }

    async fn next(
        &self,
        operation_id: String,
        max_events: u32,
        max_bytes: u32,
    ) -> ProviderResult<ProviderEventBatch> {
        self.sync_generation();
        let reader = {
            let table = self
                .operations
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            table
                .entries
                .get(&operation_id)
                .map(|entry| Arc::clone(&entry.reader))
        };
        let reader = reader.ok_or_else(|| CoreError {
            code: CoreErrorCode::NotFound,
            message: format!("operation {operation_id} not found"),
            details: serde_json::Map::default(),
            http_status: Some(404),
        })?;
        let batch = reader
            .next(operation_id.clone(), max_events, max_bytes)
            .await?;
        if reader.terminal_seen() {
            self.forget_operation(&operation_id, &reader);
        }
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use nexus_contracts::ProviderHostEvent;
    use tokio::sync::broadcast;

    use super::*;
    use crate::host::discovery::ProviderCatalog;
    use crate::host::types::{
        AgentHostConfig, CapabilityDescriptor, DiscoverySource, FinishReason, HostContentBlock,
        HostError, HostHealth, HostResult, HostSession, LaunchStrategy, OperationFinishedEvent,
        ProtocolKind, ProviderCatalogEntry, SessionOwner, SessionState, TextDeltaEvent, TrustLevel,
    };
    use crate::host::HostRuntime;
    use nexus_contracts::generated::core::provider_event_batch::{
        NexusProviderHostEvent, ProviderEventBatchEventsItemOpFinishedReason,
    };

    const PROVIDER: &str = "mock-acp";

    struct FakeRuntime {
        catalog: ProviderCatalog,
        sessions: Mutex<Vec<HostSession>>,
        probe_calls: AtomicUsize,
        cancel_calls: AtomicUsize,
        shutdown_calls: AtomicUsize,
    }

    impl FakeRuntime {
        fn new() -> Self {
            let provider_id = ProviderId::new(PROVIDER);
            Self {
                catalog: ProviderCatalog {
                    entries: vec![ProviderCatalogEntry {
                        provider_id: provider_id.clone(),
                        display_name: PROVIDER.to_string(),
                        protocol_kind: ProtocolKind::Acp,
                        launch: LaunchStrategy::Acp {
                            command: "mock-acp".to_string(),
                            args: Vec::new(),
                            env: std::collections::HashMap::new(),
                        },
                        source: DiscoverySource::Config,
                        trust: TrustLevel::Explicit,
                        capabilities: CapabilityDescriptor::acp_full(),
                        health: ProviderHealth {
                            provider_id,
                            available: false,
                            latency_ms: None,
                            message: None,
                        },
                    }],
                },
                sessions: Mutex::new(Vec::new()),
                probe_calls: AtomicUsize::new(0),
                cancel_calls: AtomicUsize::new(0),
                shutdown_calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl HostRuntime for FakeRuntime {
        async fn create_session(&self, request: CreateSessionRequest) -> HostResult<HostSession> {
            let session = HostSession {
                id: HostSessionId::new(),
                provider_id: request.provider_id,
                state: SessionState::Ready,
                created_at: chrono::Utc::now(),
                active_op_id: None,
                active_op_ids: Vec::new(),
                negotiated_capabilities: CapabilityDescriptor::acp_full(),
                owner: request.owner,
                process_identity: None,
            };
            self.sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(session.clone());
            Ok(session)
        }

        async fn exec(
            &self,
            session_id: HostSessionId,
            op: HostOperation,
        ) -> HostResult<HostEventStream> {
            if !self
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .any(|session| session.id == session_id)
            {
                return Err(HostError::internal(format!(
                    "no provider mapped for session {session_id}"
                )));
            }
            let op_id = match &op {
                HostOperation::Prompt { op_id, .. } | HostOperation::SetModel { op_id, .. } => {
                    op_id.clone()
                }
                HostOperation::SetMode { .. } => self
                    .sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .find(|session| session.id == session_id)
                    .and_then(|session| session.active_op_id.clone())
                    .unwrap_or_default(),
            };
            let events = vec![
                Ok(HostEvent::MessageDelta(TextDeltaEvent {
                    session_id: session_id.to_string(),
                    op_id: op_id.to_string(),
                    text: "transformed:probe".to_string(),
                })),
                Ok(HostEvent::OpFinished(OperationFinishedEvent {
                    session_id: session_id.to_string(),
                    op_id: op_id.to_string(),
                    reason: FinishReason::EndTurn,
                })),
            ];
            Ok(Box::pin(futures_util::stream::iter(events)))
        }

        async fn cancel(&self, _op_id: HostOperationId) -> HostResult<()> {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn health(&self) -> HostResult<HostHealth> {
            Ok(HostHealth {
                running: true,
                active_sessions: 0,
                active_operations: 0,
            })
        }

        async fn shutdown(&self) -> HostResult<()> {
            Ok(())
        }

        async fn shutdown_session(&self, session_id: HostSessionId) -> HostResult<()> {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            self.sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|session| session.id != session_id);
            Ok(())
        }

        async fn list_sessions(&self) -> HostResult<Vec<HostSession>> {
            Ok(self
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone())
        }

        async fn provider_catalog(&self) -> HostResult<ProviderCatalog> {
            Ok(self.catalog.clone())
        }

        async fn probe_provider(
            &self,
            provider_id: ProviderId,
            _request: ProbeRequest,
        ) -> HostResult<ProviderHealth> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ProviderHealth {
                provider_id,
                available: true,
                latency_ms: Some(7),
                message: Some("initialize handshake succeeded".to_string()),
            })
        }

        fn subscribe_events(
            &self,
            _session_id: HostSessionId,
        ) -> broadcast::Receiver<ProviderHostEvent> {
            broadcast::channel(1).0.subscribe()
        }

        fn agent_config(&self) -> AgentHostConfig {
            AgentHostConfig::default()
        }
    }

    fn owner() -> SessionOwner {
        SessionOwner {
            creator_id: "ctr_test".to_string(),
            workspace_root: PathBuf::from("/tmp/workspace"),
            orchestration_run_id: None,
        }
    }

    fn port(runtime: Arc<FakeRuntime>) -> HostProviderPort {
        HostProviderPort::new(HostRuntimeSlot::new(runtime))
    }

    fn launch_payload(provider_id: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut payload = serde_json::Map::new();
        payload.insert(
            "provider_id".into(),
            serde_json::Value::String(provider_id.into()),
        );
        payload.insert(
            "cwd".into(),
            serde_json::Value::String("/tmp/workspace".into()),
        );
        payload.insert("mcp_servers".into(), serde_json::Value::Array(Vec::new()));
        payload.insert(
            "owner".into(),
            serde_json::to_value(owner()).expect("owner value"),
        );
        payload
    }

    fn probe_payload(provider_id: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut payload = launch_payload(provider_id);
        payload.insert("timeout_ms".into(), serde_json::Value::from(500_u64));
        payload
    }

    #[tokio::test]
    async fn launch_returns_ok_with_session_id() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime.clone());
        let reply = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Launch,
                operation_id: None,
                payload: launch_payload(PROVIDER),
                request_id: "r-launch".to_string(),
                session_id: None,
            })
            .await
            .expect("launch succeeds");
        assert!(reply.ok);
        let session_id = reply.session_id.expect("session id");
        assert!(Uuid::parse_str(&session_id).is_ok());
        assert_eq!(
            runtime
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn raw_lane_launch_execute_next_streams_text_and_one_end_turn_terminal() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        let launch = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Launch,
                operation_id: None,
                payload: launch_payload(PROVIDER),
                request_id: "r-launch".to_string(),
                session_id: None,
            })
            .await
            .expect("launch succeeds");
        assert!(launch.ok);
        let session_id = launch.session_id.expect("launch returns session id");

        let op_id = HostOperationId::new();
        let payload = serde_json::to_value(HostOperation::Prompt {
            op_id: op_id.clone(),
            content: vec![HostContentBlock::Text {
                text: "probe".to_string(),
            }],
            permission_scope: None,
        })
        .expect("prompt payload")
        .as_object()
        .expect("payload object")
        .clone();
        let execute = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload,
                request_id: "r-exec".to_string(),
                session_id: Some(session_id.clone()),
            })
            .await
            .expect("execute succeeds");
        assert!(execute.ok);
        assert_eq!(execute.session_id.as_deref(), Some(session_id.as_str()));
        let op_str = op_id.to_string();
        assert_eq!(execute.operation_id.as_deref(), Some(op_str.as_str()));

        let batch = port
            .next(op_str.clone(), 16, 4096)
            .await
            .expect("next streams the operation events");
        assert!(!batch.has_more, "terminal batch reports no more events");
        assert_eq!(batch.events.len(), 2);
        assert!(matches!(
            &batch.events[0],
            NexusProviderHostEvent::MessageDelta { text, op_id, .. }
                if text == "transformed:probe" && op_id == &op_str
        ));
        assert!(matches!(
            &batch.events[1],
            NexusProviderHostEvent::OpFinished { reason, op_id, .. }
                if *reason == ProviderEventBatchEventsItemOpFinishedReason::EndTurn
                    && op_id == &op_str
        ));
        assert_eq!(
            batch
                .events
                .iter()
                .filter(|event| matches!(
                    event,
                    NexusProviderHostEvent::OpFinished { .. }
                        | NexusProviderHostEvent::OpFailed { .. }
                ))
                .count(),
            1,
            "exactly one terminal event: {:?}",
            batch.events
        );

        let pruned = port
            .next(op_str, 16, 4096)
            .await
            .expect_err("a completed operation is pruned after terminal delivery");
        assert_eq!(pruned.code, CoreErrorCode::NotFound);
    }

    async fn launch_and_execute(port: &HostProviderPort) -> (String, String) {
        let launch = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Launch,
                operation_id: None,
                payload: launch_payload(PROVIDER),
                request_id: "r-launch".to_string(),
                session_id: None,
            })
            .await
            .expect("launch succeeds");
        let session_id = launch.session_id.expect("launch returns session id");
        let op_id = HostOperationId::new();
        let op_str = op_id.to_string();
        let payload = serde_json::to_value(HostOperation::Prompt {
            op_id,
            content: vec![HostContentBlock::Text {
                text: "probe".to_string(),
            }],
            permission_scope: None,
        })
        .expect("prompt payload")
        .as_object()
        .expect("payload object")
        .clone();
        let execute = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload,
                request_id: "r-exec".to_string(),
                session_id: Some(session_id.clone()),
            })
            .await
            .expect("execute succeeds");
        assert_eq!(execute.operation_id.as_deref(), Some(op_str.as_str()));
        (session_id, op_str)
    }

    #[tokio::test]
    async fn shutdown_clears_session_operations() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        let (session_id, op_id) = launch_and_execute(&port).await;
        let reply = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Shutdown,
                operation_id: None,
                payload: serde_json::Map::new(),
                request_id: "r-shutdown".to_string(),
                session_id: Some(session_id),
            })
            .await
            .expect("shutdown succeeds");
        assert!(reply.ok);
        let err = port
            .next(op_id, 16, 4096)
            .await
            .expect_err("shutdown clears the session's registered operations");
        assert_eq!(err.code, CoreErrorCode::NotFound);
    }

    #[tokio::test]
    async fn runtime_reload_clears_registered_operations() {
        let runtime = Arc::new(FakeRuntime::new());
        let slot = HostRuntimeSlot::new(runtime);
        let port = HostProviderPort::new(slot.clone());
        let (_session_id, op_id) = launch_and_execute(&port).await;
        slot.replace(Arc::new(FakeRuntime::new()));
        let err = port
            .next(op_id, 16, 4096)
            .await
            .expect_err("a runtime reload clears registered operations");
        assert_eq!(err.code, CoreErrorCode::NotFound);
    }

    #[tokio::test]
    async fn execute_with_unknown_session_reports_base_no_provider_mapped() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        let session_id = Uuid::new_v4();
        let payload = serde_json::to_value(HostOperation::Prompt {
            op_id: HostOperationId::new(),
            content: vec![HostContentBlock::Text {
                text: "probe".to_string(),
            }],
            permission_scope: None,
        })
        .expect("prompt payload")
        .as_object()
        .expect("payload object")
        .clone();
        let err = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload,
                request_id: "r-exec-unknown".to_string(),
                session_id: Some(session_id.to_string()),
            })
            .await
            .expect_err("unknown session must fail");
        assert_eq!(err.code, CoreErrorCode::Internal);
        assert_eq!(err.http_status, Some(500));
        assert_eq!(
            err.message,
            format!("internal host error: no provider mapped for session {session_id}")
        );
    }

    #[tokio::test]
    async fn execute_rejects_missing_session_and_invalid_payload() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        let missing = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload: serde_json::Map::new(),
                request_id: "r-exec-missing".to_string(),
                session_id: None,
            })
            .await
            .expect_err("missing session id is invalid input");
        assert_eq!(missing.code, CoreErrorCode::InvalidInput);
        assert_eq!(missing.http_status, Some(400));

        let malformed = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload: serde_json::Map::new(),
                request_id: "r-exec-malformed".to_string(),
                session_id: Some(Uuid::new_v4().to_string()),
            })
            .await
            .expect_err("invalid operation payload is invalid input");
        assert_eq!(malformed.code, CoreErrorCode::InvalidInput);
        assert_eq!(malformed.http_status, Some(400));

        let bad_session = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload: serde_json::Map::new(),
                request_id: "r-exec-bad-session".to_string(),
                session_id: Some("not-a-uuid".to_string()),
            })
            .await
            .expect_err("malformed session id is invalid input");
        assert_eq!(bad_session.code, CoreErrorCode::InvalidInput);
        assert_eq!(bad_session.http_status, Some(400));
    }

    #[tokio::test]
    async fn probe_returns_runtime_health() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime.clone());
        let reply = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Probe,
                operation_id: None,
                payload: probe_payload(PROVIDER),
                request_id: "r-probe".to_string(),
                session_id: None,
            })
            .await
            .expect("probe succeeds");
        assert!(reply.ok);
        let health = reply.health.expect("health");
        assert_eq!(health.provider_id, PROVIDER);
        assert!(health.available);
        assert_eq!(health.latency_ms, Some(7));
        assert_eq!(runtime.probe_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unregistered_provider_is_not_found() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        for method in [ProviderCallMethod::Probe, ProviderCallMethod::Launch] {
            let err = port
                .call(ProviderCall {
                    deadline_ms: 1_000,
                    method,
                    operation_id: None,
                    payload: launch_payload("missing-provider"),
                    request_id: "r-missing".to_string(),
                    session_id: None,
                })
                .await
                .expect_err("unknown provider must be NotFound");
            assert_eq!(err.code, CoreErrorCode::NotFound);
            assert_eq!(err.http_status, Some(404));
            assert_eq!(err.message, "provider missing-provider not registered");
        }
    }

    #[tokio::test]
    async fn cancel_capability_check_matches_every_active_operation_id() {
        let runtime = Arc::new(FakeRuntime::new());
        let op1 = HostOperationId::new();
        let op2 = HostOperationId::new();
        let session_id = HostSessionId::new();
        runtime
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(HostSession {
                id: session_id.clone(),
                provider_id: ProviderId::new(PROVIDER),
                state: SessionState::Busy(op1.clone()),
                created_at: chrono::Utc::now(),
                active_op_id: Some(op1.clone()),
                active_op_ids: vec![op1, op2.clone()],
                negotiated_capabilities: CapabilityDescriptor {
                    cancellation: false,
                    ..CapabilityDescriptor::acp_full()
                },
                owner: owner(),
                process_identity: None,
            });
        let port = port(runtime.clone());
        let err = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Cancel,
                operation_id: Some(op2.to_string()),
                payload: serde_json::Map::new(),
                request_id: "r-cancel".to_string(),
                session_id: Some(session_id.to_string()),
            })
            .await
            .expect_err("a non-cancellable session refuses every active operation");
        assert_eq!(err.code, CoreErrorCode::NotSupported);
        assert_eq!(runtime.cancel_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn next_of_unknown_operation_is_not_found() {
        let runtime = Arc::new(FakeRuntime::new());
        let port = port(runtime);
        let err = port
            .next("op-missing".to_string(), 16, 4096)
            .await
            .expect_err("unknown operation must be NotFound");
        assert_eq!(err.code, CoreErrorCode::NotFound);
        assert_eq!(err.http_status, Some(404));
        assert_eq!(err.message, "operation op-missing not found");
    }
}

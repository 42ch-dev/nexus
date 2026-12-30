//! Real host-runtime conformance: a scripted provider session opened through
//! the production [`HubRuntime`] emits its mapped wire stream, which must pass
//! the neutral provider conformance runner.
//!
//! # Base → CP scenario mapping
//!
//! The removed `nexus-agent-host` adapter suite (`adapters.rs`, 15 scenarios)
//! spawned real provider CLIs; `agents-hub` owns those drivers now. The
//! equivalent behaviors are covered here by scripted `agents-hub` sessions
//! driven through the real `HubRuntime` and wire mapping:
//!
//! - claude/codex/dsh happy path → [`scripted_host_runtime_stream_conforms`]
//! - claude/codex/dsh mid-stream tool call →
//!   [`scripted_mid_stream_tool_call_maps_tool_events_and_conforms`]
//! - claude/codex/dsh malformed frame →
//!   [`scripted_malformed_frame_fails_once_with_protocol_terminal`]
//! - claude cancel → [`scripted_cancel_emits_cancelled_terminal`]
//! - dsh cancel honest no-op →
//!   [`scripted_cancel_honest_noop_completes_turn`]
//! - dsh two messages → [`scripted_two_messages_conform`]
//! - dsh partial-then-fail →
//!   [`scripted_partial_then_fail_has_one_terminal`]
//! - mid-stream `TurnFrame::Usage` →
//!   [`scripted_mid_stream_usage_emits_no_extra_wire_events_and_conforms`]
//! - `FailureStage::Stream` + `DiagnosticContext` refusal →
//!   [`scripted_stream_failure_with_diagnostic_conforms`]
//! - codex mutated frame →
//!   [`mutated_wire_stream_turns_runner_red`]

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::unwrap_in_result)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents_hub::{
    AbortObservation, Attestation, Capabilities, CapabilitySupport, CapabilitySupportSet, Cleanup,
    DiagnosticContext, Driver, DriverId, FailureStage, FrameSink, HostAuthStatus, LeaderExit,
    ModelSelection, ProbeReport, ProfileBinding, PureReasoningSupport, ReclaimProof, ReclaimReason,
    Refusal, Refused, RuntimeHandle, RuntimeRegistry, Session, SessionHandle, SessionOptions,
    SessionProfile, StopReason, StructuredShotSupport, ToolCallStatus, Transport, TreeExit,
    TurnFrame, TurnOutcome, TurnRequest, Usage, UsageFrame, VerifiedRuntime,
};
use async_trait::async_trait;
use futures_util::StreamExt;
use nexus_contracts::generated::core::provider_host_event::ProviderHostEventFinishReason;
use nexus_contracts::generated::core::ProviderHostEvent;
use nexus_core::host::agents_hub::HubRuntime;
use nexus_core::host::types::{
    AgentHostConfig, CreateSessionRequest, HostContentBlock, HostEventStream, HostOperation,
    HostOperationId, HostSessionId, ProviderId, SessionOwner,
};
use nexus_core::host::HostRuntime;
use nexus_provider_conformance::{
    run_conformance, ConformanceConfig, InvariantId, ProviderHostEventStream,
};
use tokio::sync::Notify;

const PROVIDER_ID: &str = "mock-acp";

fn write_executable(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("set executable");
    }
}

/// Scripted provider behaviors equivalent to the removed Base adapter
/// scenarios.
#[derive(Clone, Copy, Debug)]
enum Scenario {
    Happy,
    MidStreamToolCall,
    MalformedFrame,
    Cancel,
    CancelHonestNoop,
    TwoMessages,
    PartialThenFail,
    MidStreamUsage,
    StreamFailureWithDiagnostic,
}

struct ScriptedSession {
    handle: SessionHandle,
    scenario: Scenario,
    cancelled: Arc<Notify>,
}

fn push_sample_tool_call(sink: &mut dyn FrameSink) -> Result<(), Refused> {
    sink.push(TurnFrame::ToolCall {
        id: "call-1".to_string(),
        name: "read".to_string(),
        input: serde_json::json!({ "path": "a" }),
    })?;
    sink.push(TurnFrame::ToolCallUpdate {
        id: "call-1".to_string(),
        output: "done".to_string(),
        status: Some(ToolCallStatus::Completed),
        is_error: Some(false),
        exit_code: Some(0),
        diff: None,
    })
}

#[async_trait]
impl Session for ScriptedSession {
    fn id(&self) -> SessionHandle {
        self.handle.clone()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            streaming: true,
            cancel: true,
            permission_policy: false,
            mcp_injection: false,
            resume: false,
        }
    }

    async fn attest(&self) -> Result<Attestation, Refused> {
        Err(Refusal::Unsupported.into())
    }

    async fn turn(
        &self,
        _request: TurnRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<TurnOutcome, Refused> {
        match self.scenario {
            Scenario::Happy => {
                sink.push(TurnFrame::Text {
                    delta: "hello".to_string(),
                })?;
                sink.push(TurnFrame::Thought {
                    delta: "thinking".to_string(),
                })?;
                push_sample_tool_call(sink)?;
                Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: None,
                })
            }
            Scenario::MidStreamToolCall => {
                sink.push(TurnFrame::Text {
                    delta: "hello".to_string(),
                })?;
                push_sample_tool_call(sink)?;
                Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: None,
                })
            }
            Scenario::MalformedFrame => {
                Err(Refused::new(Refusal::ProtocolError, "malformed frame"))
            }
            Scenario::Cancel => {
                sink.push(TurnFrame::Text {
                    delta: "partial".to_string(),
                })?;
                self.cancelled.notified().await;
                Ok(TurnOutcome {
                    stop: StopReason::Cancelled,
                    usage: None,
                })
            }
            Scenario::CancelHonestNoop => {
                sink.push(TurnFrame::Text {
                    delta: "done".to_string(),
                })?;
                Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: None,
                })
            }
            Scenario::TwoMessages => {
                sink.push(TurnFrame::Text {
                    delta: "A".to_string(),
                })?;
                sink.push(TurnFrame::Text {
                    delta: "B".to_string(),
                })?;
                Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: None,
                })
            }
            Scenario::PartialThenFail => {
                sink.push(TurnFrame::Text {
                    delta: "partial".to_string(),
                })?;
                Err(Refused::new(Refusal::Timeout, "deadline elapsed"))
            }
            Scenario::MidStreamUsage => {
                let first = Usage::new(120, 45);
                let final_usage = Usage::new(140, 60);
                sink.push(TurnFrame::Usage {
                    usage: UsageFrame::from(first),
                })?;
                sink.push(TurnFrame::Text {
                    delta: "hi".to_string(),
                })?;
                sink.push(TurnFrame::Usage {
                    usage: UsageFrame::from(final_usage),
                })?;
                Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: Some(final_usage),
                })
            }
            Scenario::StreamFailureWithDiagnostic => {
                let message = format!("stream failed: {}", "x".repeat(600));
                Err(
                    Refused::new(Refusal::ProtocolError, message).with_diagnostic(
                        DiagnosticContext::new(FailureStage::Stream)
                            .with_exit_code(137)
                            .with_protocol_code(-32000),
                    ),
                )
            }
        }
    }

    async fn set_model(&self, _selection: ModelSelection) -> Result<(), Refused> {
        Err(Refusal::Unsupported.into())
    }

    async fn cancel(&self) -> Result<(), Refused> {
        if matches!(self.scenario, Scenario::Cancel) {
            self.cancelled.notify_one();
        }
        Ok(())
    }

    async fn close(&self) -> Result<ReclaimProof, Refused> {
        Ok(ReclaimProof::new(
            None,
            ReclaimReason::Shutdown,
            LeaderExit::NotObserved,
            TreeExit::Gone,
            AbortObservation::NotRequested,
            Cleanup::NotNeeded,
        ))
    }
}

struct ScriptedDriver {
    scenario: Scenario,
}

#[async_trait]
impl Driver for ScriptedDriver {
    fn id(&self) -> DriverId {
        DriverId::Acp
    }

    fn transport(&self) -> Transport {
        Transport::Acp { args: Vec::new() }
    }

    fn declared(&self) -> Capabilities {
        Capabilities {
            streaming: true,
            cancel: true,
            permission_policy: false,
            mcp_injection: false,
            resume: false,
        }
    }

    async fn probe(
        &self,
        runtime: &RuntimeHandle,
        _registry: &RuntimeRegistry,
        profile: SessionProfile,
    ) -> Result<ProbeReport, Refused> {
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
            HostAuthStatus::Ready,
            std::time::Duration::from_millis(1),
        ))
    }

    async fn open(
        &self,
        _runtime: &RuntimeHandle,
        _registry: &RuntimeRegistry,
        _options: SessionOptions,
    ) -> Result<Box<dyn Session>, Refused> {
        Ok(Box::new(ScriptedSession {
            handle: SessionHandle::mint(),
            scenario: self.scenario,
            cancelled: Arc::new(Notify::new()),
        }))
    }
}

fn open_runtime(scenario: Scenario) -> (tempfile::TempDir, HubRuntime, PathBuf) {
    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path().to_path_buf();
    let fixture = root.join("mock-agent");
    write_executable(&fixture, "#!/bin/sh\nexit 0\n");
    let driver: Arc<dyn Driver> = Arc::new(ScriptedDriver { scenario });
    let binding = ProfileBinding::new(
        "agentic".to_string(),
        vec![SessionProfile::Agentic],
        driver.transport(),
    );
    let verified = VerifiedRuntime::verify(PROVIDER_ID.to_string(), vec![binding], None, &fixture)
        .expect("verify fixture runtime");
    let hub = agents_hub::AgentsHub::with_drivers(vec![driver], root.clone());
    let handle = hub.registry().issue(verified);
    let runtime = HubRuntime::new(hub, AgentHostConfig::default());
    runtime.register_runtime(PROVIDER_ID.to_string(), handle);
    (tmp, runtime, root)
}

async fn open_session(runtime: &HubRuntime, root: &Path) -> HostSessionId {
    let owner = SessionOwner {
        creator_id: "creator-a".to_string(),
        workspace_root: root.to_path_buf(),
        orchestration_run_id: None,
    };
    runtime
        .create_session(CreateSessionRequest {
            provider_id: ProviderId::new(PROVIDER_ID),
            cwd: root.to_path_buf(),
            model: None,
            mode: None,
            mcp_servers: Vec::new(),
            metadata: serde_json::Value::Null,
            owner,
        })
        .await
        .expect("host session opens")
        .id
}

async fn prompt_stream(
    runtime: &HubRuntime,
    session_id: HostSessionId,
) -> (HostOperationId, HostEventStream) {
    let op_id = HostOperationId::new();
    let stream = runtime
        .exec(
            session_id,
            HostOperation::Prompt {
                op_id: op_id.clone(),
                content: vec![HostContentBlock::Text {
                    text: "hello".to_string(),
                }],
                permission_scope: None,
            },
        )
        .await
        .expect("prompt stream starts");
    (op_id, stream)
}

fn stream_of(events: Vec<ProviderHostEvent>) -> ProviderHostEventStream {
    futures_util::stream::iter(events.into_iter().map(Ok)).boxed()
}

async fn collect_events(stream: HostEventStream) -> Vec<ProviderHostEvent> {
    stream
        .map(|item| item.expect("stream item should be Ok"))
        .collect()
        .await
}

fn terminals(events: &[ProviderHostEvent]) -> Vec<&ProviderHostEvent> {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ProviderHostEvent::OpFinished(_) | ProviderHostEvent::OpFailed(_)
            )
        })
        .collect()
}

fn message_texts(events: &[ProviderHostEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderHostEvent::MessageDelta(delta) => Some(delta.text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn scripted_host_runtime_stream_conforms() {
    let (_tmp, runtime, root) = open_runtime(Scenario::Happy);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let wire: ProviderHostEventStream = Box::pin(stream.map(|item| {
        item.map_err(|err| err.to_string())
            .map(|event: ProviderHostEvent| event)
    }));

    let report = run_conformance(wire, ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
    assert_eq!(
        report.event_count, 6,
        "OpStarted, three mapped frames, ToolCallUpdate and OpFinished"
    );
}

/// Unknown/original session id: the real runtime reports the Base
/// `no provider mapped for session <uuid>` internal error.
#[tokio::test]
async fn unknown_session_execute_reports_no_provider_mapped() {
    let (_tmp, runtime, _root) = open_runtime(Scenario::Happy);
    let session_id = HostSessionId::new();
    let err = runtime
        .exec(
            session_id.clone(),
            HostOperation::Prompt {
                op_id: HostOperationId::new(),
                content: vec![HostContentBlock::Text {
                    text: "hello".to_string(),
                }],
                permission_scope: None,
            },
        )
        .await
        .err()
        .expect("unknown session must fail");
    assert!(
        err.to_string()
            .contains(&format!("no provider mapped for session {session_id}")),
        "unexpected error: {err}"
    );
}

/// Base claude/codex/dsh mid-stream tool-call scenarios.
#[tokio::test]
async fn scripted_mid_stream_tool_call_maps_tool_events_and_conforms() {
    let (_tmp, runtime, root) = open_runtime(Scenario::MidStreamToolCall);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderHostEvent::ToolCall(tool)
                if tool.tool_call_id == "call-1" && tool.tool_name == "read"
        )),
        "tool call must map onto the wire event: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderHostEvent::ToolCallUpdate(tool)
                if tool.tool_call_id == "call-1" && tool.content == "done"
        )),
        "tool call update must map onto the wire event: {events:?}"
    );
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base claude/codex/dsh malformed-frame scenarios: exactly one protocol
/// failure terminal, never a fabricated success.
#[tokio::test]
async fn scripted_malformed_frame_fails_once_with_protocol_terminal() {
    let (_tmp, runtime, root) = open_runtime(Scenario::MalformedFrame);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    let terminal_events = terminals(&events);
    assert_eq!(terminal_events.len(), 1, "exactly one terminal: {events:?}");
    assert!(
        matches!(
            terminal_events[0],
            ProviderHostEvent::OpFailed(failed) if failed.error_category == "protocol_error"
        ),
        "malformed frame must map to one protocol_error terminal: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderHostEvent::OpFinished(_))),
        "no fabricated success terminal: {events:?}"
    );
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base claude cancel scenario: cancellation ends the turn with one cancelled
/// terminal.
#[tokio::test]
async fn scripted_cancel_emits_cancelled_terminal() {
    let (_tmp, runtime, root) = open_runtime(Scenario::Cancel);
    let session_id = open_session(&runtime, &root).await;
    let (op_id, stream) = prompt_stream(&runtime, session_id).await;
    runtime.cancel(op_id).await.expect("cancel succeeds");
    let events = collect_events(stream).await;
    let terminal_events = terminals(&events);
    assert_eq!(terminal_events.len(), 1, "exactly one terminal: {events:?}");
    assert!(
        matches!(
            terminal_events[0],
            ProviderHostEvent::OpFinished(finished)
                if matches!(finished.reason, ProviderHostEventFinishReason::Cancelled)
        ),
        "cancelled turn must end with OpFinished(Cancelled): {events:?}"
    );
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base dsh cancel honest-no-op scenario: cancel returns Ok without aborting
/// the turn, which still completes normally.
#[tokio::test]
async fn scripted_cancel_honest_noop_completes_turn() {
    let (_tmp, runtime, root) = open_runtime(Scenario::CancelHonestNoop);
    let session_id = open_session(&runtime, &root).await;
    let (op_id, stream) = prompt_stream(&runtime, session_id).await;
    runtime
        .cancel(op_id)
        .await
        .expect("cancel is an honest Ok no-op");
    let events = collect_events(stream).await;
    let terminal_events = terminals(&events);
    assert_eq!(terminal_events.len(), 1, "exactly one terminal: {events:?}");
    assert!(
        matches!(
            terminal_events[0],
            ProviderHostEvent::OpFinished(finished)
                if matches!(finished.reason, ProviderHostEventFinishReason::EndTurn)
        ),
        "honest no-op cancel must leave the turn completing normally: {events:?}"
    );
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base dsh two-messages scenario: committed messages map to ordered deltas.
#[tokio::test]
async fn scripted_two_messages_conform() {
    let (_tmp, runtime, root) = open_runtime(Scenario::TwoMessages);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    assert_eq!(message_texts(&events), vec!["A", "B"], "{events:?}");
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base dsh partial-then-fail scenario: partial text followed by one terminal.
#[tokio::test]
async fn scripted_partial_then_fail_has_one_terminal() {
    let (_tmp, runtime, root) = open_runtime(Scenario::PartialThenFail);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    assert_eq!(message_texts(&events), vec!["partial"], "{events:?}");
    let terminal_events = terminals(&events);
    assert_eq!(terminal_events.len(), 1, "exactly one terminal: {events:?}");
    assert!(
        matches!(
            terminal_events[0],
            ProviderHostEvent::OpFailed(failed) if failed.error_category == "timeout"
        ),
        "partial-then-fail must end with one failure terminal: {events:?}"
    );
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Mid-stream `TurnFrame::Usage` interleaved with `TurnFrame::Text` emits zero
/// extra wire events (`OpStarted`, `MessageDelta`, `OpFinished(EndTurn)`) and
/// passes conformance.
#[tokio::test]
async fn scripted_mid_stream_usage_emits_no_extra_wire_events_and_conforms() {
    let (_tmp, runtime, root) = open_runtime(Scenario::MidStreamUsage);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    assert_eq!(
        events.len(),
        3,
        "mid-stream usage must emit zero extra wire events: {events:?}"
    );
    assert!(matches!(events[0], ProviderHostEvent::OpStarted(_)));
    assert!(matches!(
        &events[1],
        ProviderHostEvent::MessageDelta(delta) if delta.text == "hi"
    ));
    assert!(matches!(
        &events[2],
        ProviderHostEvent::OpFinished(finished)
            if matches!(finished.reason, ProviderHostEventFinishReason::EndTurn)
    ));
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
    assert_eq!(report.event_count, 3);
}

/// Refusal with `FailureStage::Stream` and `DiagnosticContext` (`exit_code`,
/// `protocol_code`) maps to one conforming `OpFailed` (closed 7-token
/// `error_category` and <= 512B message). Sanitized `tracing` non-echo of
/// `refused.message` is covered deterministically in `wire.rs` unit tests.
#[tokio::test]
async fn scripted_stream_failure_with_diagnostic_conforms() {
    let (_tmp, runtime, root) = open_runtime(Scenario::StreamFailureWithDiagnostic);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;

    let terminal_events = terminals(&events);
    assert_eq!(terminal_events.len(), 1, "exactly one terminal: {events:?}");
    match terminal_events[0] {
        ProviderHostEvent::OpFailed(failed) => {
            assert_eq!(failed.error_category, "protocol_error");
            assert_eq!(failed.error_message.len(), 512);
        }
        other => panic!("expected OpFailed terminal, got {other:?}"),
    }

    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

/// Base codex mutated-frame scenario: a mutated stream turns the runner red.
#[tokio::test]
async fn mutated_wire_stream_turns_runner_red() {
    let (_tmp, runtime, root) = open_runtime(Scenario::Happy);
    let session_id = open_session(&runtime, &root).await;
    let (_op_id, stream) = prompt_stream(&runtime, session_id).await;
    let events = collect_events(stream).await;
    let mutated: Vec<ProviderHostEvent> = events
        .into_iter()
        .filter(|event| !matches!(event, ProviderHostEvent::OpStarted(_)))
        .collect();
    let report = run_conformance(stream_of(mutated), ConformanceConfig::default()).await;
    assert!(
        !report.passed(),
        "a mutated stream must turn the runner red: {report}"
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.invariant == InvariantId::ExactlyOneStarted),
        "findings: {report}"
    );
}

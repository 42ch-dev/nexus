//! Real host-runtime conformance: a scripted provider session opened through
//! the production [`HubRuntime`] emits its mapped wire stream, which must pass
//! the neutral provider conformance runner.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::unwrap_in_result)]

use std::path::Path;
use std::sync::Arc;

use agents_hub::{
    AbortObservation, Attestation, Capabilities, CapabilitySupport, CapabilitySupportSet, Cleanup,
    Driver, DriverId, FrameSink, HostAuthStatus, LeaderExit, ModelSelection, ProbeReport,
    ProfileBinding, PureReasoningSupport, ReclaimProof, ReclaimReason, Refusal, Refused,
    RuntimeHandle, RuntimeRegistry, Session, SessionHandle, SessionOptions, SessionProfile,
    StopReason, StructuredShotSupport, ToolCallStatus, Transport, TreeExit, TurnFrame, TurnOutcome,
    TurnRequest, VerifiedRuntime,
};
use async_trait::async_trait;
use futures_util::StreamExt;
use nexus_contracts::generated::core::ProviderHostEvent;
use nexus_core::host::agents_hub::HubRuntime;
use nexus_core::host::types::{
    AgentHostConfig, CreateSessionRequest, HostContentBlock, HostOperation, HostOperationId,
    ProviderId, SessionOwner,
};
use nexus_core::host::HostRuntime;
use nexus_provider_conformance::{run_conformance, ConformanceConfig, ProviderHostEventStream};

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

struct ScriptedSession {
    handle: SessionHandle,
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
        sink.push(TurnFrame::Text {
            delta: "hello".to_string(),
        })?;
        sink.push(TurnFrame::Thought {
            delta: "thinking".to_string(),
        })?;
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
        })?;
        Ok(TurnOutcome {
            stop: StopReason::EndTurn,
            usage: None,
        })
    }

    async fn set_model(&self, _selection: ModelSelection) -> Result<(), Refused> {
        Err(Refusal::Unsupported.into())
    }

    async fn cancel(&self) -> Result<(), Refused> {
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

struct ScriptedDriver;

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
        }))
    }
}

#[tokio::test]
async fn scripted_host_runtime_stream_conforms() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path();
    let fixture = root.join("mock-agent");
    write_executable(&fixture, "#!/bin/sh\nexit 0\n");
    let driver: Arc<dyn Driver> = Arc::new(ScriptedDriver);
    let binding = ProfileBinding::new(
        "agentic".to_string(),
        vec![SessionProfile::Agentic],
        driver.transport(),
    );
    let verified = VerifiedRuntime::verify(PROVIDER_ID.to_string(), vec![binding], None, &fixture)
        .expect("verify fixture runtime");
    let hub = agents_hub::AgentsHub::with_drivers(vec![driver], root.to_path_buf());
    let handle = hub.registry().issue(verified);
    let runtime = HubRuntime::new(hub, AgentHostConfig::default());
    runtime.register_runtime(PROVIDER_ID.to_string(), handle);

    let owner = SessionOwner {
        creator_id: "creator-a".to_string(),
        workspace_root: root.to_path_buf(),
        orchestration_run_id: None,
    };
    let session = runtime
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
        .expect("host session opens");
    let op_id = HostOperationId::new();
    let stream = runtime
        .exec(
            session.id,
            HostOperation::Prompt {
                op_id,
                content: vec![HostContentBlock::Text {
                    text: "hello".to_string(),
                }],
                permission_scope: None,
            },
        )
        .await
        .expect("prompt stream starts");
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

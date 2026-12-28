//! Stream-level conformance tests over the retained wire `ProviderHostEvent`
//! contract.
//!
//! `agents-hub` owns provider drivers and their turn mapping; this crate only
//! asserts invariants over the wire stream a host mapping produces. The tests
//! below feed deterministic wire streams through the neutral runner and pin
//! the conformant and non-conformant shapes.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::unwrap_in_result)]

use futures_util::StreamExt;
use nexus_contracts::generated::core::provider_host_event::{
    ProviderHostEventFinishReason, ProviderHostEventOpFailed, ProviderHostEventOpFinished,
    ProviderHostEventOpStarted, ProviderHostEventPlanUpdate, ProviderHostEventSessionCreated,
    ProviderHostEventSessionStopReason, ProviderHostEventSessionStopped, ProviderHostEventStatus,
    ProviderHostEventStatusLevel, ProviderHostEventTextDelta, ProviderHostEventToolCall,
    ProviderHostEventToolCallUpdate,
};
use nexus_contracts::generated::core::ProviderHostEvent;
use nexus_provider_conformance::{
    run_conformance, ConformanceConfig, ConformanceReport, InvariantId, ProviderHostEventStream,
};

const SESSION: &str = "session-1";
const OP: &str = "op-1";

fn op_started() -> ProviderHostEvent {
    ProviderHostEvent::OpStarted(ProviderHostEventOpStarted {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
    })
}

fn message_delta(text: &str) -> ProviderHostEvent {
    ProviderHostEvent::MessageDelta(ProviderHostEventTextDelta {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        text: text.to_string(),
    })
}

fn thought_delta(text: &str) -> ProviderHostEvent {
    ProviderHostEvent::ThoughtDelta(ProviderHostEventTextDelta {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        text: text.to_string(),
    })
}

fn tool_call() -> ProviderHostEvent {
    ProviderHostEvent::ToolCall(ProviderHostEventToolCall {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        tool_call_id: "call-1".to_string(),
        tool_name: "read".to_string(),
    })
}

fn tool_call_update() -> ProviderHostEvent {
    ProviderHostEvent::ToolCallUpdate(ProviderHostEventToolCallUpdate {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        tool_call_id: "call-1".to_string(),
        content: "done".to_string(),
    })
}

fn plan_update() -> ProviderHostEvent {
    ProviderHostEvent::PlanUpdate(ProviderHostEventPlanUpdate {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        content: "plan".to_string(),
    })
}

fn status(level: ProviderHostEventStatusLevel) -> ProviderHostEvent {
    ProviderHostEvent::Status(ProviderHostEventStatus {
        session_id: Some(SESSION.to_string()),
        level,
        message: "status".to_string(),
    })
}

fn op_finished(reason: ProviderHostEventFinishReason) -> ProviderHostEvent {
    ProviderHostEvent::OpFinished(ProviderHostEventOpFinished {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        reason,
    })
}

fn op_failed(category: &str, message: &str) -> ProviderHostEvent {
    ProviderHostEvent::OpFailed(ProviderHostEventOpFailed {
        session_id: SESSION.to_string(),
        op_id: OP.to_string(),
        error_category: category.to_string(),
        error_message: message.to_string(),
    })
}

fn session_created() -> ProviderHostEvent {
    ProviderHostEvent::SessionCreated(ProviderHostEventSessionCreated {
        session_id: SESSION.to_string(),
        provider_id: "acp".to_string(),
    })
}

fn session_stopped(reason: ProviderHostEventSessionStopReason) -> ProviderHostEvent {
    ProviderHostEvent::SessionStopped(ProviderHostEventSessionStopped {
        session_id: SESSION.to_string(),
        reason,
    })
}

fn stream_of(events: Vec<ProviderHostEvent>) -> ProviderHostEventStream {
    futures_util::stream::iter(events.into_iter().map(Ok)).boxed()
}

fn invariant_ids(report: &ConformanceReport) -> Vec<InvariantId> {
    report.findings.iter().map(|f| f.invariant).collect()
}

#[tokio::test]
async fn mapped_turn_stream_conforms() {
    let events = vec![
        session_created(),
        status(ProviderHostEventStatusLevel::Info),
        op_started(),
        thought_delta("thinking"),
        message_delta("hello"),
        tool_call(),
        tool_call_update(),
        plan_update(),
        op_finished(ProviderHostEventFinishReason::EndTurn),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
    assert_eq!(report.event_count, 9);
}

#[tokio::test]
async fn refused_turn_stream_conforms_with_one_terminal() {
    let events = vec![
        op_started(),
        message_delta("partial"),
        op_failed("timeout", "operation timed out"),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(report.passed(), "expected a clean report: {report}");
}

#[tokio::test]
async fn all_contract_stop_reasons_conform() {
    for reason in [
        ProviderHostEventFinishReason::EndTurn,
        ProviderHostEventFinishReason::MaxTokens,
        ProviderHostEventFinishReason::MaxTurnRequests,
        ProviderHostEventFinishReason::Refusal,
        ProviderHostEventFinishReason::Cancelled,
    ] {
        let events = vec![op_started(), op_finished(reason)];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(report.passed(), "expected a clean report: {report}");
    }
}

#[tokio::test]
async fn session_stopped_is_a_session_scoped_event() {
    for reason in [
        ProviderHostEventSessionStopReason::GracefulShutdown,
        ProviderHostEventSessionStopReason::ProviderExit,
        ProviderHostEventSessionStopReason::Error,
        ProviderHostEventSessionStopReason::Cancelled,
    ] {
        let events = vec![
            session_stopped(reason),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(report.passed(), "expected a clean report: {report}");
    }
}

#[tokio::test]
async fn missing_started_fails_conformance() {
    let events = vec![
        message_delta("hello"),
        op_finished(ProviderHostEventFinishReason::EndTurn),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::ExactlyOneStarted]);
}

#[tokio::test]
async fn duplicate_started_fails_conformance() {
    let events = vec![
        op_started(),
        op_started(),
        op_finished(ProviderHostEventFinishReason::EndTurn),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::ExactlyOneStarted]);
}

#[tokio::test]
async fn op_scoped_event_before_started_fails_ordering() {
    let events = vec![
        message_delta("early"),
        op_started(),
        op_finished(ProviderHostEventFinishReason::EndTurn),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::LifecycleOrdering]);
}

#[tokio::test]
async fn event_after_terminal_fails_ordering() {
    let events = vec![
        op_started(),
        op_finished(ProviderHostEventFinishReason::EndTurn),
        message_delta("late"),
    ];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::LifecycleOrdering]);
}

#[tokio::test]
async fn missing_terminal_fails_conformance() {
    let events = vec![op_started(), message_delta("hello")];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::SingleTerminal]);
}

#[tokio::test]
async fn stream_error_after_terminal_fails_conformance() {
    let stream = futures_util::stream::iter(vec![
        Ok(op_started()),
        Ok(op_finished(ProviderHostEventFinishReason::EndTurn)),
        Err("transport closed".to_string()),
    ])
    .boxed();
    let report = run_conformance(stream, ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(invariant_ids(&report), vec![InvariantId::SingleTerminal]);
}

#[tokio::test]
async fn vendor_error_category_fails_conformance() {
    let events = vec![op_started(), op_failed("vendor_raw", "raw vendor token")];
    let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
    assert!(!report.passed());
    assert_eq!(
        invariant_ids(&report),
        vec![InvariantId::ForbiddenValueExclusion]
    );
}

#[tokio::test]
async fn bounded_collection_reports_truncation() {
    let events = vec![op_started(), message_delta("a"), message_delta("b")];
    let config = ConformanceConfig {
        max_events: 2,
        ..ConformanceConfig::default()
    };
    let report = run_conformance(stream_of(events), config).await;
    assert!(!report.passed());
    assert!(report.truncated);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.invariant == InvariantId::BoundedStream),
        "findings: {report}"
    );
}

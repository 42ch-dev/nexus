//! nexus-provider-conformance — neutral provider stream conformance runner.
//!
//! A developer-visible CI gate: a PR that drifts the retained wire provider
//! stream lifecycle fails in CI without credentials. This crate consumes the
//! retained wire contract type
//! `nexus_contracts::generated::core::ProviderHostEvent` and asserts
//! stream-level invariants over one operation stream.
//!
//! The runner is provider-neutral: it is a pure function of the wire event
//! stream plus the [`ConformanceConfig`] bounds. It never parses vendor
//! frames or spawns provider processes.
//!
//! # Invariants
//!
//! - exactly one `OpStarted` ([`invariants::started`])
//! - bounded event count / duration ([`invariants::bounds`])
//! - lifecycle ordering: `OpStarted` before op-scoped events, terminal last
//!   ([`invariants::ordering`])
//! - single terminal: exactly one `OpFinished` | `OpFailed`, then the stream
//!   ends ([`invariants::terminal`])
//! - stop-reason consistency: closed wire stop-reason enums
//!   ([`invariants::stop_reason`])
//! - forbidden-value exclusion: closed `error_category`, 512-byte
//!   `error_message` cap, closed enum fields ([`invariants::values`])
//!
//! see docs/specs/agents/agent-host.md.

#![deny(clippy::unwrap_used)]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]

pub mod invariants;
pub mod model;

pub use model::{ConformanceConfig, ConformanceFinding, ConformanceReport, InvariantId};

use std::time::Instant;

use futures_util::stream::BoxStream;
use nexus_contracts::generated::core::ProviderHostEvent;

/// One wire provider stream. Stream-level failures are carried as `Err` items
/// and must be followed by no further items.
pub type ProviderHostEventStream = BoxStream<'static, Result<ProviderHostEvent, String>>;

/// Run the conformance checks over one operation stream.
///
/// Collects the stream under the configured bounds, then evaluates every
/// invariant over the collected events. The returned report carries one typed
/// [`ConformanceFinding`] per violation with event-index evidence.
#[must_use]
pub async fn run_conformance(
    stream: ProviderHostEventStream,
    config: ConformanceConfig,
) -> ConformanceReport {
    let started_at = Instant::now();
    let collected = invariants::bounds::collect(stream, config).await;

    let mut findings = collected.findings;
    findings.extend(invariants::started::check(&collected.events));
    findings.extend(invariants::ordering::check(&collected.events));
    findings.extend(invariants::terminal::check(
        &collected.events,
        collected.stream_error.as_ref(),
    ));
    findings.extend(invariants::stop_reason::check(&collected.events));
    findings.extend(invariants::values::check(&collected.events));

    ConformanceReport {
        findings,
        event_count: collected.events.len(),
        duration: started_at.elapsed(),
        truncated: collected.truncated,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Helpers that build retained wire `ProviderHostEvent` values for tests.

    use nexus_contracts::generated::core::provider_host_event::{
        ProviderHostEventFinishReason, ProviderHostEventOpFailed, ProviderHostEventOpFinished,
        ProviderHostEventOpStarted, ProviderHostEventPlanUpdate, ProviderHostEventSessionCreated,
        ProviderHostEventSessionStopReason, ProviderHostEventSessionStopped,
        ProviderHostEventStatus, ProviderHostEventStatusLevel, ProviderHostEventTextDelta,
        ProviderHostEventToolCall, ProviderHostEventToolCallUpdate,
    };
    use nexus_contracts::generated::core::ProviderHostEvent;

    const SESSION: &str = "session-1";
    const OP: &str = "op-1";

    pub fn op_started() -> ProviderHostEvent {
        ProviderHostEvent::OpStarted(ProviderHostEventOpStarted {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
        })
    }

    pub fn thought_delta() -> ProviderHostEvent {
        ProviderHostEvent::ThoughtDelta(ProviderHostEventTextDelta {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            text: "thinking".to_string(),
        })
    }

    pub fn message_delta() -> ProviderHostEvent {
        ProviderHostEvent::MessageDelta(ProviderHostEventTextDelta {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            text: "hello".to_string(),
        })
    }

    pub fn tool_call() -> ProviderHostEvent {
        ProviderHostEvent::ToolCall(ProviderHostEventToolCall {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            tool_call_id: "call_1".to_string(),
            tool_name: "bash".to_string(),
        })
    }

    pub fn tool_call_update() -> ProviderHostEvent {
        ProviderHostEvent::ToolCallUpdate(ProviderHostEventToolCallUpdate {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            tool_call_id: "call_1".to_string(),
            content: "done".to_string(),
        })
    }

    pub fn plan_update() -> ProviderHostEvent {
        ProviderHostEvent::PlanUpdate(ProviderHostEventPlanUpdate {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            content: "plan".to_string(),
        })
    }

    pub fn status(level: ProviderHostEventStatusLevel) -> ProviderHostEvent {
        ProviderHostEvent::Status(ProviderHostEventStatus {
            session_id: Some(SESSION.to_string()),
            level,
            message: "status".to_string(),
        })
    }

    pub fn op_finished(reason: ProviderHostEventFinishReason) -> ProviderHostEvent {
        ProviderHostEvent::OpFinished(ProviderHostEventOpFinished {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            reason,
        })
    }

    pub fn op_failed(category: &str, message: &str) -> ProviderHostEvent {
        ProviderHostEvent::OpFailed(ProviderHostEventOpFailed {
            session_id: SESSION.to_string(),
            op_id: OP.to_string(),
            error_category: category.to_string(),
            error_message: message.to_string(),
        })
    }

    pub fn session_created() -> ProviderHostEvent {
        ProviderHostEvent::SessionCreated(ProviderHostEventSessionCreated {
            session_id: SESSION.to_string(),
            provider_id: "mock".to_string(),
        })
    }

    pub fn session_stopped(reason: ProviderHostEventSessionStopReason) -> ProviderHostEvent {
        ProviderHostEvent::SessionStopped(ProviderHostEventSessionStopped {
            session_id: SESSION.to_string(),
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        message_delta, op_failed, op_finished, op_started, tool_call, tool_call_update,
    };
    use futures_util::StreamExt;
    use nexus_contracts::generated::core::provider_host_event::ProviderHostEventFinishReason;
    use std::time::Duration;

    fn stream_of(events: Vec<ProviderHostEvent>) -> ProviderHostEventStream {
        futures_util::stream::iter(events.into_iter().map(Ok)).boxed()
    }

    #[tokio::test]
    async fn happy_path_passes() {
        let events = vec![
            op_started(),
            message_delta(),
            tool_call(),
            tool_call_update(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(report.passed(), "expected clean report: {report}");
        assert_eq!(report.event_count, 5);
        assert!(!report.truncated);
    }

    #[tokio::test]
    async fn missing_started_is_reported() {
        let events = vec![
            message_delta(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(!report.passed());
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.invariant == InvariantId::ExactlyOneStarted),
            "findings: {report}"
        );
    }

    #[tokio::test]
    async fn duplicate_terminal_is_reported() {
        let events = vec![
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
            op_failed("provider_error", "boom"),
        ];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(!report.passed());
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.invariant == InvariantId::SingleTerminal),
            "findings: {report}"
        );
    }

    #[tokio::test]
    async fn forbidden_error_category_is_reported() {
        let events = vec![op_started(), op_failed("vendor_raw", "boom")];
        let report = run_conformance(stream_of(events), ConformanceConfig::default()).await;
        assert!(!report.passed());
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.invariant == InvariantId::ForbiddenValueExclusion),
            "findings: {report}"
        );
    }

    #[tokio::test]
    async fn event_count_bound_is_reported() {
        let events = vec![op_started(); 5];
        let config = ConformanceConfig {
            max_events: 3,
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

    #[tokio::test]
    async fn duration_bound_is_reported() {
        let stream = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(op_started())
        })
        .boxed();
        let config = ConformanceConfig {
            max_duration: Duration::from_millis(10),
            ..ConformanceConfig::default()
        };
        let report = run_conformance(stream, config).await;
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

    #[tokio::test]
    async fn stream_error_is_reported() {
        let stream =
            futures_util::stream::iter(vec![Ok(op_started()), Err("bad frame".to_string())])
                .boxed();
        let report = run_conformance(stream, ConformanceConfig::default()).await;
        assert!(!report.passed());
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.invariant == InvariantId::SingleTerminal),
            "findings: {report}"
        );
    }
}

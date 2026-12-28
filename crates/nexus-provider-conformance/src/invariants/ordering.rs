//! Invariant: lifecycle ordering.
//!
//! `OpStarted` must precede every op-scoped event (`ThoughtDelta`,
//! `MessageDelta`, `ToolCall`, `ToolCallUpdate`, `PlanUpdate`), and the
//! terminal event (`OpFinished` | `OpFailed`) must be the last event in the
//! stream.
//!
//! Session-scoped events are exempt from the "after `OpStarted`" rule:
//! `SessionCreated` (session bootstrap precedes the operation) and `Status`
//! (session-level status messages carry no `op_id`). The "terminal last" rule
//! applies to every event kind.

use nexus_contracts::generated::core::ProviderHostEvent;

use crate::model::{ConformanceFinding, InvariantId};

/// Whether the event is operation-scoped and must follow `OpStarted`.
const fn is_op_scoped(event: &ProviderHostEvent) -> bool {
    matches!(
        event,
        ProviderHostEvent::ThoughtDelta(_)
            | ProviderHostEvent::MessageDelta(_)
            | ProviderHostEvent::ToolCall(_)
            | ProviderHostEvent::ToolCallUpdate(_)
            | ProviderHostEvent::PlanUpdate(_)
    )
}

/// Whether the event is a terminal event.
const fn is_terminal(event: &ProviderHostEvent) -> bool {
    matches!(
        event,
        ProviderHostEvent::OpFinished(_) | ProviderHostEvent::OpFailed(_)
    )
}

/// Human-readable variant name for finding messages.
const fn variant_name(event: &ProviderHostEvent) -> &'static str {
    match event {
        ProviderHostEvent::SessionCreated(_) => "SessionCreated",
        ProviderHostEvent::OpStarted(_) => "OpStarted",
        ProviderHostEvent::ThoughtDelta(_) => "ThoughtDelta",
        ProviderHostEvent::MessageDelta(_) => "MessageDelta",
        ProviderHostEvent::ToolCall(_) => "ToolCall",
        ProviderHostEvent::ToolCallUpdate(_) => "ToolCallUpdate",
        ProviderHostEvent::PlanUpdate(_) => "PlanUpdate",
        ProviderHostEvent::Status(_) => "Status",
        ProviderHostEvent::OpFinished(_) => "OpFinished",
        ProviderHostEvent::OpFailed(_) => "OpFailed",
        ProviderHostEvent::SessionStopped(_) => "SessionStopped",
    }
}

/// Check lifecycle ordering over the collected events.
///
/// The missing-`OpStarted` case is owned by the [`crate::invariants::started`]
/// invariant; ordering stays silent when no `OpStarted` exists so one root
/// cause produces one finding.
#[must_use]
pub fn check(events: &[ProviderHostEvent]) -> Vec<ConformanceFinding> {
    let mut findings = Vec::new();
    let op_started_index = events
        .iter()
        .position(|event| matches!(event, ProviderHostEvent::OpStarted(_)));

    if let Some(started) = op_started_index {
        for (index, event) in events.iter().enumerate() {
            if is_op_scoped(event) && index < started {
                findings.push(ConformanceFinding {
                    invariant: InvariantId::LifecycleOrdering,
                    message: format!(
                        "{} at index {index} must follow OpStarted at index {started}",
                        variant_name(event)
                    ),
                    evidence: vec![index, started],
                });
            }
        }
    }

    if let Some(terminal) = events.iter().position(is_terminal) {
        if terminal + 1 < events.len() {
            findings.push(ConformanceFinding {
                invariant: InvariantId::LifecycleOrdering,
                message: format!(
                    "terminal event at index {terminal} must be the last event; {} event(s) follow",
                    events.len() - terminal - 1
                ),
                evidence: vec![terminal, events.len() - 1],
            });
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        message_delta, op_finished, op_started, plan_update, session_created, status,
        thought_delta, tool_call, tool_call_update,
    };
    use nexus_contracts::generated::core::provider_host_event::{
        ProviderHostEventFinishReason, ProviderHostEventStatusLevel,
    };

    #[test]
    fn started_before_op_scoped_events_passes() {
        let events = vec![
            op_started(),
            thought_delta(),
            message_delta(),
            tool_call(),
            tool_call_update(),
            plan_update(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }

    #[test]
    fn session_created_before_started_is_allowed() {
        let events = vec![
            session_created(),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }

    #[test]
    fn status_before_started_is_allowed() {
        let events = vec![
            status(ProviderHostEventStatusLevel::Info),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }

    #[test]
    fn message_delta_before_started_is_a_finding() {
        let events = vec![
            message_delta(),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert_eq!(findings.len(), 1, "expected one finding: {findings:?}");
        assert_eq!(findings[0].invariant, InvariantId::LifecycleOrdering);
        assert_eq!(findings[0].evidence, vec![0, 1]);
    }

    #[test]
    fn tool_call_before_started_is_a_finding() {
        let events = vec![
            tool_call(),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert_eq!(findings.len(), 1, "expected one finding: {findings:?}");
        assert_eq!(findings[0].evidence, vec![0, 1]);
    }

    #[test]
    fn plan_update_before_started_is_a_finding() {
        let events = vec![
            plan_update(),
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert_eq!(findings.len(), 1, "expected one finding: {findings:?}");
        assert_eq!(findings[0].evidence, vec![0, 1]);
    }

    #[test]
    fn events_after_terminal_are_a_finding() {
        let events = vec![
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
            message_delta(),
        ];
        let findings = check(&events);
        assert_eq!(findings.len(), 1, "expected one finding: {findings:?}");
        assert_eq!(findings[0].invariant, InvariantId::LifecycleOrdering);
        assert_eq!(findings[0].evidence, vec![1, 2]);
    }

    #[test]
    fn no_started_does_not_double_report_ordering() {
        let events = vec![
            message_delta(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }
}

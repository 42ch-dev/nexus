//! Invariant: stop-reason consistency.
//!
//! `OpFinished` must carry a wire `ProviderHostEventFinishReason`
//! (`EndTurn` | `MaxTokens` | `MaxTurnRequests` | `Refusal` | `Cancelled`) and
//! `SessionStopped` must carry a wire `ProviderHostEventSessionStopReason`
//! (`GracefulShutdown` | `ProviderExit` | `Error` | `Cancelled`).
//!
//! The wildcard arm of each match is the drift gate: a new wire variant must
//! trip conformance instead of passing silently.

use nexus_contracts::generated::core::provider_host_event::{
    ProviderHostEventFinishReason, ProviderHostEventSessionStopReason,
};
use nexus_contracts::generated::core::ProviderHostEvent;

use crate::model::{ConformanceFinding, InvariantId};

/// Check stop-reason consistency over the collected events.
#[must_use]
pub fn check(events: &[ProviderHostEvent]) -> Vec<ConformanceFinding> {
    let mut findings = Vec::new();
    for (index, event) in events.iter().enumerate() {
        match event {
            ProviderHostEvent::OpFinished(finished) => {
                #[allow(unreachable_patterns)] // drift gate: new variant must trip conformance
                match &finished.reason {
                    ProviderHostEventFinishReason::EndTurn
                    | ProviderHostEventFinishReason::MaxTokens
                    | ProviderHostEventFinishReason::MaxTurnRequests
                    | ProviderHostEventFinishReason::Refusal
                    | ProviderHostEventFinishReason::Cancelled => {}
                    _ => findings.push(ConformanceFinding {
                        invariant: InvariantId::StopReasonConsistency,
                        message: format!(
                            "OpFinished at index {index} carries a finish reason outside the closed contract set"
                        ),
                        evidence: vec![index],
                    }),
                }
            }
            ProviderHostEvent::SessionStopped(stopped) => {
                #[allow(unreachable_patterns)] // drift gate: new variant must trip conformance
                match &stopped.reason {
                    ProviderHostEventSessionStopReason::GracefulShutdown
                    | ProviderHostEventSessionStopReason::ProviderExit
                    | ProviderHostEventSessionStopReason::Error
                    | ProviderHostEventSessionStopReason::Cancelled => {}
                    _ => findings.push(ConformanceFinding {
                        invariant: InvariantId::StopReasonConsistency,
                        message: format!(
                            "SessionStopped at index {index} carries a session stop reason outside the closed contract set"
                        ),
                        evidence: vec![index],
                    }),
                }
            }
            _ => {}
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{op_finished, op_started, session_stopped};

    #[test]
    fn contract_finish_reasons_pass() {
        let events = vec![
            op_started(),
            op_finished(ProviderHostEventFinishReason::EndTurn),
            op_finished(ProviderHostEventFinishReason::MaxTokens),
            op_finished(ProviderHostEventFinishReason::MaxTurnRequests),
            op_finished(ProviderHostEventFinishReason::Refusal),
            op_finished(ProviderHostEventFinishReason::Cancelled),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }

    #[test]
    fn contract_session_stop_reasons_pass() {
        let events = vec![
            session_stopped(ProviderHostEventSessionStopReason::GracefulShutdown),
            session_stopped(ProviderHostEventSessionStopReason::ProviderExit),
            session_stopped(ProviderHostEventSessionStopReason::Error),
            session_stopped(ProviderHostEventSessionStopReason::Cancelled),
        ];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }

    #[test]
    fn non_stop_events_are_ignored() {
        let events = vec![op_started()];
        let findings = check(&events);
        assert!(findings.is_empty(), "expected no findings: {findings:?}");
    }
}

//! Mapping from the `agents-hub` turn surface to the retained Nexus wire
//! `ProviderHostEvent` contract.
//!
//! The mapping is intentionally lossy where the retained wire schema has no
//! field: tool input, tool lifecycle metadata and status level are dropped.
//! Turn usage snapshots (`TurnFrame::Usage` and `TurnOutcome::usage`) are
//! emitted as internal sanitized numeric `tracing` events on target
//! `nexus_core::host::usage` while the wire contract stays frozen per R2.
//! See the replacement ADR and `docs/specs/agents/agent-host.md`.
//!
//! Every mapped turn produces exactly one terminal event (`OpFinished` or
//! `OpFailed`). [`WireTurn`] latches the terminal so a later frame or a second
//! finish is rejected instead of being appended after the terminal.

use agents_hub::{FailureStage, Refusal, Refused, StopReason, TurnFrame, TurnOutcome, Usage};
use nexus_contracts::generated::core::provider_host_event::{
    ProviderHostEventFinishReason, ProviderHostEventOpFailed, ProviderHostEventOpFinished,
    ProviderHostEventPlanUpdate, ProviderHostEventStatus, ProviderHostEventStatusLevel,
    ProviderHostEventTextDelta, ProviderHostEventToolCall, ProviderHostEventToolCallUpdate,
};
use nexus_contracts::generated::core::ProviderHostEvent;

/// Maximum `OpFailed::error_message` bytes retained by the wire contract.
const MAX_ERROR_MESSAGE_BYTES: usize = 512;

/// A wire-stream invariant violation detected before emitting an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireMapError {
    /// A frame arrived after the turn's terminal event was emitted.
    AfterTerminal,
    /// A second terminal was requested for the same turn.
    DuplicateTerminal,
}

/// Map one `agents-hub` turn frame to the retained wire event.
///
/// Returns `None` for an unrecognized future frame variant: the wire schema
/// has no representation for it, and dropping it is preferable to fabricating
/// a different event.
///
/// Lossy fields:
/// - `ToolCall::input` is dropped (`ProviderHostEventToolCall` has no input).
/// - `ToolCallUpdate::{status, is_error, exit_code, diff}` are dropped; only
///   `output` maps to `content`.
/// - `Status` has no level in `agents-hub` and maps to `Info`.
pub(crate) fn frame_to_wire(
    session_id: &str,
    op_id: &str,
    frame: &TurnFrame,
) -> Option<ProviderHostEvent> {
    match frame {
        TurnFrame::Text { delta } => Some(ProviderHostEvent::MessageDelta(
            ProviderHostEventTextDelta {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                text: delta.clone(),
            },
        )),
        TurnFrame::Thought { delta } => Some(ProviderHostEvent::ThoughtDelta(
            ProviderHostEventTextDelta {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                text: delta.clone(),
            },
        )),
        TurnFrame::ToolCall { id, name, .. } => {
            Some(ProviderHostEvent::ToolCall(ProviderHostEventToolCall {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                tool_call_id: id.clone(),
                tool_name: name.clone(),
            }))
        }
        TurnFrame::ToolCallUpdate { id, output, .. } => Some(ProviderHostEvent::ToolCallUpdate(
            ProviderHostEventToolCallUpdate {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                tool_call_id: id.clone(),
                content: output.clone(),
            },
        )),
        TurnFrame::Status { message } => Some(ProviderHostEvent::Status(ProviderHostEventStatus {
            session_id: Some(session_id.to_owned()),
            level: ProviderHostEventStatusLevel::Info,
            message: message.clone(),
        })),
        TurnFrame::Plan { text } => {
            Some(ProviderHostEvent::PlanUpdate(ProviderHostEventPlanUpdate {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                content: text.clone(),
            }))
        }
        TurnFrame::Usage { usage } => {
            emit_usage_telemetry(session_id, op_id, "frame", usage.to_usage());
            None
        }
        _ => None,
    }
}

/// Record a sanitized numeric-only usage snapshot on `nexus_core::host::usage`.
fn emit_usage_telemetry(session_id: &str, op_id: &str, phase: &'static str, usage: Usage) {
    tracing::info!(
        target: "nexus_core::host::usage",
        session_id = session_id,
        op_id = op_id,
        phase = phase,
        input_tokens = usage.input_tokens,
        output_tokens = usage.output_tokens,
        cache_read_tokens = usage.cache_read_tokens,
        cache_write_tokens = usage.cache_write_tokens,
        reasoning_tokens = usage.reasoning_tokens,
        context_window_used = usage.context_window_used,
        context_window_size = usage.context_window_size,
        "turn usage snapshot"
    );
}

/// Map one completed turn outcome to exactly one terminal wire event.
///
/// `TurnOutcome::usage`, when present, is emitted as internal sanitized numeric
/// telemetry on `nexus_core::host::usage` because the retained wire event has
/// no usage field. An unrecognized future stop reason maps to `OpFailed` rather
/// than fabricating a successful `OpFinished`.
pub(crate) fn outcome_to_wire(
    session_id: &str,
    op_id: &str,
    outcome: TurnOutcome,
) -> ProviderHostEvent {
    if let Some(usage) = outcome.usage {
        emit_usage_telemetry(session_id, op_id, "outcome", usage);
    }
    let reason = match outcome.stop {
        StopReason::EndTurn => ProviderHostEventFinishReason::EndTurn,
        StopReason::MaxTurns => ProviderHostEventFinishReason::MaxTurnRequests,
        StopReason::Cancelled => ProviderHostEventFinishReason::Cancelled,
        _ => {
            return ProviderHostEvent::OpFailed(ProviderHostEventOpFailed {
                session_id: session_id.to_owned(),
                op_id: op_id.to_owned(),
                error_category: "provider_error".to_owned(),
                error_message: "agents-hub returned an unrecognized stop reason".to_owned(),
            });
        }
    };
    ProviderHostEvent::OpFinished(ProviderHostEventOpFinished {
        session_id: session_id.to_owned(),
        op_id: op_id.to_owned(),
        reason,
    })
}

/// Map a refused turn to exactly one `OpFailed` terminal wire event.
///
/// Structured closed-set diagnostics are logged on `nexus_core::host::wire`.
/// The refusal code maps onto the retained closed `error_category` token set
/// (`timeout`, `stream_closed`, `io_error`, `protocol_error`,
/// `cleanup_unconfirmed`, `provider_error`), and the message is capped to the
/// retained 512-byte wire bound.
pub(crate) fn refusal_to_wire(
    session_id: &str,
    op_id: &str,
    refused: &Refused,
) -> ProviderHostEvent {
    let error_category = refusal_category(refused.code);
    tracing::warn!(
        target: "nexus_core::host::wire",
        session_id = session_id,
        op_id = op_id,
        refusal_code = refused.code.as_str(),
        recovery_class = refused.code.recovery_class().as_str(),
        failure_stage = refused.stage().as_ref().map(FailureStage::as_str),
        exit_code = refused.exit_code(),
        protocol_code = refused.protocol_code(),
        prompt_dispatched = refused.prompt_dispatched,
        error_category = error_category,
        "turn refused"
    );
    ProviderHostEvent::OpFailed(ProviderHostEventOpFailed {
        session_id: session_id.to_owned(),
        op_id: op_id.to_owned(),
        error_category: error_category.to_owned(),
        error_message: bounded_error_message(&refused.message),
    })
}

const fn refusal_category(code: Refusal) -> &'static str {
    match code {
        Refusal::Timeout => "timeout",
        Refusal::Cancelled => "stream_closed",
        Refusal::NotInstalled
        | Refusal::UntrustedFile
        | Refusal::UnknownRuntime
        | Refusal::SpawnFailed
        | Refusal::HandleClosed => "io_error",
        Refusal::ProtocolError => "protocol_error",
        Refusal::DescendantsAlive | Refusal::ReclaimUnverified => "cleanup_unconfirmed",
        _ => "provider_error",
    }
}

fn bounded_error_message(message: &str) -> String {
    if message.len() <= MAX_ERROR_MESSAGE_BYTES {
        return message.to_owned();
    }
    let mut end = MAX_ERROR_MESSAGE_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

/// One turn's wire-emission state, enforcing the retained terminal invariants.
///
/// `op_started` opens the operation; `frame` maps non-terminal frames only
/// before the terminal; `finish` emits exactly one terminal event.
pub(crate) struct WireTurn {
    session_id: String,
    op_id: String,
    terminal: bool,
}

impl WireTurn {
    pub(crate) fn new(session_id: impl Into<String>, op_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            op_id: op_id.into(),
            terminal: false,
        }
    }

    /// The opening event for the operation.
    pub(crate) fn op_started(&self) -> ProviderHostEvent {
        ProviderHostEvent::OpStarted(
            nexus_contracts::generated::core::provider_host_event::ProviderHostEventOpStarted {
                session_id: self.session_id.clone(),
                op_id: self.op_id.clone(),
            },
        )
    }

    /// Map one frame, rejecting any frame after the terminal was emitted.
    pub(crate) fn frame(
        &self,
        frame: &TurnFrame,
    ) -> Result<Option<ProviderHostEvent>, WireMapError> {
        if self.terminal {
            return Err(WireMapError::AfterTerminal);
        }
        Ok(frame_to_wire(&self.session_id, &self.op_id, frame))
    }

    /// Emit the one terminal event for this turn.
    pub(crate) fn finish(
        &mut self,
        result: Result<TurnOutcome, Refused>,
    ) -> Result<ProviderHostEvent, WireMapError> {
        if self.terminal {
            return Err(WireMapError::DuplicateTerminal);
        }
        let event = match result {
            Ok(outcome) => outcome_to_wire(&self.session_id, &self.op_id, outcome),
            // agents-hub 0.6.2 maps the ACP `max_tokens` and `refusal` stop
            // reasons to `Refused(Unsupported)` after the prompt is dispatched
            // (`acp/shared/mod.rs` `map_stop`). The retained contract classifies
            // those stop reasons as `incomplete`, never `failed`; without a
            // distinguishing signal the lossy mapping reports the `max_tokens`
            // incomplete row rather than fabricating success.
            Err(refused) if refused.code == Refusal::Unsupported && refused.prompt_dispatched => {
                ProviderHostEvent::OpFinished(ProviderHostEventOpFinished {
                    session_id: self.session_id.clone(),
                    op_id: self.op_id.clone(),
                    reason: ProviderHostEventFinishReason::MaxTokens,
                })
            }
            Err(refused) => refusal_to_wire(&self.session_id, &self.op_id, &refused),
        };
        self.terminal = true;
        Ok(event)
    }

    /// Whether the turn's terminal event has been emitted.
    #[cfg(test)]
    pub(crate) const fn terminal_emitted(&self) -> bool {
        self.terminal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "session-1";
    const OP: &str = "op-1";

    fn outcome(stop: StopReason) -> TurnOutcome {
        TurnOutcome { stop, usage: None }
    }

    fn is_terminal(event: &ProviderHostEvent) -> bool {
        matches!(
            event,
            ProviderHostEvent::OpFinished(_)
                | ProviderHostEvent::OpFailed(_)
                | ProviderHostEvent::SessionStopped(_)
        )
    }

    #[test]
    fn frame_mapping_covers_text_thought_tool_call_and_plan() {
        match frame_to_wire(SESSION, OP, &TurnFrame::Text { delta: "hi".into() }) {
            Some(ProviderHostEvent::MessageDelta(event)) => {
                assert_eq!(event.session_id, SESSION);
                assert_eq!(event.op_id, OP);
                assert_eq!(event.text, "hi");
            }
            other => panic!("expected MessageDelta, got {other:?}"),
        }

        match frame_to_wire(
            SESSION,
            OP,
            &TurnFrame::Thought {
                delta: "think".into(),
            },
        ) {
            Some(ProviderHostEvent::ThoughtDelta(event)) => {
                assert_eq!(event.session_id, SESSION);
                assert_eq!(event.op_id, OP);
                assert_eq!(event.text, "think");
            }
            other => panic!("expected ThoughtDelta, got {other:?}"),
        }

        match frame_to_wire(
            SESSION,
            OP,
            &TurnFrame::ToolCall {
                id: "call-1".into(),
                name: "read".into(),
                input: serde_json::json!({"path": "a"}),
            },
        ) {
            Some(ProviderHostEvent::ToolCall(event)) => {
                assert_eq!(event.session_id, SESSION);
                assert_eq!(event.op_id, OP);
                assert_eq!(event.tool_call_id, "call-1");
                assert_eq!(event.tool_name, "read");
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }

        match frame_to_wire(
            SESSION,
            OP,
            &TurnFrame::Plan {
                text: "plan".into(),
            },
        ) {
            Some(ProviderHostEvent::PlanUpdate(event)) => {
                assert_eq!(event.session_id, SESSION);
                assert_eq!(event.op_id, OP);
                assert_eq!(event.content, "plan");
            }
            other => panic!("expected PlanUpdate, got {other:?}"),
        }
    }

    #[test]
    fn tool_update_and_status_map_with_documented_losses() {
        match frame_to_wire(
            SESSION,
            OP,
            &TurnFrame::ToolCallUpdate {
                id: "call-1".into(),
                output: "done".into(),
                status: Some(agents_hub::ToolCallStatus::Completed),
                is_error: Some(false),
                exit_code: Some(0),
                diff: Some("diff".into()),
            },
        ) {
            Some(ProviderHostEvent::ToolCallUpdate(event)) => {
                assert_eq!(event.tool_call_id, "call-1");
                assert_eq!(event.content, "done");
            }
            other => panic!("expected ToolCallUpdate, got {other:?}"),
        }

        match frame_to_wire(
            SESSION,
            OP,
            &TurnFrame::Status {
                message: "ok".into(),
            },
        ) {
            Some(ProviderHostEvent::Status(event)) => {
                assert_eq!(event.session_id.as_deref(), Some(SESSION));
                assert!(matches!(event.level, ProviderHostEventStatusLevel::Info));
                assert_eq!(event.message, "ok");
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[test]
    fn end_turn_outcome_maps_to_op_finished_end_turn() {
        match outcome_to_wire(SESSION, OP, outcome(StopReason::EndTurn)) {
            ProviderHostEvent::OpFinished(event) => {
                assert_eq!(event.session_id, SESSION);
                assert_eq!(event.op_id, OP);
                assert!(matches!(
                    event.reason,
                    ProviderHostEventFinishReason::EndTurn
                ));
            }
            other => panic!("expected OpFinished(EndTurn), got {other:?}"),
        }
    }

    #[test]
    fn cancelled_limit_and_refused_terminals_map_without_fabricating_success() {
        match outcome_to_wire(SESSION, OP, outcome(StopReason::Cancelled)) {
            ProviderHostEvent::OpFinished(event) => {
                assert!(matches!(
                    event.reason,
                    ProviderHostEventFinishReason::Cancelled
                ));
            }
            other => panic!("expected OpFinished(Cancelled), got {other:?}"),
        }

        match outcome_to_wire(SESSION, OP, outcome(StopReason::MaxTurns)) {
            ProviderHostEvent::OpFinished(event) => {
                assert!(matches!(
                    event.reason,
                    ProviderHostEventFinishReason::MaxTurnRequests
                ));
            }
            other => panic!("expected OpFinished(MaxTurnRequests), got {other:?}"),
        }

        let refused = Refused::new(Refusal::Unsupported, "not supported");
        match refusal_to_wire(SESSION, OP, &refused) {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_category, "provider_error");
                assert_eq!(event.error_message, "not supported");
            }
            other => panic!("expected OpFailed, got {other:?}"),
        }

        let timed_out = Refused::new(Refusal::Timeout, "deadline");
        match refusal_to_wire(SESSION, OP, &timed_out) {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_category, "timeout");
                assert_eq!(event.error_message, "deadline");
            }
            other => panic!("expected OpFailed(timeout), got {other:?}"),
        }
    }

    #[test]
    fn post_dispatch_unsupported_stop_maps_to_incomplete_max_tokens() {
        let mut turn = WireTurn::new(SESSION, OP);
        let refused = Refused::new(Refusal::Unsupported, "capability not supported")
            .with_prompt_dispatched(true);
        match turn.finish(Err(refused)).expect("terminal") {
            ProviderHostEvent::OpFinished(event) => {
                assert!(matches!(
                    event.reason,
                    ProviderHostEventFinishReason::MaxTokens
                ));
            }
            other => panic!("expected OpFinished(MaxTokens), got {other:?}"),
        }

        let mut pre_dispatch = WireTurn::new(SESSION, OP);
        let refused = Refused::new(Refusal::Unsupported, "unsupported content");
        match pre_dispatch.finish(Err(refused)).expect("terminal") {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_category, "provider_error");
            }
            other => panic!("expected OpFailed(provider_error), got {other:?}"),
        }
    }

    #[test]
    fn error_message_is_bounded_to_wire_limit() {
        let long = "x".repeat(MAX_ERROR_MESSAGE_BYTES + 100);
        let refused = Refused::new(Refusal::Internal, long);
        match refusal_to_wire(SESSION, OP, &refused) {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_message.len(), MAX_ERROR_MESSAGE_BYTES);
            }
            other => panic!("expected OpFailed, got {other:?}"),
        }
    }

    #[test]
    fn protocol_and_reclaim_refusals_map_to_closed_categories() {
        let protocol = Refused::new(Refusal::ProtocolError, "bad frame");
        match refusal_to_wire(SESSION, OP, &protocol) {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_category, "protocol_error");
                assert_eq!(event.error_message, "bad frame");
            }
            other => panic!("expected OpFailed, got {other:?}"),
        }

        for refusal in [Refusal::DescendantsAlive, Refusal::ReclaimUnverified] {
            let refused = Refused::new(refusal, "cleanup");
            match refusal_to_wire(SESSION, OP, &refused) {
                ProviderHostEvent::OpFailed(event) => {
                    assert_eq!(event.error_category, "cleanup_unconfirmed");
                }
                other => panic!("expected OpFailed, got {other:?}"),
            }
        }

        let closed = Refused::new(Refusal::HandleClosed, "closed");
        match refusal_to_wire(SESSION, OP, &closed) {
            ProviderHostEvent::OpFailed(event) => {
                assert_eq!(event.error_category, "io_error");
            }
            other => panic!("expected OpFailed, got {other:?}"),
        }
    }

    #[test]
    fn bounded_message_never_splits_a_multibyte_character() {
        let message = format!("{}é", "x".repeat(MAX_ERROR_MESSAGE_BYTES - 1));
        let bounded = bounded_error_message(&message);
        assert!(bounded.len() <= MAX_ERROR_MESSAGE_BYTES);
        assert!(bounded.is_char_boundary(bounded.len()));
        assert_eq!(bounded, "x".repeat(MAX_ERROR_MESSAGE_BYTES - 1));
    }

    #[test]
    fn wire_turn_has_exactly_one_terminal_and_no_post_terminal_events() {
        let mut turn = WireTurn::new(SESSION, OP);
        let mut events = vec![turn.op_started()];
        events.extend(
            turn.frame(&TurnFrame::Text { delta: "hi".into() })
                .expect("frame before terminal"),
        );
        events.push(
            turn.finish(Ok(outcome(StopReason::EndTurn)))
                .expect("first terminal"),
        );

        assert_eq!(
            events.iter().filter(|event| is_terminal(event)).count(),
            1,
            "exactly one terminal event"
        );
        assert!(
            is_terminal(events.last().expect("events")),
            "terminal must be last"
        );
        assert!(turn.terminal_emitted());

        assert!(matches!(
            turn.frame(&TurnFrame::Text {
                delta: "late".into()
            }),
            Err(WireMapError::AfterTerminal)
        ));
        assert!(matches!(
            turn.finish(Ok(outcome(StopReason::EndTurn))),
            Err(WireMapError::DuplicateTerminal)
        ));
    }

    #[derive(Clone, Default)]
    struct RecordedEvent {
        target: String,
        fields: Vec<(String, String)>,
    }

    struct CaptureVisitor(Vec<(String, String)>);

    impl tracing::field::Visit for CaptureVisitor {
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }

        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push((field.name().to_owned(), value.to_owned()));
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    #[derive(Clone, Default)]
    struct CaptureSubscriber {
        events: std::sync::Arc<std::sync::Mutex<Vec<RecordedEvent>>>,
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = CaptureVisitor(Vec::new());
            event.record(&mut visitor);
            self.events
                .lock()
                .expect("capture lock")
                .push(RecordedEvent {
                    target: event.metadata().target().to_owned(),
                    fields: visitor.0,
                });
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn field_value<'a>(event: &'a RecordedEvent, name: &str) -> Option<&'a str> {
        event
            .fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn usage_frame_and_outcome_emit_numeric_telemetry_without_wire_events() {
        let subscriber = CaptureSubscriber::default();
        let usage = Usage {
            input_tokens: 120,
            output_tokens: 45,
            cache_read_tokens: Some(30),
            cache_write_tokens: Some(10),
            reasoning_tokens: Some(12),
            cost_usd: Some(0.42),
            context_window_used: Some(1_024),
            context_window_size: Some(200_000),
        };
        let dispatch = tracing::Dispatch::new(subscriber.clone());
        let mut turn = WireTurn::new(SESSION, OP);
        tracing::dispatcher::with_default(&dispatch, || {
            let mapped = turn
                .frame(&TurnFrame::Usage {
                    usage: usage.into(),
                })
                .expect("usage frame before terminal");
            assert!(mapped.is_none(), "TurnFrame::Usage emits no wire event");

            let terminal = turn
                .finish(Ok(TurnOutcome {
                    stop: StopReason::EndTurn,
                    usage: Some(usage),
                }))
                .expect("outcome terminal");
            assert!(matches!(
                terminal,
                ProviderHostEvent::OpFinished(ref event)
                    if matches!(event.reason, ProviderHostEventFinishReason::EndTurn)
            ));
        });

        let events = subscriber.events.lock().expect("capture lock").clone();
        let usage_events: Vec<&RecordedEvent> = events
            .iter()
            .filter(|event| event.target == "nexus_core::host::usage")
            .collect();
        assert_eq!(usage_events.len(), 2, "frame and outcome usage events");
        for (expected_phase, event) in [("frame", usage_events[0]), ("outcome", usage_events[1])] {
            assert_eq!(field_value(event, "phase"), Some(expected_phase));
            assert_eq!(field_value(event, "input_tokens"), Some("120"));
            assert_eq!(field_value(event, "output_tokens"), Some("45"));
            assert_eq!(field_value(event, "cache_read_tokens"), Some("30"));
            assert_eq!(field_value(event, "cache_write_tokens"), Some("10"));
            assert_eq!(field_value(event, "reasoning_tokens"), Some("12"));
            assert_eq!(field_value(event, "context_window_used"), Some("1024"));
            assert_eq!(field_value(event, "context_window_size"), Some("200000"));
        }
    }

    #[test]
    fn refusal_to_wire_logs_sanitized_fields_without_raw_message() {
        let sentinel = "SECRET_PROMPT_SENTINEL_WIRE_991";
        let subscriber = CaptureSubscriber::default();
        let refused = Refused::new(Refusal::ProtocolError, sentinel)
            .with_diagnostic(
                agents_hub::DiagnosticContext::new(FailureStage::Stream).with_protocol_code(-32602),
            )
            .with_exit_code(42)
            .with_prompt_dispatched(true);
        let dispatch = tracing::Dispatch::new(subscriber.clone());
        let event =
            tracing::dispatcher::with_default(&dispatch, || refusal_to_wire(SESSION, OP, &refused));
        assert!(matches!(
            event,
            ProviderHostEvent::OpFailed(ref failed) if failed.error_category == "protocol_error"
        ));

        let events = subscriber.events.lock().expect("capture lock").clone();
        let logged = events
            .iter()
            .find(|entry| entry.target == "nexus_core::host::wire")
            .expect("wire refusal log");
        assert_eq!(field_value(logged, "refusal_code"), Some("PROTOCOL_ERROR"));
        assert_eq!(field_value(logged, "recovery_class"), Some("retry"));
        assert_eq!(field_value(logged, "failure_stage"), Some("stream"));
        assert_eq!(field_value(logged, "exit_code"), Some("42"));
        assert_eq!(field_value(logged, "protocol_code"), Some("-32602"));
        assert_eq!(field_value(logged, "prompt_dispatched"), Some("true"));
        assert_eq!(
            field_value(logged, "error_category"),
            Some("protocol_error")
        );
        assert!(
            logged
                .fields
                .iter()
                .all(|(_, value)| !value.contains(sentinel)),
            "sanitized wire tracing must never echo refused.message"
        );
    }
}

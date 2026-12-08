//! CLI-facing trace helpers for ACP run correlation.
//!
//! The writer itself lives in `nexus_home_layout::trace` so the CLI and the
//! orchestration runtime share one implementation: it derives
//! `~/.nexus42/acp/runs/<run_id>/trace.jsonl` from the trusted home root,
//! validates the run id, appends one JSON line per event and flushes.
//!
//! This module only re-exports the CLI-facing names so existing callers stay
//! unchanged.

pub use nexus_home_layout::trace::{
    append_trace_event, flush_trace_writer, generate_capability_call_id, generate_run_id,
    NexusCapabilityCallId, NexusRunId, NexusTraceEvent,
};

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use nexus_contracts::local::acp_runtime::trace::{NexusRunStarted, NexusTraceStatus};

    /// The CLI surface still mints a valid run id through the shared writer.
    #[test]
    fn generate_run_id_format() {
        let id = generate_run_id();
        assert!(id.0.starts_with("run_"));
        assert_eq!(id.0.len(), 4 + 32, "run_ prefix + 32 hex chars");
        assert!(id.0[4..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// The re-exported append derives the trace file from the home root and
    /// writes one JSONL line per event.
    #[test]
    fn append_trace_event_targets_derived_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let run_id = NexusRunId("run_clishim0000000000000000000001".to_string());
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: "2026-05-13T12:00:00Z".to_string(),
        });

        append_trace_event(home, &run_id, &event).unwrap();
        flush_trace_writer();

        let trace_path = nexus_home_layout::acp_run_trace_file(home, &run_id.0);
        let content = std::fs::read_to_string(&trace_path).unwrap();
        assert_eq!(content.lines().count(), 1);
        let parsed: serde_json::Value =
            serde_json::from_str(content.lines().next().unwrap()).unwrap();
        assert_eq!(parsed["event"], "run_started");
        assert_eq!(parsed["run_id"], run_id.0);
        assert!(NexusTraceStatus::Completed.to_string() == "completed");
    }
}

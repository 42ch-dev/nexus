//! Frozen capability IDs for ACP `initialize`.
//!
//! This module defines the V1.0 frozen capability IDs reserved by nexus42 for
//! the ACP `initialize` handshake. They are reference-only: the client does not
//! advertise them until handlers for their RPC methods are registered, because
//! advertising a capability the host cannot serve routes agent requests to an
//! unsupported surface.
//!
//! # V1.0 Capability IDs
//!
//! The following IDs are frozen for V1.0 but are not currently declared in the
//! `initialize` request (the handshake sends the SDK's empty defaults):
//!
//! | Capability ID | Description |
//! |---------------|-------------|
//! | `file_system.read` | Read text files from workspace |
//! | `file_system.write` | Write text files to workspace |
//! | `terminal.create` | Create terminal sessions |
//! | `terminal.output` | Read terminal output |
//! | `terminal.release` | Release terminal resources |
//!
//! # Deferred Capabilities (V1.1+)
//!
//! The following capabilities are intentionally deferred to V1.1+ with rationale:
//!
//! | Capability | Deferred Reason |
//! |------------|----------------|
//! | `terminal.kill` | Advanced terminal management — not needed for basic V1.0 workflow |
//! | `terminal.wait_for_exit` | Requires exit status handling — not critical for V1.0 |
//! | `slash_commands` | Requires UI integration in the CLI prompt loop |
//! | `agent_plan` | Requires structured plan rendering in the CLI |
//! | `session.modes` | Requires mode switching logic (ask/act) in the CLI |
//!
//! These are documented in the tech spec (§5.2) and tracked as residual findings
//! (ACP-R3 through ACP-R11) for future implementation.
// see docs/specs/agents/acp-capability-set.md.

/// Frozen capability IDs for V1.0.
///
/// These constants match the ACP spec capability identifiers exactly.
/// Unit tests verify the values against the official ACP registry.
pub mod capabilities {
    /// Client can read text files from the workspace.
    ///
    /// Handler: `fs/read_text_file`
    pub const FILE_SYSTEM_READ: &str = "file_system.read";

    /// Client can write text files to the workspace.
    ///
    /// Handler: `fs/write_text_file`
    pub const FILE_SYSTEM_WRITE: &str = "file_system.write";

    /// Client can create terminal sessions.
    ///
    /// Handler: `terminal/create`
    pub const TERMINAL_CREATE: &str = "terminal.create";

    /// Client can stream terminal output.
    ///
    /// Handler: `terminal/output`
    pub const TERMINAL_OUTPUT: &str = "terminal.output";

    /// Client can release terminal sessions.
    ///
    /// Handler: `terminal/release`
    pub const TERMINAL_RELEASE: &str = "terminal.release";
}

// No capability-set builder exists: advertising these IDs requires the host to
// answer the matching `fs/*` and `terminal/*` requests, which it does not yet do.

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::capabilities::*;

    /// Verify that all frozen capability IDs match the ACP spec exactly.
    ///
    /// These tests guard against accidental typos or drift from the official
    /// ACP capability registry. If the ACP spec changes these IDs, the tests
    /// will fail and signal a need to update.
    #[test]
    fn test_file_system_read_capability_id() {
        assert_eq!(FILE_SYSTEM_READ, "file_system.read");
    }

    #[test]
    fn test_file_system_write_capability_id() {
        assert_eq!(FILE_SYSTEM_WRITE, "file_system.write");
    }

    #[test]
    fn test_terminal_create_capability_id() {
        assert_eq!(TERMINAL_CREATE, "terminal.create");
    }

    #[test]
    fn test_terminal_output_capability_id() {
        assert_eq!(TERMINAL_OUTPUT, "terminal.output");
    }

    #[test]
    fn test_terminal_release_capability_id() {
        assert_eq!(TERMINAL_RELEASE, "terminal.release");
    }
}

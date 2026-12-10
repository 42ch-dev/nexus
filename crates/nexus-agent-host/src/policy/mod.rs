//! Policy and admission gates. See docs/specs/agents/agent-host.md.
//!
//! ACP permission requests are answered statelessly per request from tool risk
//! and the operation's `PromptPermissionScope`; no persistent rule store exists.
//! Native CLI providers use the same host-level risk classification.

pub mod admission;
pub mod permission;

pub use admission::AdmissionPolicy;
pub use permission::{HostPermissionResolver, PermissionOutcome};

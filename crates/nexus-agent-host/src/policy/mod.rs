//! Policy and admission gates. See docs/specs/agents/agent-host.md.
//!
//! The ACP provider unconditionally denies `session/request_permission`; no host
//! config or `PromptPermissionScope` enables ACP approval. Host-level risk
//! classification and `PromptPermissionScope` constrain native CLI execution only.

pub mod admission;
pub mod permission;

pub use admission::AdmissionPolicy;
pub use permission::{HostPermissionResolver, PermissionOutcome};

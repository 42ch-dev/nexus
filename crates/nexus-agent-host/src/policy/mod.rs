//! Policy and admission gates. See docs/specs/agents/agent-host.md.
//!
//! The ACP provider unconditionally denies `session/request_permission` and
//! ignores `PromptPermissionScope`; native CLI providers apply that scope. No
//! host risk config or session grant authorizes an ACP request.

pub mod admission;

pub use admission::AdmissionPolicy;

//! Policy and admission gates. See docs/specs/agents/agent-host.md.
//!
//! The ACP provider unconditionally denies `session/request_permission` and
//! ignores `PromptPermissionScope`. No native CLI provider intersects it with
//! Host configuration: `claude`/`codex` reject every explicit scope with
//! `capability_unsupported`, `dsh` accepts only the all-false deny-all scope,
//! `None` runs the provider default, and no host risk config or session grant
//! authorizes an ACP request.

pub mod admission;

pub use admission::AdmissionPolicy;

//! Cloud-line domain modules (runtime mode, guard).
//!
//! These modules belong to the cloud line (CLI) per architecture spec §8:
//! `runtime_mode` and platform health probing belong to the
//! cloud line (CLI / cloud-stage builds), not the shared runtime request
//! path (spec §8's "daemon hot path" wording predates the v1.193 P2 daemon
//! retirement; the CLI/Connect boundary itself is unchanged).

pub mod errors;
pub mod runtime_guard;
pub mod runtime_mode;
pub use errors::DomainError;
pub use runtime_guard::{check_operation, classify_operation, require_platform};
pub use runtime_mode::DomainRuntimeMode;

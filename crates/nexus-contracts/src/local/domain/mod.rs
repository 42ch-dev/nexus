//! Domain local types.
//!
//! Domain aggregates and value objects that are local-only — not carried
//! in sync bundles or platform HTTP payloads.

pub mod local_identity;
pub mod manuscript_state;
pub mod outbox_entry;
pub mod runtime_mode;

pub use local_identity::*;
pub use manuscript_state::*;
pub use outbox_entry::*;
pub use runtime_mode::*;

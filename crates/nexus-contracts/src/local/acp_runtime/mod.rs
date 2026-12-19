//! ACP runtime local types.
//!
//! These types describe CLI ↔ daemon / CLI ↔ CDN interactions that
//! `nexus-platform` never observes.

pub mod registry_manifest;
pub mod trace;

pub use registry_manifest::*;
pub use trace::*;

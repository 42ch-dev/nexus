//! Command modules for nexus42 CLI
//!
//! Deny `.unwrap()` in production command code to encourage proper error
//! propagation. Individual modules may opt out with `#[allow(clippy::unwrap_used)]`
//! on specific items where justified.
//!
//! v1.193 P2-T13 cohort gates: the authoring/operator modules belong to
//! `cli`; `connect` belongs to `connect-host` (it never implies `cli`).

// Each sub-module inherits this deny via the module-level attribute below.
// Field-level validation failures shared by the authoring groups.
// `capability` validates a user descriptor and `compute` a module manifest;
// both surface a serde field error as `{field, message}` in their `--json`
// verdict, so the extraction lives here once.

/// A field-level validation error.
#[cfg(feature = "cli")]
pub(crate) struct FieldError {
    pub(crate) field: String,
    pub(crate) message: String,
}

/// Derive the field name from a validation message: the backticked serde
/// field (e.g. `missing field module_id`) or the leading token. `fallback`
/// names the field when the message carries neither.
#[cfg(feature = "cli")]
pub(crate) fn field_error(message: String, fallback: &'static str) -> FieldError {
    let field = message
        .find('`')
        .and_then(|start| {
            message[start + 1..]
                .find('`')
                .map(|end| message[start + 1..start + 1 + end].to_string())
        })
        .filter(|f| !f.is_empty())
        .or_else(|| {
            message
                .split_whitespace()
                .next()
                .map(|tok| tok.trim_end_matches(':').to_string())
        })
        .unwrap_or_else(|| fallback.to_string());
    FieldError { field, message }
}

#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod creator;

#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod acp;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod acp_trace;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod capability;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod compute;
#[cfg(feature = "connect-host")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod connect;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod desktop;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod local_creator_bootstrap;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod ops;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod platform;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod preset;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod sync;
#[cfg(feature = "cli")]
#[deny(clippy::unwrap_used)]
#[cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::unwrap_in_result, clippy::expect_used)
)]
pub mod system;

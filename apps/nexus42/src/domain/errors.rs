//! Nexus Domain Errors
//!
//! Domain-level error types for the CLI's retained validation and runtime
//! guards.

use thiserror::Error;

/// Domain error type covering the aggregate validation and state-transition
/// errors the CLI actually constructs.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomainError {
    #[error("validation error: {0}")]
    ValidationError(String),

    /// Invalid ID format.
    #[error("invalid ID format: {0}")]
    InvalidIdFormat(String),

    /// Operation requires platform connectivity but the current mode prohibits it.
    #[error("operation '{operation}' is not available in {mode} mode")]
    PlatformOperationProhibited { mode: String, operation: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_display_validation_error() {
        let err = DomainError::ValidationError("empty title".to_string());
        let msg = err.to_string();
        assert!(msg.contains("validation error"), "msg: {msg}");
        assert!(msg.contains("empty title"), "msg: {msg}");
    }

    #[test]
    fn test_display_invalid_id_format() {
        let err = DomainError::InvalidIdFormat("missing prefix".to_string());
        let msg = err.to_string();
        assert!(msg.contains("invalid ID format"), "msg: {msg}");
    }

    #[test]
    fn test_display_platform_operation_prohibited() {
        let err = DomainError::PlatformOperationProhibited {
            mode: "local_only".to_string(),
            operation: "sync".to_string(),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("not available in local_only mode"),
            "msg: {msg}"
        );
    }
}

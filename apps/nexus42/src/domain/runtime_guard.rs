//! Runtime mode guard functions.
//!
//! Provides fail-fast checks for operations that require platform connectivity.
//! Under `local_only`, any platform-dependent operation returns an error immediately.
//!
//! Usage:
//! ```ignore
//! runtime_guard::require_platform(mode, "sync")?;
//! ```

use super::{DomainError, DomainRuntimeMode};

/// Check that the current mode allows a platform-dependent operation.
/// Returns `Err(PlatformOperationProhibited)` if the mode is `local_only`.
///
/// # Arguments
/// * `mode` - Current runtime mode
/// * `operation` - Human-readable operation name (used in error message)
///
/// # Errors
///
/// Returns `Err(DomainError::PlatformOperationProhibited)` if the mode is
/// `local_only`.
pub fn require_platform(mode: &DomainRuntimeMode, operation: &str) -> Result<(), DomainError> {
    if mode.is_local_only() {
        return Err(DomainError::PlatformOperationProhibited {
            mode: mode.to_string(),
            operation: operation.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_blocks_sync() {
        let mode = DomainRuntimeMode::parse("local_only").unwrap();
        assert!(require_platform(&mode, "sync").is_err());
    }

    #[test]
    fn local_first_allows_sync() {
        let mode = DomainRuntimeMode::parse("local_first").unwrap();
        assert!(require_platform(&mode, "sync").is_ok());
    }

    #[test]
    fn cloud_enhanced_allows_sync() {
        let mode = DomainRuntimeMode::parse("cloud_enhanced").unwrap();
        assert!(require_platform(&mode, "sync").is_ok());
    }
}

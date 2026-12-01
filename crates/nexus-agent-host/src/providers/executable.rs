//! Executable resolution shared by the native CLI adapters and recipe admission.

use std::path::{Path, PathBuf};

/// Canonicalize an absolute (or PATH-resolved) executable, validating that it
/// is an executable file.
///
/// Only the initialize handshake proves readiness; this gate keeps bad
/// overrides from ever reaching spawn. Both the native CLI adapters and the
/// recipe admission path must answer this the same way — a divergence here
/// would let one entry point spawn a binary the other refuses.
pub fn canonicalize_executable(path: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    if !canonical.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if canonical.metadata().ok()?.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(canonical)
}

//! Connect Host identity key persistence (`~/.nexus42/connect/identity.key`).
//!
//! N-C0 product contract (draft §2.1): an Ed25519 libp2p identity keypair,
//! created once with owner-only permissions, reused across restarts so the
//! derived `PeerId` (the network identity and hello signer) is stable for
//! the installation.

use crate::errors::{CliError, Result};
use libp2p::identity::Keypair;
use std::path::Path;

/// Which Connect trust role a key file serves; it selects the label used in
/// the retained error strings, nothing else.
#[derive(Clone, Copy)]
pub(crate) enum KeyRole {
    Identity,
    Issuer,
}

impl KeyRole {
    const fn label(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Issuer => "issuer",
        }
    }
}

/// Load the persisted Connect identity key, or generate + persist a fresh
/// Ed25519 keypair on first use (create-once, 0600 on Unix).
///
/// The file stores the libp2p protobuf key encoding (`Keypair::to_bytes`),
/// the canonical libp2p key serialization. spoke-connect exposes no
/// identity-persistence helper, so this module owns the file format.
///
/// # Parameters
/// `home` is the **raw user home** (`$HOME`); this fn joins `.nexus42`
/// internally via `connect_identity_key_path`, so callers MUST NOT pre-join
/// `~/.nexus42`.
///
/// # Errors
/// Returns [`CliError::Io`] on filesystem failure, or [`CliError::Config`]
/// when an existing key file is corrupt or unreadable.
pub fn load_or_create_identity(home: &Path) -> Result<Keypair> {
    let path = nexus_home_layout::connect_identity_key_path(home);
    load_or_create_keypair(&path, KeyRole::Identity)
}

/// Load-or-create an Ed25519 keypair file shared by the Connect trust roles
/// (create-once, 0600 on Unix). `role` only selects the error-string label.
///
/// # Errors
/// [`CliError::Io`] on filesystem failure, [`CliError::Config`] when an
/// existing key file is corrupt or (for [`KeyRole::Issuer`]) missing.
pub(crate) fn load_or_create_keypair(path: &Path, role: KeyRole) -> Result<Keypair> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let keypair = Keypair::generate_ed25519();
    let encoded = keypair
        .to_protobuf_encoding()
        .map_err(|e| CliError::Config(format!("{} key serialization failed: {e}", role.label())))?;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            if let Err(e) = file.write_all(&encoded) {
                let _ = std::fs::remove_file(path);
                return Err(CliError::Io(e));
            }
            Ok(keypair)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_keypair_at(path, role),
        Err(e) => Err(CliError::Io(e)),
    }
}

/// Read and decode an existing keypair file, hardening its mode on Unix.
///
/// A missing issuer key is a fail-closed boot error with the CLI hint (the
/// CLI is the issuer-key creation path); a missing identity key is a plain
/// [`CliError::Io`].
///
/// # Errors
/// [`CliError::Config`] when the file is missing (issuer) or not a valid
/// keypair, or [`CliError::Io`] on filesystem failure.
pub(crate) fn read_keypair_at(path: &Path, role: KeyRole) -> Result<Keypair> {
    let bytes = std::fs::read(path).map_err(|e| match (role, e.kind()) {
        (KeyRole::Issuer, std::io::ErrorKind::NotFound) => CliError::Config(format!(
            "issuer key not found at {}: run `nexus42 connect token issue` once \
                 to create it (the CLI is the issuer-key creation path)",
            path.display()
        )),
        _ => CliError::Io(e),
    })?;
    #[cfg(unix)]
    harden_key_permissions(path)?;
    Keypair::from_protobuf_encoding(&bytes).map_err(|e| {
        CliError::Config(format!(
            "invalid Connect {} key at {}: {e}",
            role.label(),
            path.display()
        ))
    })
}

/// Ensure a key file is owner-only (0600) on the reload path.
///
/// Files created before the atomic `mode(0o600)` fix (open-then-chmod) may
/// still sit at a permissive mode if a previous process crashed between the
/// two calls. Hardening is preferred over erroring: it self-heals existing
/// installations instead of refusing to start over a permissions issue.
#[cfg(unix)]
fn harden_key_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = std::fs::metadata(path)?.permissions().mode();
    if (mode & 0o777) > 0o600 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_created_once_and_reloaded_stable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path();

        let created = load_or_create_identity(home).expect("create");
        let created_peer = created.public().to_peer_id();

        let reloaded = load_or_create_identity(home).expect("reload");
        assert_eq!(
            reloaded.public().to_peer_id(),
            created_peer,
            "identity must persist across calls"
        );

        let path = nexus_home_layout::connect_identity_key_path(home);
        let bytes = std::fs::read(&path).expect("identity file exists");
        let from_file = Keypair::from_protobuf_encoding(&bytes).expect("protobuf key parses");
        assert_eq!(from_file.public().to_peer_id(), created_peer);
    }

    #[cfg(unix)]
    #[test]
    fn identity_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path();
        let _ = load_or_create_identity(home).expect("create");
        let path = nexus_home_layout::connect_identity_key_path(home);
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "identity key must be owner-only (0600)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reload_hardens_permissive_key_mode() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path();
        let path = nexus_home_layout::connect_identity_key_path(home);

        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let keypair = Keypair::generate_ed25519();
        std::fs::write(&path, keypair.to_protobuf_encoding().expect("encode")).expect("write key");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");

        let reloaded = load_or_create_identity(home).expect("reload");
        assert_eq!(
            reloaded.public().to_peer_id(),
            keypair.public().to_peer_id(),
            "reload must still yield the persisted keypair"
        );
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "reload must harden a permissive key mode to 0600"
        );
    }

    #[test]
    fn corrupt_identity_file_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path();
        let path = nexus_home_layout::connect_identity_key_path(home);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, b"not-a-keypair").expect("write");

        let err = load_or_create_identity(home).expect_err("corrupt key must be rejected");
        assert!(
            matches!(err, CliError::Config(_)),
            "corrupt identity key is a configuration error: {err:?}"
        );
    }
}

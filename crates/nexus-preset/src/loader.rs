//! Preset loader + validation.
//!
//! Parses `preset.yaml` → `PresetManifest` → validates per §7.6 → produces
//! a graph-free `LoadedPreset` for authoring and execution consumers.
//!
//! Design: `orchestration-engine.md` §8.1.

#[cfg(test)]
use crate::capability_catalog::BuiltinCapabilityCatalog;
use crate::capability_catalog::CapabilityCatalog;
use crate::manifest::{
    ContextUpdateOp, ExitWhen, InitialAction, InnerGraph, NextTarget, PresetManifest,
};
use crate::source_identity::{PresetSourceIdentity, RootLocation};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use thiserror::Error;

///
/// Design: `orchestration-engine.md` §8.1.
#[derive(Debug, Clone)]
pub struct LoadedPreset {
    /// Preset identifier.
    pub id: String,
    /// Preset schema version.
    pub version: u32,
    /// Signal bindings declared in the manifest.
    pub signals: Vec<crate::manifest::SignalBinding>,
    /// blake3 hash of the source YAML (identity across restarts).
    pub source_hash: [u8; 32],
    /// Output bindings per inner graph: name → binding string.
    pub output_bindings: HashMap<String, String>,
    /// The parsed manifest (retained for re-wiring outer graph with engine).
    pub manifest: PresetManifest,
    /// Initial action for schedule creation (from `preset.initial_action`).
    pub initial_action: Option<crate::manifest::InitialAction>,
    /// Per-state context update hooks (keyed by state ID).
    pub context_update_hooks: HashMap<String, crate::manifest::ContextUpdateHook>,
    /// Role definitions for multi-agent presets (WS-E T6).
    /// Empty = single-agent mode (backward compatible).
    pub roles: Vec<crate::manifest::PresetRoleDefinition>,
    /// Content-addressed preset source identity (A2/A7).
    ///
    /// `Some` when the loader knows the source (embedded or directory
    /// bundle); `None` for raw-YAML loads (`load_preset_from_str`) where the
    /// caller must supply the identity before starting a v1 run.
    pub source_identity: Option<PresetSourceIdentity>,
}

pub const DEFAULT_MAX_YAML_SIZE: usize = 1024 * 1024;

/// Default maximum YAML nesting depth for user-supplied presets.
pub const DEFAULT_MAX_YAML_DEPTH: usize = 10;

/// Structured error listing every problem found during preset loading.
#[derive(Error, Debug)]
pub enum PresetLoadError {
    /// YAML parse error.
    #[error("YAML parse error: {0}")]
    YamlParse(#[from] serde_yaml::Error),
    /// One or more validation problems found.
    #[error("preset validation failed ({len} problem(s))")]
    Validation {
        /// Structured list of problems.
        problems: Vec<ValidationProblem>,
        /// Number of problems (display only).
        len: usize,
    },
    /// A preset hook used an invalid operation kind (e.g. replace).
    #[error("invalid preset hook operation: {0}")]
    InvalidPresetHookOp(String),
    /// No embedded preset with the given ID was found.
    #[error("preset not found: {preset_id}")]
    NotFound {
        /// The preset ID that was not found.
        preset_id: String,
    },
    /// YAML file exceeds the maximum allowed size.
    #[error(
        "preset YAML exceeds maximum size ({actual} bytes, limit is {limit} bytes). \
            Simplify the preset or split into smaller presets."
    )]
    YamlSizeExceeded {
        /// Actual size in bytes.
        actual: usize,
        /// Maximum allowed size in bytes.
        limit: usize,
    },
    /// YAML nesting depth exceeds the maximum allowed depth.
    #[error(
        "preset YAML nesting depth ({actual}) exceeds maximum ({limit}). \
            Flatten deeply nested structures in your preset."
    )]
    YamlDepthExceeded {
        /// Actual nesting depth.
        actual: usize,
        /// Maximum allowed depth.
        limit: usize,
    },
}

impl PresetLoadError {
    /// Borrow the list of validation problems (if this is a validation error).
    #[must_use]
    pub fn problems(&self) -> &[ValidationProblem] {
        match self {
            Self::Validation { problems, .. } => problems,
            _ => &[],
        }
    }
}

/// A single validation problem found during preset loading.
#[derive(Debug, Clone)]
pub struct ValidationProblem {
    /// Dot-path to the offending field (e.g. `"states[1].enter[0].name"`).
    pub path: String,
    /// Human-readable error description.
    pub error: String,
}

///
/// Validates all §7.6 rules. Does NOT validate template file paths against a
/// filesystem root (use [`load_preset`] for that).
///
/// `source_hash` is blake3 over the YAML string.
///
/// # Errors
/// Returns [`PresetLoadError`] if YAML parsing or validation fails.
pub fn load_preset_from_str(
    yaml: &str,
    caps: &dyn CapabilityCatalog,
) -> Result<LoadedPreset, PresetLoadError> {
    load_preset_from_str_with_limits(yaml, caps, DEFAULT_MAX_YAML_SIZE, DEFAULT_MAX_YAML_DEPTH)
}

/// Load a preset from a YAML string with explicit limits.
///
/// Like [`load_preset_from_str`] but allows overriding the default size and
/// depth limits. Embedded/bundled presets may call this with higher limits.
///
/// # Errors
/// Returns [`PresetLoadError`] if YAML parsing, limit checks, or validation fails.
pub fn load_preset_from_str_with_limits(
    yaml: &str,
    caps: &dyn CapabilityCatalog,
    max_size: usize,
    max_depth: usize,
) -> Result<LoadedPreset, PresetLoadError> {
    let yaml_value = parse_yaml_guarded(yaml, max_size, max_depth)?;
    warn_unknown_top_level_keys(&yaml_value);

    let manifest: PresetManifest =
        serde_yaml::from_value(yaml_value).map_err(PresetLoadError::from)?;

    load_preset_from_manifest(manifest, yaml, caps)
}

/// Enforce the size bound before any YAML parse, then parse once to a `Value`
/// and reject over-deep documents before any typed deserialization.
fn parse_yaml_guarded(
    yaml: &str,
    max_size: usize,
    max_depth: usize,
) -> Result<serde_yaml::Value, PresetLoadError> {
    if yaml.len() > max_size {
        return Err(PresetLoadError::YamlSizeExceeded {
            actual: yaml.len(),
            limit: max_size,
        });
    }

    let yaml_value: serde_yaml::Value = serde_yaml::from_str(yaml)?;
    let actual_depth = yaml_value_depth(&yaml_value);
    if actual_depth > max_depth {
        return Err(PresetLoadError::YamlDepthExceeded {
            actual: actual_depth,
            limit: max_depth,
        });
    }

    Ok(yaml_value)
}

/// Validate an already-deserialized manifest and build the graph-free preset.
fn load_preset_from_manifest(
    manifest: PresetManifest,
    yaml: &str,
    caps: &dyn CapabilityCatalog,
) -> Result<LoadedPreset, PresetLoadError> {
    let problems = validate_manifest(&manifest, caps);
    if !problems.is_empty() {
        return Err(PresetLoadError::Validation {
            len: problems.len(),
            problems,
        });
    }

    let sem = super::validation::validate_preset_semantic(&manifest, caps);
    if sem.errors().any(|d| {
        matches!(
            d.category,
            super::validation::DiagnosticCategory::Reachability
                | super::validation::DiagnosticCategory::TerminalConsistency
                | super::validation::DiagnosticCategory::IdMismatch
                | super::validation::DiagnosticCategory::Structural
                | super::validation::DiagnosticCategory::MissingAsset
                | super::validation::DiagnosticCategory::PathSafety
                | super::validation::DiagnosticCategory::MissingCapability
        )
    }) {
        let all_problems: Vec<ValidationProblem> = sem.to_problems();
        return Err(PresetLoadError::Validation {
            len: all_problems.len(),
            problems: all_problems,
        });
    }
    for d in sem.diagnostics.iter().filter(|d| {
        d.severity == super::validation::DiagnosticSeverity::Warning
            || d.category == super::validation::DiagnosticCategory::CapabilityArgDrift
            || d.category == super::validation::DiagnosticCategory::SchemaCheckSkipped
    }) {
        tracing::warn!(path = %d.path, message = %d.message, category = ?d.category, "preset validation warning");
    }

    let output_bindings = extract_output_bindings(&manifest);

    let hash = blake3::hash(yaml.as_bytes());
    let mut source_hash = [0u8; 32];
    source_hash.copy_from_slice(hash.as_bytes());

    Ok(LoadedPreset {
        id: manifest.preset.id.clone(),
        version: manifest.preset.version,
        signals: manifest.signals.clone(),
        source_hash,
        output_bindings,
        initial_action: manifest.preset.initial_action.clone(),
        context_update_hooks: manifest
            .states
            .iter()
            .filter_map(|s| {
                s.context_update
                    .as_ref()
                    .map(|hook| (s.id.clone(), hook.clone()))
            })
            .collect(),
        roles: manifest.roles.clone(),
        source_identity: None,
        manifest,
    })
}

/// Run bundle-specific A3 checks (path safety, assets, ID vs directory).
///
/// Emits warnings and returns structured problems when any check fails.
fn validate_bundle_a3(manifest: &PresetManifest, bundle_root: &Path) -> Option<PresetLoadError> {
    // validate_path_safety() checks structural safety (no '..' traversal, no absolute paths).
    // validate_assets_in_bundle() checks file existence + symlink escape + id vs directory.
    let a3_path_result = super::validation::validate_path_safety(manifest);
    let a3_asset_result = super::validation::validate_assets_in_bundle(manifest, bundle_root);

    let mut a3_problems: Vec<ValidationProblem> = Vec::new();
    for d in a3_path_result.errors().chain(a3_asset_result.errors()) {
        a3_problems.push(ValidationProblem {
            path: d.path.clone(),
            error: d.message.clone(),
        });
    }
    if !a3_problems.is_empty() {
        return Some(PresetLoadError::Validation {
            len: a3_problems.len(),
            problems: a3_problems,
        });
    }

    for d in a3_path_result.warnings().chain(a3_asset_result.warnings()) {
        tracing::warn!(path = %d.path, message = %d.message, category = ?d.category, "A3 loader warning");
    }
    None
}

/// Path segment for a value inside a parsed YAML document.
#[derive(Clone)]
enum PathSeg {
    Key(String),
    Index(usize),
}

/// Collect every number or bool scalar with its dotted document path.
fn collect_non_string_scalars(
    value: &serde_yaml::Value,
    path: &mut Vec<PathSeg>,
    out: &mut Vec<(Vec<PathSeg>, String)>,
) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (key, child) in map {
                if let Some(key) = key.as_str() {
                    path.push(PathSeg::Key(key.to_string()));
                    collect_non_string_scalars(child, path, out);
                    path.pop();
                }
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for (index, child) in items.iter().enumerate() {
                path.push(PathSeg::Index(index));
                collect_non_string_scalars(child, path, out);
                path.pop();
            }
        }
        serde_yaml::Value::Number(number) => out.push((path.clone(), number.to_string())),
        serde_yaml::Value::Bool(flag) => out.push((path.clone(), flag.to_string())),
        _ => {}
    }
}

/// Render a path as `preset.description` / `states[0].description`.
fn format_value_path(path: &[PathSeg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            PathSeg::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            PathSeg::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    out
}

/// Replace the scalar at `path` with `replacement`; false when the path misses.
fn set_scalar_at_path(
    value: &mut serde_yaml::Value,
    path: &[PathSeg],
    replacement: serde_yaml::Value,
) -> bool {
    let Some((first, rest)) = path.split_first() else {
        *value = replacement;
        return true;
    };
    match first {
        PathSeg::Key(key) => match value {
            serde_yaml::Value::Mapping(map) => map
                .get_mut(&serde_yaml::Value::String(key.clone()))
                .is_some_and(|child| set_scalar_at_path(child, rest, replacement)),
            _ => false,
        },
        PathSeg::Index(index) => match value {
            serde_yaml::Value::Sequence(items) => items
                .get_mut(*index)
                .is_some_and(|child| set_scalar_at_path(child, rest, replacement)),
            _ => false,
        },
    }
}

/// Recover the field path a strict-pass type error came from.
///
/// The strict pass reads an already-parsed value, so its error has no source
/// span. Each coercible scalar is rendered as text and the one that lets the
/// strict pass accept the document is the field whose declared type rejects the
/// scalar; when no scalar explains the failure, no path is reported.
fn find_strict_error_path(error: &str, value: &serde_yaml::Value) -> Option<String> {
    let mut candidates = Vec::new();
    collect_non_string_scalars(value, &mut Vec::new(), &mut candidates);
    for (path, rendered) in candidates {
        if !error.contains(&rendered) {
            continue;
        }
        let mut probe = value.clone();
        if set_scalar_at_path(&mut probe, &path, serde_yaml::Value::String(rendered))
            && serde_yaml::from_value::<PresetManifest>(probe).is_ok()
        {
            return Some(format_value_path(&path));
        }
    }
    None
}

/// Turn a strict-pass schema failure into a structured, field-named problem.
///
/// Field paths are recoverable without a source span; the exact line/column is
/// not, because the strict pass deserializes a `Value`. When the path cannot be
/// recovered, the original [`PresetLoadError::YamlParse`] is returned unchanged.
fn strict_schema_error(strict_err: serde_yaml::Error, yaml: &str) -> PresetLoadError {
    let message = strict_err.to_string();
    if let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(yaml) {
        if let Some(path) = find_strict_error_path(&message, &value) {
            return PresetLoadError::Validation {
                len: 1,
                problems: vec![ValidationProblem {
                    path,
                    error: message,
                }],
            };
        }
    }
    PresetLoadError::from(strict_err)
}

/// Accept an in-limit bundle document after both guards.
///
/// Both serde_yaml passes decide together (their intersection): the strict
/// Value pass rejects unquoted scalars in string fields (`description: 42`),
/// while the source-located pass rejects source-level constructs the Value pass
/// folds away (an explicit `null` for a `Vec` field). A strict-only failure
/// still yields A3's structured errors before the schema problem.
fn accept_bundle_manifest(
    yaml_value: serde_yaml::Value,
    yaml: &str,
    bundle_root: &Path,
) -> Result<PresetManifest, PresetLoadError> {
    let strict_result: Result<PresetManifest, serde_yaml::Error> =
        serde_yaml::from_value(yaml_value);
    let source_result: Result<PresetManifest, serde_yaml::Error> = serde_yaml::from_str(yaml);

    match (strict_result, source_result) {
        (Ok(strict), Ok(_)) => Ok(strict),
        // An explicit null for a Vec field: the Value pass defaults it, the
        // source pass rejects it; keep the located rejection.
        (Ok(_), Err(source_err)) => Err(PresetLoadError::from(source_err)),
        // Both reject: the source error is the located diagnostic.
        (Err(_), Err(source_err)) => Err(PresetLoadError::from(source_err)),
        (Err(strict_err), Ok(source_manifest)) => {
            // A3 diagnostics (e.g. ID vs directory) predate schema errors.
            if let Some(err) = validate_bundle_a3(&source_manifest, bundle_root) {
                return Err(err);
            }
            // The strict pass alone rejects scalar coercion (e.g. an unquoted
            // integer in a string field); name the field.
            Err(strict_schema_error(strict_err, yaml))
        }
    }
}

/// Load a preset from a bundle directory on disk.
///
/// Reads `preset.yaml` from the bundle root, runs the default size and depth
/// guards before either typed pass, then accepts the document only when both
/// serde_yaml passes succeed. Bundle fields therefore follow the strict schema
/// scalar types: an unquoted scalar in a string field (e.g. `description: 42`)
/// is rejected even though the source reader coerces it, and source-level
/// constructs such as an explicit `null` for a sequence field are rejected.
/// This preserves the pre-refactor bundle contract, which also ran both a
/// source-typed pass and the strict value pass. The raw-string entry points
/// ([`load_preset_from_str`], [`load_preset_from_str_with_limits`]) keep their
/// existing strict value-pass behavior. Adds filesystem-level sandbox
/// validation that `template_file` paths resolve within the bundle root.
///
/// # Errors
/// Returns [`PresetLoadError`] if file reading, parsing, or validation fails.
pub fn load_preset(
    bundle_root: &Path,
    caps: &dyn CapabilityCatalog,
) -> Result<LoadedPreset, PresetLoadError> {
    let preset_yaml_path = bundle_root.join("preset.yaml");
    let yaml =
        std::fs::read_to_string(&preset_yaml_path).map_err(|e| PresetLoadError::Validation {
            len: 1,
            problems: vec![ValidationProblem {
                path: preset_yaml_path.to_string_lossy().to_string(),
                error: format!("failed to read preset.yaml: {e}"),
            }],
        })?;

    let guarded_value = parse_yaml_guarded(&yaml, DEFAULT_MAX_YAML_SIZE, DEFAULT_MAX_YAML_DEPTH)?;
    warn_unknown_top_level_keys(&guarded_value);
    let manifest = accept_bundle_manifest(guarded_value, &yaml, bundle_root)?;

    if let Some(err) = validate_bundle_a3(&manifest, bundle_root) {
        return Err(err);
    }

    let mut loaded = load_preset_from_manifest(manifest, &yaml, caps)?;
    loaded.source_identity = Some(preset_source_identity(
        &loaded.manifest,
        Some(bundle_root),
        None,
    )?);
    Ok(loaded)
}

/// Open the bundle root once and resolve the location to record with it.
///
/// The reads and the recorded location must come from the same descriptor, so a
/// symlink switched between two resolutions cannot pair an old directory with
/// new bytes.
fn open_identity_root(
    bundle_root: Option<&Path>,
) -> Result<
    Option<(
        crate::bundle_root::BundleRoot,
        std::path::PathBuf,
        RootLocation,
    )>,
    PresetLoadError,
> {
    let Some(root) = bundle_root else {
        return Ok(None);
    };
    let opened =
        crate::bundle_root::BundleRoot::open(root).map_err(|e| PresetLoadError::Validation {
            len: 1,
            problems: vec![ValidationProblem {
                path: "preset_source_identity".to_string(),
                error: format!("failed to open bundle root: {e}"),
            }],
        })?;
    let (path, location) = opened.path().map_err(|e| PresetLoadError::Validation {
        len: 1,
        problems: vec![ValidationProblem {
            path: "preset_source_identity".to_string(),
            error: format!("failed to resolve bundle root: {e}"),
        }],
    })?;
    Ok(Some((opened, path, location)))
}

/// Compute the content-addressed [`PresetSourceIdentity`] (A2/A7).
///
/// The content hash is over the manifest **and** every referenced asset
/// (`template_file`, `prompt_file`, `system_prompt_file` in capability args, and
/// role `system_prompt_file`) — not the YAML hash alone — so a changed template
/// invalidates the identity and recovery refuses to fall back to current bytes.
///
/// For a directory bundle the root is opened once: the bytes are read relative
/// to that descriptor and the recorded
/// [`Directory`](PresetSourceIdentity::Directory) root is that same descriptor's
/// own path, so a bundle path replaced between resolutions cannot pair an old
/// location with new bytes. Each path is validated as a safe relative path
/// before joining. For an embedded preset assets are read from the compiled-in
/// embedded directory. A missing referenced asset is an **error** (never hashed
/// as empty) — the identity must be exact.
///
/// # Errors
/// Returns [`PresetLoadError`] if a referenced asset cannot be read, is an
/// unsafe path, or neither `bundle_root` nor `embedded_id` is provided.
pub fn preset_source_identity(
    manifest: &PresetManifest,
    bundle_root: Option<&Path>,
    embedded_id: Option<&str>,
) -> Result<PresetSourceIdentity, PresetLoadError> {
    let manifest_yaml = serde_yaml::to_string(manifest).map_err(PresetLoadError::from)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(manifest_yaml.as_bytes());

    let opened_root = open_identity_root(bundle_root)?;

    let mut asset_paths: Vec<String> = super::validation::collect_asset_file_references(manifest)
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    asset_paths.sort_unstable();
    asset_paths.dedup();

    for rel in &asset_paths {
        if let Err(reason) = assert_template_file_safe(rel) {
            return Err(PresetLoadError::Validation {
                len: 1,
                problems: vec![ValidationProblem {
                    path: format!("asset {rel}"),
                    error: format!("unsafe referenced asset path: {reason}"),
                }],
            });
        }
        hasher.update(rel.as_bytes());
        hasher.update(&[0u8]);
        let bytes = if let Some((root, _, _)) = &opened_root {
            match root.read(rel) {
                Ok(b) => b,
                Err(e) => {
                    return Err(PresetLoadError::Validation {
                        len: 1,
                        problems: vec![ValidationProblem {
                            path: format!("asset {rel}"),
                            error: format!("failed to read referenced asset: {e}"),
                        }],
                    });
                }
            }
        } else if let Some(id) = embedded_id {
            crate::read_embedded_template(id, rel)
                .ok_or_else(|| PresetLoadError::Validation {
                    len: 1,
                    problems: vec![ValidationProblem {
                        path: format!("asset {rel}"),
                        error: format!(
                            "referenced asset '{rel}' is missing from embedded preset '{id}'"
                        ),
                    }],
                })?
                .into_bytes()
        } else {
            return Err(PresetLoadError::Validation {
                len: 1,
                problems: vec![ValidationProblem {
                    path: "preset_source_identity".to_string(),
                    error: "neither bundle_root nor embedded_id provided".to_string(),
                }],
            });
        };
        hasher.update(&bytes);
    }

    let mut content_hash = [0u8; 32];
    content_hash.copy_from_slice(hasher.finalize().as_bytes());

    Ok(match (opened_root, embedded_id) {
        (Some((_, root, location)), _) => PresetSourceIdentity::Directory {
            root,
            content_hash,
            location,
        },
        (None, Some(id)) => PresetSourceIdentity::Embedded {
            preset_id: id.to_string(),
            content_hash,
        },
        (None, None) => {
            return Err(PresetLoadError::Validation {
                len: 1,
                problems: vec![ValidationProblem {
                    path: "preset_source_identity".to_string(),
                    error: "neither bundle_root nor embedded_id provided".to_string(),
                }],
            });
        }
    })
}

/// Load one preset bundle directory: read `preset.yaml`, parse and validate it,
/// then record its content-addressed source identity.
///
/// Errors are warning-ready messages; the system and user scanners wrap them in
/// their own warning types without restating the mapping.
pub(crate) fn load_preset_dir(
    bundle_dir: &Path,
    caps: &dyn CapabilityCatalog,
) -> Result<LoadedPreset, String> {
    let preset_yaml_path = bundle_dir.join("preset.yaml");

    let yaml = std::fs::read_to_string(&preset_yaml_path)
        .map_err(|e| format!("failed to read preset.yaml: {e}"))?;

    let mut loaded = load_preset_from_str(&yaml, caps).map_err(|e| match e {
        PresetLoadError::YamlParse(e) => format!("YAML parse error: {e}"),
        PresetLoadError::Validation { problems, .. } => format!(
            "validation failed: {}",
            problems
                .iter()
                .map(|p| format!("{} ({})", p.error, p.path))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        PresetLoadError::InvalidPresetHookOp(e) => format!("invalid hook operation: {e}"),
        PresetLoadError::NotFound { preset_id } => format!("preset not found: {preset_id}"),
        e @ (PresetLoadError::YamlSizeExceeded { .. }
        | PresetLoadError::YamlDepthExceeded { .. }) => format!("{e}"),
    })?;

    loaded.source_identity = Some(
        preset_source_identity(&loaded.manifest, Some(bundle_dir), None)
            .map_err(|e| format!("failed to compute source identity: {e}"))?,
    );

    Ok(loaded)
}

// Template path safety check (WS-B: modeled after assert_creator_id_safe)

/// Assert that a `template_file` value does not contain path-traversal patterns.
///
/// Returns `Ok(())` for safe relative paths, `Err(String)` with a descriptive
/// message for dangerous patterns.
///
/// Rejected patterns (consistent with `nexus-home-layout::assert_creator_id_safe`):
/// - `..` (directory traversal)
/// - `/` prefix (absolute path)
/// - null bytes
/// - control characters
///
/// # Errors
/// Returns [`LoaderError`] if the template file path is invalid (contains `..`, is absolute, or parent traversal).
pub fn assert_template_file_safe(path: &str) -> Result<(), String> {
    if path.starts_with('/') {
        return Err(format!(
            "template_file must be a relative path: {path:?} (absolute paths are not allowed)"
        ));
    }
    if path.contains('\\') {
        return Err(format!(
            "template_file contains backslash: {path:?} (backslash separators are not allowed)"
        ));
    }
    if path.contains("..") {
        return Err(format!(
            "template_file contains '..': {path:?} (directory traversal is not allowed)"
        ));
    }
    if path.contains('\0') {
        return Err(format!("template_file contains null bytes: {path:?}"));
    }
    if path.chars().any(char::is_control) {
        return Err(format!(
            "template_file contains control characters: {path:?}"
        ));
    }
    Ok(())
}

/// Collect all `template_file` paths from a manifest as `(dot_path, &str)` pairs.
///
/// Shared by [`validate_manifest`] and [`validate_template_files_in_sandbox`]
/// to avoid duplicating the manifest-walking logic.
fn collect_template_file_entries(manifest: &PresetManifest) -> Vec<(String, &str)> {
    let mut entries: Vec<(String, &str)> = Vec::new();

    for (i, state) in manifest.states.iter().enumerate() {
        if let Some(ExitWhen::LlmJudge {
            template_file: Some(ref tf),
            ..
        }) = state.exit_when
        {
            entries.push((format!("states[{i}].exit_when.template_file"), tf));
        }
        if let Some(ref hook) = state.context_update {
            entries.push((
                format!("states[{i}].context_update.template_file"),
                &hook.template_file,
            ));
        }
    }

    if let Some(ref inner_graphs) = manifest.inner_graphs {
        for (name, ig) in inner_graphs {
            for (k, node) in ig.nodes.iter().enumerate() {
                if let Some(ref tf) = node.template_file {
                    entries.push((format!("inner_graphs.{name}.nodes[{k}].template_file"), tf));
                }
            }
        }
    }

    if let Some(InitialAction::SeedExpansion {
        template_file: Some(ref tf),
        ..
    }) = manifest.preset.initial_action
    {
        entries.push(("preset.initial_action.template_file".to_string(), tf));
    }

    entries
}

// Validation (§7.6)

/// Public wrapper around private `validate_manifest`.
///
/// For callers that have already parsed a manifest and need
/// loader-equivalent structural checks without loading the full preset
/// (e.g. the daemon validate endpoint).
///
/// This is the same set of checks that `load_preset_from_str_with_limits` runs
/// at step 2. It does NOT include semantic checks (use
/// `validation::validate_preset_semantic` for those).
#[must_use]
pub fn loader_validate_manifest_compat(
    manifest: &PresetManifest,
    caps: &dyn CapabilityCatalog,
) -> Vec<ValidationProblem> {
    validate_manifest(manifest, caps)
}

/// Run all §7.6 validation rules against a parsed manifest.
///
/// Returns a list of problems (empty = valid).
///
/// # Errors
/// This function does not return errors, it returns validation problems.
#[allow(clippy::too_many_lines)]
fn validate_manifest(
    manifest: &PresetManifest,
    caps: &dyn CapabilityCatalog,
) -> Vec<ValidationProblem> {
    let mut problems = Vec::new();

    let state_ids: HashSet<&str> = manifest.states.iter().map(|s| s.id.as_str()).collect();

    let incoming_labeled = incoming_labeled_edge_counts(manifest);

    for (i, req_cap) in manifest.preset.requires_capabilities.iter().enumerate() {
        if caps.input_schema(req_cap).is_none() {
            problems.push(ValidationProblem {
                path: format!("preset.requires_capabilities[{i}]"),
                error: format!("required capability not found in registry: '{req_cap}'"),
            });
        }
    }

    if !state_ids.contains(manifest.preset.initial.as_str()) {
        problems.push(ValidationProblem {
            path: "preset.initial".into(),
            error: format!("unknown state: '{}'", manifest.preset.initial),
        });
    }

    if !state_ids.contains(manifest.preset.terminal.as_str()) {
        problems.push(ValidationProblem {
            path: "preset.terminal".into(),
            error: format!("unknown state: '{}'", manifest.preset.terminal),
        });
    }

    for (i, state) in manifest.states.iter().enumerate() {
        let state_path = format!("states[{i}]");

        if let Some(ref next) = state.next {
            match next {
                NextTarget::Linear(target_id) => {
                    if !state_ids.contains(target_id.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next"),
                            error: format!("unknown state: '{target_id}'"),
                        });
                    }
                }
                NextTarget::GoNogo(go_nogo) => {
                    if !matches!(state.exit_when, Some(ExitWhen::LlmJudge { .. })) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next"),
                            error: "go/nogo conditional next is only valid on llm_judge states"
                                .to_string(),
                        });
                    }
                    if !state_ids.contains(go_nogo.go.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next.go"),
                            error: format!("unknown state: '{}'", go_nogo.go),
                        });
                    }
                    if !state_ids.contains(go_nogo.nogo.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next.nogo"),
                            error: format!("unknown state: '{}'", go_nogo.nogo),
                        });
                    }
                }
                NextTarget::Labeled(labeled_edges) => {
                    if !matches!(state.exit_when, Some(ExitWhen::LlmJudge { .. })) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next"),
                            error: "labeled conditional next is only valid on llm_judge states"
                                .to_string(),
                        });
                    }
                    for (k, edge) in labeled_edges.iter().enumerate() {
                        if !state_ids.contains(edge.target.as_str()) {
                            problems.push(ValidationProblem {
                                path: format!("{state_path}.next[{k}].target"),
                                error: format!("unknown state: '{}'", edge.target),
                            });
                        }
                    }
                }
                NextTarget::Conditional(next_cond) => {
                    // Legacy `kind: conditional` form (rules field).
                    for (k, rule) in next_cond.rules.iter().enumerate() {
                        if !state_ids.contains(rule.target.as_str()) {
                            problems.push(ValidationProblem {
                                path: format!("{state_path}.next.rules[{k}].target"),
                                error: format!("unknown state: '{}'", rule.target),
                            });
                        }
                    }
                    if !state_ids.contains(next_cond.default.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next.default"),
                            error: format!("unknown default state: '{}'", next_cond.default),
                        });
                    }
                }
                NextTarget::Branches(branches) => {
                    for (k, rule) in branches.branches.iter().enumerate() {
                        if !state_ids.contains(rule.target.as_str()) {
                            problems.push(ValidationProblem {
                                path: format!("{state_path}.next.branches[{k}].target"),
                                error: format!("unknown state: '{}'", rule.target),
                            });
                        }
                    }
                    if !state_ids.contains(branches.default.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.next.default"),
                            error: format!("unknown default state: '{}'", branches.default),
                        });
                    }
                }
            }
        }

        if state.terminal && state.next.is_some() {
            problems.push(ValidationProblem {
                path: format!("{state_path}.terminal"),
                error: "terminal state must not have a 'next' field".to_string(),
            });
        }

        for (j, enter) in state.enter.iter().enumerate() {
            let enter_path = format!("{state_path}.enter[{j}]");
            match enter {
                crate::manifest::EnterAction::Capability { name, .. } => {
                    if caps.input_schema(name).is_none() {
                        problems.push(ValidationProblem {
                            path: format!("{enter_path}.name"),
                            error: format!("unknown capability: '{name}'"),
                        });
                    }
                }
                crate::manifest::EnterAction::InnerGraph { name } => {
                    let has_inner = manifest
                        .inner_graphs
                        .as_ref()
                        .is_some_and(|ig| ig.contains_key(name));
                    if !has_inner {
                        problems.push(ValidationProblem {
                            path: format!("{enter_path}.name"),
                            error: format!("unknown inner_graph: '{name}'"),
                        });
                    }
                }
                crate::manifest::EnterAction::HostTool { .. } => {
                    // unified registry, not the capability registry. No
                    // static validation needed.
                }
            }
        }

        if let Some(ExitWhen::LlmJudge {
            judge_capability: Some(ref cap_name),
            ..
        }) = state.exit_when
        {
            if caps.input_schema(cap_name).is_none() {
                problems.push(ValidationProblem {
                    path: format!("{state_path}.exit_when.judge_capability"),
                    error: format!("unknown capability: '{cap_name}'"),
                });
            }
        }

        if let Some(ref hook) = state.context_update {
            match &hook.op {
                ContextUpdateOp::Append { .. } | ContextUpdateOp::StructMerge { .. } => {}
                ContextUpdateOp::LlmSummarize { capability } => {
                    if caps.input_schema(capability).is_none() {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.context_update.op.capability"),
                            error: format!("unknown capability for llm_summarize: '{capability}'"),
                        });
                    }
                }
                ContextUpdateOp::Replace { .. } => {
                    problems.push(ValidationProblem {
                        path: format!("{state_path}.context_update.op"),
                        error: "'replace' is not allowed in preset hooks (only 'append' and 'struct_merge')".to_string(),
                    });
                }
                ContextUpdateOp::StructRemove { .. } => {
                    problems.push(ValidationProblem {
                        path: format!("{state_path}.context_update.op"),
                        error: "'struct_remove' is not allowed in preset hooks (only 'append' and 'struct_merge')".to_string(),
                    });
                }
            }
        }

        if let Some(ref merge_kind) = state.merge {
            match merge_kind {
                crate::manifest::MergeKind::All | crate::manifest::MergeKind::Any => {}
                crate::manifest::MergeKind::Quorum { n, m } => {
                    if *n < 1 {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.merge.n"),
                            error: format!("quorum n must be >= 1, got {n}"),
                        });
                    }
                    if *n > *m {
                        problems.push(ValidationProblem {
                            path: format!("{state_path}.merge"),
                            error: format!("quorum n ({n}) must not exceed m ({m})"),
                        });
                    }
                }
            }
        }

        if let Some(ref _converge_cfg) = state.converge {
            if state.terminal {
                problems.push(ValidationProblem {
                    path: format!("{state_path}.converge"),
                    error: "converge state must not be terminal".to_string(),
                });
            }
        }

        // `timeout_ms`/`on_timeout` are only meaningful on a join state —
        // one the runtime gates as a join: explicit `merge:`, explicit
        // `converge:`, or an implicit labeled-edge merge (≥1 incoming
        // labeled/GoNogo edge; default wait-all per §3.2). `on_timeout`
        // must resolve to a real state in this preset — anything else is
        // a load-time error so the runtime typed-error path stays
        // defense-in-depth only.
        let is_join_state = state.merge.is_some()
            || state.converge.is_some()
            || incoming_labeled
                .get(state.id.as_str())
                .copied()
                .unwrap_or(0)
                > 0;
        if (state.timeout_ms.is_some() || state.on_timeout.is_some()) && !is_join_state {
            problems.push(ValidationProblem {
                path: format!("{state_path}.timeout_ms"),
                error: "timeout_ms/on_timeout are only valid on join states \
                        (states carrying 'merge:' or 'converge:', or targeted \
                        by incoming labeled edges — implicit merge)"
                    .to_string(),
            });
        }
        if let Some(target) = &state.on_timeout {
            if !state_ids.contains(target.as_str()) {
                problems.push(ValidationProblem {
                    path: format!("{state_path}.on_timeout"),
                    error: format!("unknown state: '{target}'"),
                });
            }
        }
    }
    let role_ids: HashSet<&str> = manifest.roles.iter().map(|r| r.id.as_str()).collect();

    let mut seen_role_ids: HashSet<&str> = HashSet::new();
    for (i, role) in manifest.roles.iter().enumerate() {
        if seen_role_ids.contains(role.id.as_str()) {
            problems.push(ValidationProblem {
                path: format!("roles[{i}].id"),
                error: format!("duplicate role id: '{}'", role.id),
            });
        }
        seen_role_ids.insert(role.id.as_str());

        for (j, rec_skill) in role.recommended_skills.iter().enumerate() {
            if !validate_skill_slug_format(rec_skill) {
                problems.push(ValidationProblem {
                    path: format!("roles[{i}].recommended_skills[{j}]"),
                    error: format!(
                        "invalid recommended_skills format '{rec_skill}': expected lowercase alphanumeric with hyphens (e.g. 'novel-writing-assistant')"
                    ),
                });
            }
        }

        if !role.recommended_skills.is_empty()
            && manifest
                .roles
                .iter()
                .any(|r| r.recommended_skills.is_empty())
        {
            // If ALL roles have empty recommended_skills, that's a different error
        }
        if role.recommended_skills.is_empty() {
            problems.push(ValidationProblem {
                path: format!("roles[{i}].recommended_skills"),
                error: "role must have at least one recommended_skill".to_string(),
            });
        }
    }

    if let Some(ref inner_graphs) = manifest.inner_graphs {
        for (name, ig) in inner_graphs {
            let ig_path = format!("inner_graphs.{name}");

            let cycle_path = ig_path.clone();
            if let Some(cycle) = detect_cycle(ig) {
                problems.push(ValidationProblem {
                    path: cycle_path,
                    error: format!("cycle detected: {cycle}"),
                });
            }

            let node_ids: HashSet<&str> = ig.nodes.iter().map(|n| n.id.as_str()).collect();
            for (k, node) in ig.nodes.iter().enumerate() {
                for dep in &node.depends_on {
                    if !node_ids.contains(dep.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{ig_path}.nodes[{k}].depends_on"),
                            error: format!("unknown node: '{dep}'"),
                        });
                    }
                }

                if let Some(ref agent_ref) = node.agent {
                    if !manifest.roles.is_empty() && !role_ids.contains(agent_ref.as_str()) {
                        problems.push(ValidationProblem {
                            path: format!("{ig_path}.nodes[{k}].agent"),
                            error: format!("unknown role reference: '{agent_ref}'"),
                        });
                    }
                    if manifest.roles.is_empty() {
                        problems.push(ValidationProblem {
                            path: format!("{ig_path}.nodes[{k}].agent"),
                            error: format!(
                                "agent field '{agent_ref}' references role, but no roles section defined"
                            ),
                        });
                    }
                }
            }

            if let Some(ref binding) = ig.output_binding {
                let node_id = crate::workflow_ir::output_binding_owner(binding);
                if !node_ids.contains(node_id) {
                    problems.push(ValidationProblem {
                        path: format!("{ig_path}.output_binding"),
                        error: format!("output_binding references unknown node: '{node_id}'"),
                    });
                }
            }
        }
    }

    for (dot_path, template_file) in collect_template_file_entries(manifest) {
        if let Err(reason) = assert_template_file_safe(template_file) {
            problems.push(ValidationProblem {
                path: dot_path,
                error: reason,
            });
        }
    }

    problems
}

/// Detect a cycle in an inner graph's dependency edges.
///
/// Returns a human-readable cycle path if found, e.g. `"a → b → a"`.
fn detect_cycle(ig: &InnerGraph) -> Option<String> {
    // depends_on: "this node depends on dep" → edge from node to dep
    // (we follow the depends_on direction for cycle detection)
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let node_ids: HashSet<&str> = ig.nodes.iter().map(|n| n.id.as_str()).collect();

    for node in &ig.nodes {
        for dep in &node.depends_on {
            if node_ids.contains(dep.as_str()) {
                adj.entry(&node.id).or_default().push(dep.as_str());
            }
        }
    }

    let mut white: HashSet<&str> = node_ids.clone();
    let mut gray: HashSet<&str> = HashSet::new();
    let mut black: HashSet<&str> = HashSet::new();
    let mut path: Vec<&str> = Vec::new();

    for start in &node_ids {
        if white.contains(start) {
            if let Some(cycle) =
                dfs_cycle2(start, &adj, &mut white, &mut gray, &mut black, &mut path)
            {
                return Some(cycle);
            }
        }
    }

    None
}

fn dfs_cycle2<'a>(
    node: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    white: &mut HashSet<&'a str>,
    gray: &mut HashSet<&'a str>,
    black: &mut HashSet<&'a str>,
    path: &mut Vec<&'a str>,
) -> Option<String> {
    white.remove(node);
    gray.insert(node);
    path.push(node);

    if let Some(neighbors) = adj.get(node) {
        for next in neighbors {
            if black.contains(next) {
                continue;
            }
            if gray.contains(next) {
                let cycle_start = path.iter().position(|&n| n == *next).unwrap_or(0);
                let mut parts: Vec<String> = path[cycle_start..]
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect();
                parts.push(next.to_string());
                return Some(parts.join(" → "));
            }
            if let Some(cycle) = dfs_cycle2(next, adj, white, gray, black, path) {
                return Some(cycle);
            }
        }
    }

    gray.remove(node);
    black.insert(node);
    path.pop();
    None
}

/// Validate `recommended_skills` format: skill slug pattern.
///
/// Pattern: `^[a-z][a-z0-9-]*[a-z0-9]$` (lowercase alphanumeric + hyphens,
/// must start with letter, end with alphanumeric). Single-character slugs
/// (e.g. `"a"`) are also valid.
fn validate_skill_slug_format(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    if bytes.len() == 1 {
        return true;
    }
    let last = bytes[bytes.len() - 1];
    if !last.is_ascii_lowercase() && !last.is_ascii_digit() {
        return false;
    }
    bytes[1..bytes.len() - 1]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// Graph building per §8.2 mapping table

/// Incoming labeled/GoNogo edge counts per target state (W-1, v1.179 QC).
///
/// Single source of truth for "which states the runtime gates as a merge
/// join" (`expected_incoming > 0`): [`validate_manifest`]'s bounded-join
/// fail-closed rule and [`build_outer_graph`]'s `with_expected_incoming`
/// wiring MUST agree, so both scan through this helper. Mirrors the §3.2
/// semantics documented on `MergeKind`: a state with ≥1 incoming labeled
/// edge is a merge node even without an explicit `merge:` (default
/// wait-all).
#[must_use]
pub fn incoming_labeled_edge_counts(manifest: &PresetManifest) -> HashMap<&str, usize> {
    let mut incoming_labeled: HashMap<&str, usize> = HashMap::new();
    for state in &manifest.states {
        if let Some(NextTarget::Labeled(edges)) = &state.next {
            for edge in edges {
                *incoming_labeled.entry(edge.target.as_str()).or_insert(0) += 1;
            }
        }
        if let Some(NextTarget::GoNogo(gonogo)) = &state.next {
            *incoming_labeled.entry(gonogo.go.as_str()).or_insert(0) += 1;
            *incoming_labeled.entry(gonogo.nogo.as_str()).or_insert(0) += 1;
        }
    }
    incoming_labeled
}

/// Extract output bindings from the manifest's `inner_graphs`.
///
/// The one derivation both intakes use: the loader for `LoadedPreset`, and the
/// IR outer-graph builder for a manifest it projected itself.
#[must_use]
pub fn extract_output_bindings(manifest: &PresetManifest) -> HashMap<String, String> {
    let mut bindings = HashMap::new();
    if let Some(ref inner_graphs) = manifest.inner_graphs {
        for (name, ig) in inner_graphs {
            if let Some(ref binding) = ig.output_binding {
                bindings.insert(name.clone(), binding.clone());
            }
        }
    }
    bindings
}

///
/// Scalars have depth 1, sequences/mappings add 1 for the container level.
pub fn yaml_value_depth(value: &serde_yaml::Value) -> usize {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let child_depth = map.values().map(yaml_value_depth).max().unwrap_or(0);
            let key_depth = map
                .keys()
                .filter_map(|k| match k {
                    serde_yaml::Value::Mapping(_) | serde_yaml::Value::Sequence(_) => {
                        Some(yaml_value_depth(k))
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            1 + child_depth.max(key_depth)
        }
        serde_yaml::Value::Sequence(seq) => {
            let child_depth = seq.iter().map(yaml_value_depth).max().unwrap_or(0);
            1 + child_depth
        }
        _ => 1,
    }
}

const KNOWN_TOP_LEVEL_KEYS: &[&str] = &["preset", "states", "inner_graphs", "signals", "roles"];

/// Warn via `tracing::warn!` if the YAML document contains top-level keys
/// not recognized by [`PresetManifest`].
///
/// Catches mis-placed sections (e.g. `gates:` at root instead of under
/// `preset:`) that serde would silently ignore. The check is intentionally
/// **non-fatal** — existing embedded presets must not break. Callers that
/// want stricter behavior can promote the warnings to errors in a
/// follow-up iteration.
// Allow: first paragraph intentionally lists the purpose in full for
// single-reading callers of this helper; splitting would reduce clarity.
#[allow(clippy::too_long_first_doc_paragraph)]
pub fn warn_unknown_top_level_keys(yaml_value: &serde_yaml::Value) {
    let Some(mapping) = yaml_value.as_mapping() else {
        return;
    };
    for key in mapping.keys() {
        if let Some(key_str) = key.as_str() {
            if !KNOWN_TOP_LEVEL_KEYS.contains(&key_str) {
                tracing::warn!(
                    key = key_str,
                    "preset.yaml contains unknown top-level key — \
                     serde will silently ignore it; \
                     did you mean to nest it under `preset:`?"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal registry with a few test capabilities.
    fn test_capability_registry() -> BuiltinCapabilityCatalog {
        BuiltinCapabilityCatalog
    }

    fn minimal_valid_yaml() -> &'static str {
        r"
preset:
  id: tiny
  version: 1
  kind: creator
  description: minimal
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"
    }

    #[test]
    fn valid_preset_loads_successfully() {
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(minimal_valid_yaml(), &caps).unwrap();
        assert_eq!(loaded.id, "tiny");
        assert_eq!(loaded.version, 1);
        assert_ne!(loaded.source_hash.as_slice(), &[] as &[u8]);
    }

    #[test]
    fn reject_unknown_next_state() {
        let yaml = r"
preset:
  id: bad-next
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: does-not-exist
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("next") && p.error.contains("unknown state")),
            "expected 'unknown state' problem on next: {problems:?}"
        );
    }

    #[test]
    fn reject_missing_capability() {
        let yaml = r"
preset:
  id: bad-cap
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: capability
        name: nope.does.not.exist
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("unknown capability")),
            "expected 'unknown capability' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_inner_graph_cycle() {
        let yaml = r"
preset:
  id: cycle-test
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: inner_graph
        name: cyc
    exit_when: { kind: graph_complete }
    next: b
  - id: b
    terminal: true
inner_graphs:
  cyc:
    nodes:
      - id: diverge
        kind: acp_prompt
        depends_on: [cluster]
      - id: cluster
        kind: acp_prompt
        depends_on: [diverge]
    output_binding: diverge.text
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| p.error.contains("cycle")),
            "expected 'cycle' problem in inner_graphs: {problems:?}"
        );
    }

    #[test]
    fn reject_timeout_fields_on_non_join_state() {
        let yaml = r"
preset:
  id: bad-timeout-non-join
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    exit_when: { kind: rule }
    next: b
    timeout_ms: 1000
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("timeout_ms")
                    && p.error.contains("only valid on join states")),
            "expected 'only valid on join states' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_on_timeout_naming_unknown_state() {
        let yaml = r"
preset:
  id: bad-timeout-target
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    exit_when: { kind: rule }
    next: b
  - id: b
    terminal: true
    converge: { strategy: wait_for_all }
    timeout_ms: 1000
    on_timeout: nowhere
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("on_timeout")
                    && p.error.contains("unknown state: 'nowhere'")),
            "expected 'unknown state' problem on on_timeout: {problems:?}"
        );
    }

    #[test]
    fn join_timeout_fields_load_cleanly_on_converge_state() {
        let yaml = r"
preset:
  id: ok-timeout-join
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    exit_when: { kind: rule }
    next: b
  - id: b
    converge: { strategy: wait_for_all }
    timeout_ms: 1000
    on_timeout: a
    next: c
  - id: c
    terminal: true
";
        let caps = test_capability_registry();
        let loaded =
            load_preset_from_str(yaml, &caps).expect("bounded join on a converge state loads");
        let join = loaded
            .manifest
            .states
            .iter()
            .find(|s| s.id == "b")
            .expect("join state present");
        assert_eq!(join.timeout_ms, Some(1000));
        assert_eq!(join.on_timeout.as_deref(), Some("a"));
    }

    #[test]
    fn join_timeout_fields_load_cleanly_on_implicit_labeled_edge_merge() {
        let yaml = r"
preset:
  id: ok-timeout-implicit-merge
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: j1
  terminal: done
states:
  - id: j1
    exit_when: { kind: rule }
    next: j2
  - id: j2
    exit_when: { kind: llm_judge }
    next:
      - label: go
        target: m
      - label: research
        target: m
  - id: m
    timeout_ms: 1000
    on_timeout: j1
    next: done
  - id: done
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps)
            .expect("bounded join on an implicit labeled-edge merge loads");
        let join = loaded
            .manifest
            .states
            .iter()
            .find(|s| s.id == "m")
            .expect("implicit merge state present");
        assert!(
            join.merge.is_none(),
            "fixture must stay implicit (no explicit merge:)"
        );
        assert_eq!(join.timeout_ms, Some(1000));
        assert_eq!(join.on_timeout.as_deref(), Some("j1"));
    }
    /// Engine stub for wiring-only tests: every method panics. The
    #[test]
    fn reject_unknown_judge_capability() {
        let yaml = r"
preset:
  id: bad-judge
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      judge_capability: judge.nonexistent
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("unknown capability")),
            "expected 'unknown capability' for judge: {problems:?}"
        );
    }

    #[test]
    fn reject_conditional_next() {
        let yaml = r#"
preset:
  id: cond-test
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when: { kind: rule }
    next:
      kind: conditional
      rules:
        - when: "true"
          to: c
      default: b
  - id: b
    enter: []
    exit_when: { kind: manual }
    next: c
  - id: c
    terminal: true
"#;
        let caps = test_capability_registry();
        let result = load_preset_from_str(yaml, &caps);
        assert!(
            result.is_ok(),
            "V1.56 P2: conditional next should be accepted on any state; got: {result:?}"
        );
    }

    #[test]
    fn reject_unknown_inner_graph_reference() {
        let yaml = r"
preset:
  id: bad-ig
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: inner_graph
        name: nonexistent_graph
    exit_when: { kind: graph_complete }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("unknown inner_graph")),
            "expected 'unknown inner_graph' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_terminal_with_next() {
        let yaml = r"
preset:
  id: bad-terminal
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
    next: a
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("terminal") && p.error.contains("next")),
            "expected terminal state 'next' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_unknown_depends_on_in_inner_graph() {
        let yaml = r"
preset:
  id: bad-dep
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: inner_graph
        name: my_graph
    exit_when: { kind: graph_complete }
    next: b
  - id: b
    terminal: true
inner_graphs:
  my_graph:
    nodes:
      - id: n1
        kind: acp_prompt
        depends_on: [nonexistent_node]
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| p.error.contains("unknown node")),
            "expected 'unknown node' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_invalid_initial_state() {
        let yaml = r"
preset:
  id: bad-init
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: nonexistent
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("initial") && p.error.contains("unknown state")),
            "expected 'unknown state' on initial: {problems:?}"
        );
    }

    #[test]
    fn reject_invalid_terminal_state() {
        let yaml = r"
preset:
  id: bad-term
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: nonexistent
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("terminal") && p.error.contains("unknown state")),
            "expected 'unknown state' on terminal: {problems:?}"
        );
    }

    #[test]
    fn valid_preset_with_known_capability_passes() {
        let yaml = r"
preset:
  id: cap-test
  version: 1
  kind: creator
  description: test
  requires_capabilities:
    - workspace.open
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: capability
        name: workspace.open
        args:
          path: .
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps);
        assert!(loaded.is_ok(), "expected valid preset: {loaded:?}");
    }

    #[test]
    fn source_hash_is_deterministic() {
        let caps = test_capability_registry();
        let h1 = load_preset_from_str(minimal_valid_yaml(), &caps)
            .unwrap()
            .source_hash;
        let h2 = load_preset_from_str(minimal_valid_yaml(), &caps)
            .unwrap()
            .source_hash;
        assert_eq!(h1, h2);
    }

    #[test]
    fn source_hash_differs_for_different_yaml() {
        let caps = test_capability_registry();
        let h1 = load_preset_from_str(minimal_valid_yaml(), &caps)
            .unwrap()
            .source_hash;
        let yaml2 = r"
preset:
  id: other
  version: 1
  kind: creator
  description: minimal
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let h2 = load_preset_from_str(yaml2, &caps).unwrap().source_hash;
        assert_ne!(h1, h2);
    }

    #[test]
    fn reject_unknown_requires_capabilities() {
        let yaml = r"
preset:
  id: bad-req-caps
  version: 1
  kind: creator
  description: test
  requires_capabilities:
    - workspace.open
    - capability.does_not_exist
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| {
                p.path.contains("requires_capabilities")
                    && p.error.contains("capability.does_not_exist")
            }),
            "expected 'required capability not found' for unknown requires_capabilities entry: {problems:?}"
        );
    }

    #[test]
    fn known_requires_capabilities_passes() {
        let yaml = r"
preset:
  id: good-req-caps
  version: 1
  kind: creator
  description: test
  requires_capabilities:
    - workspace.open
    - sync.pull
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps);
        assert!(
            loaded.is_ok(),
            "expected valid preset with known requires_capabilities: {loaded:?}"
        );
    }

    #[test]
    fn parse_initial_action_and_context_update() {
        use crate::manifest::{ContextUpdateOp, InitialAction};

        let yaml = r"
preset:
  id: demo
  version: 1
  kind: creator
  description: demo
  requires_capabilities: []
  initial: a
  terminal: b
  initial_action:
    kind: seed_direct
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: append }
      template_file: prompts/a-ctx.md
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps).unwrap();

        assert!(matches!(
            loaded.initial_action,
            Some(InitialAction::SeedDirect)
        ));

        let hook = loaded.context_update_hooks.get("a").unwrap();
        assert_eq!(hook.template_file, "prompts/a-ctx.md");
        assert!(matches!(hook.op, ContextUpdateOp::Append { .. }));
    }

    #[test]
    fn parse_initial_action_seed_expansion() {
        use crate::manifest::InitialAction;

        let yaml = r"
preset:
  id: exp-demo
  version: 1
  kind: creator
  description: demo
  requires_capabilities: []
  initial: a
  terminal: b
  initial_action:
    kind: seed_expansion
    capability: context.summarize
    template_file: prompts/seed-expand.md
    payload_kind: text
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps).unwrap();
        assert!(matches!(
            loaded.initial_action,
            Some(InitialAction::SeedExpansion { .. })
        ));
        if let Some(InitialAction::SeedExpansion {
            capability,
            template_file,
            payload_kind,
        }) = loaded.initial_action
        {
            assert_eq!(capability, "context.summarize");
            assert_eq!(template_file, Some("prompts/seed-expand.md".to_string()));
            assert_eq!(payload_kind, Some("text".to_string()));
        }
    }

    #[test]
    fn reject_context_update_with_replace_op() {
        let yaml = r#"
preset:
  id: bad-hook
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: replace, body: "nope" }
      template_file: prompts/a-ctx.md
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| p.error.contains("replace")),
            "expected 'replace' problem in context_update: {problems:?}"
        );
    }

    #[test]
    fn reject_context_update_with_struct_remove_op() {
        let yaml = r#"
preset:
  id: bad-hook2
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: struct_remove, path: "key" }
      template_file: prompts/a-ctx.md
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| p.error.contains("struct_remove")),
            "expected 'struct_remove' problem in context_update: {problems:?}"
        );
    }

    #[test]
    fn context_update_struct_merge_parses() {
        use crate::manifest::ContextUpdateOp;

        let yaml = r"
preset:
  id: merge-demo
  version: 1
  kind: creator
  description: demo
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: struct_merge }
      template_file: prompts/a-ctx.md
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps).unwrap();
        let hook = loaded.context_update_hooks.get("a").unwrap();
        assert!(matches!(hook.op, ContextUpdateOp::StructMerge { .. }));
    }

    #[test]
    fn preset_without_initial_action_loads_successfully() {
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(minimal_valid_yaml(), &caps).unwrap();
        assert!(loaded.initial_action.is_none());
        assert!(loaded.context_update_hooks.is_empty());
    }

    #[test]
    fn context_update_llm_summarize_validates_known_capability() {
        let yaml = r"
preset:
  id: llm-sum-test
  version: 1
  kind: creator
  description: test llm_summarize context_update
  requires_capabilities:
    - context.summarize
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op:
        kind: llm_summarize
        capability: context.summarize
      template_file: prompts/summarize.md
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(yaml, &caps).unwrap();
        let hook = loaded.context_update_hooks.get("a").unwrap();
        assert!(matches!(hook.op, ContextUpdateOp::LlmSummarize { .. }));
        if let ContextUpdateOp::LlmSummarize { capability } = &hook.op {
            assert_eq!(capability, "context.summarize");
        }
    }

    #[test]
    fn load_preset_from_directory_loads_valid_preset() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("tiny");
        std::fs::create_dir_all(&bundle_root).unwrap();
        let yaml_path = bundle_root.join("preset.yaml");
        std::fs::write(&yaml_path, minimal_valid_yaml()).unwrap();

        let caps = test_capability_registry();
        let loaded = load_preset(&bundle_root, &caps).unwrap();
        assert_eq!(loaded.id, "tiny");
        assert_eq!(loaded.version, 1);
    }

    #[test]
    fn load_preset_from_directory_rejects_invalid_yaml() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("bad-preset");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), "not valid yaml: [").unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlParse(_)),
            "expected YAML parse error, got: {err:?}"
        );
    }

    #[test]
    fn load_preset_from_directory_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("missing");
        std::fs::create_dir_all(&bundle_root).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("failed to read preset.yaml")),
            "expected 'failed to read' error: {problems:?}"
        );
    }

    #[test]
    fn load_preset_from_directory_rejects_validation_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("invalid");
        std::fs::create_dir_all(&bundle_root).unwrap();
        let yaml = r"
preset:
  id: invalid
  version: 1
  kind: creator
  description: bad
  requires_capabilities: []
  initial: nonexistent
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("initial") && p.error.contains("unknown state")),
            "expected validation error for unknown initial state: {problems:?}"
        );
    }

    #[test]
    fn template_file_safe_accepts_simple_relative_path() {
        assert!(assert_template_file_safe("prompts/system.md").is_ok());
    }

    #[test]
    fn template_file_safe_accepts_nested_relative_path() {
        assert!(assert_template_file_safe("a/b/c/template.md").is_ok());
    }

    #[test]
    fn template_file_safe_accepts_dot_filename() {
        assert!(assert_template_file_safe(".hidden").is_ok());
    }

    #[test]
    fn template_file_safe_rejects_dotdot_traversal() {
        assert!(assert_template_file_safe("../../etc/passwd").is_err());
    }

    #[test]
    fn template_file_safe_rejects_dotdot_via_sibling() {
        assert!(assert_template_file_safe("prompts/../secret").is_err());
    }

    #[test]
    fn template_file_safe_rejects_dotdot_mid_path() {
        assert!(assert_template_file_safe("a/../b/c.md").is_err());
    }

    #[test]
    fn template_file_safe_rejects_absolute_path() {
        assert!(assert_template_file_safe("/etc/passwd").is_err());
    }

    #[test]
    fn template_file_safe_rejects_backslash() {
        assert!(assert_template_file_safe("prompts\\windows\\path.md").is_err());
    }

    #[test]
    fn template_file_safe_rejects_null_byte() {
        assert!(assert_template_file_safe("prompts/bad\0file.md").is_err());
    }

    #[test]
    fn template_file_safe_rejects_control_characters() {
        assert!(assert_template_file_safe("prompts/bad\x01file.md").is_err());
    }

    #[test]
    fn template_file_safe_error_message_contains_path() {
        let err = assert_template_file_safe("../../etc/passwd").unwrap_err();
        assert!(err.contains("../../etc/passwd"));
        assert!(err.contains(".."));
    }

    #[test]
    fn context_update_llm_summarize_rejects_unknown_capability() {
        let yaml = r"
preset:
  id: llm-sum-bad
  version: 1
  kind: creator
  description: test llm_summarize with unknown capability
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op:
        kind: llm_summarize
        capability: capability.does_not_exist
      template_file: prompts/summarize.md
  - id: b
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| {
                p.path.contains("context_update")
                    && p.error.contains("unknown capability for llm_summarize")
            }),
            "expected validation error for unknown llm_summarize capability: {problems:?}"
        );
    }

    #[test]
    fn reject_template_file_dotdot_traversal_in_exit_when() {
        let yaml = r#"
preset:
  id: traversal-exit
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "../../etc/passwd"
    next: b
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("template_file") && p.error.contains("..")),
            "expected '..' traversal rejection in exit_when: {problems:?}"
        );
    }

    #[test]
    fn reject_template_file_absolute_path_in_context_update() {
        let yaml = r#"
preset:
  id: abs-path-hook
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: append }
      template_file: "/absolute/path.md"
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("template_file") && p.error.contains("absolute")),
            "expected absolute path rejection in context_update: {problems:?}"
        );
    }

    #[test]
    fn reject_template_file_dotdot_in_inner_graph_node() {
        let yaml = r#"
preset:
  id: traversal-ig
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter:
      - kind: inner_graph
        name: bad_ig
    exit_when: { kind: graph_complete }
    next: b
  - id: b
    terminal: true
inner_graphs:
  bad_ig:
    nodes:
      - id: n1
        kind: acp_prompt
        template_file: "../../etc/passwd"
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("template_file") && p.error.contains("..")),
            "expected '..' traversal rejection in inner graph: {problems:?}"
        );
    }

    #[test]
    fn accept_valid_relative_template_file_paths() {
        let yaml = r#"
preset:
  id: valid-paths
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "prompts/system.md"
    next: b
  - id: b
    enter: []
    exit_when: { kind: manual }
    next: c
    context_update:
      op: { kind: append }
      template_file: "prompts/update.md"
  - id: c
    terminal: true
inner_graphs:
  my_ig:
    nodes:
      - id: n1
        kind: acp_prompt
        template_file: "prompts/node.md"
"#;
        let caps = test_capability_registry();
        let result = load_preset_from_str(yaml, &caps);
        assert!(result.is_ok(), "expected valid preset: {result:?}");
    }

    #[test]
    fn filesystem_preset_rejects_template_file_escaping_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("escape-test");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::create_dir_all(bundle_root.join("prompts")).unwrap();
        std::fs::write(bundle_root.join("prompts/good.md"), "hello").unwrap();
        let outside = tmp.path().join("outside-secret.md");
        std::fs::write(&outside, "secret").unwrap();

        let yaml = r#"
preset:
  id: escape-test
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "../outside-secret.md"
    next: b
  - id: b
    terminal: true
"#;
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();
        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems.iter().any(|p| p.error.contains("..")),
            "expected '..' structural rejection (load_preset_from_str catches this): {problems:?}"
        );
    }

    #[test]
    fn reject_template_file_null_byte() {
        assert!(assert_template_file_safe("prompts/bad\0file.md").is_err());
    }

    #[test]
    fn reject_template_file_control_char() {
        assert!(assert_template_file_safe("prompts/bad\x01file.md").is_err());
    }

    #[test]
    fn reject_template_file_dotdot_sibling_dir() {
        let yaml = r#"
preset:
  id: dotdot-sibling
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
    context_update:
      op: { kind: append }
      template_file: "prompts/../secret"
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("template_file") && p.error.contains("..")),
            "expected '..' traversal rejection via sibling dir: {problems:?}"
        );
    }

    #[test]
    fn reject_template_file_dotdot_in_initial_action() {
        let yaml = r#"
preset:
  id: traversal-init
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
  initial_action:
    kind: seed_expansion
    capability: context.summarize
    template_file: "../../etc/passwd"
    payload_kind: text
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("initial_action") && p.error.contains("..")),
            "expected '..' traversal rejection in initial_action: {problems:?}"
        );
    }

    #[test]
    fn reject_oversized_yaml() {
        let base = "preset:\n  id: big\n  version: 1\n  kind: creator\n  description: \"";
        let suffix = "\"\n  requires_capabilities: []\n  initial: a\n  terminal: b\nstates:\n  - id: a\n    enter: []\n    exit_when: { kind: manual }\n    next: b\n  - id: b\n    terminal: true\n";
        let padding_len = DEFAULT_MAX_YAML_SIZE + 1 - base.len() - suffix.len();
        let yaml = format!("{base}{}{suffix}", "x".repeat(padding_len));

        let caps = test_capability_registry();
        let err = load_preset_from_str_with_limits(
            &yaml,
            &caps,
            DEFAULT_MAX_YAML_SIZE,
            DEFAULT_MAX_YAML_DEPTH,
        )
        .unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlSizeExceeded { actual, limit } if *actual > *limit),
            "expected YamlSizeExceeded error: {err:?}"
        );
        let msg = format!("{err}");
        assert!(msg.contains("bytes"), "error should mention bytes: {msg}");
        assert!(
            msg.contains("Simplify"),
            "error should suggest simplification: {msg}"
        );
    }

    #[test]
    fn reject_deeply_nested_yaml() {
        use std::fmt::Write as _;

        let mut yaml = String::from("root:\n");
        for i in 1..=15 {
            let indent = "  ".repeat(i);
            writeln!(yaml, "{indent}level{i}:").expect("writing to String should not fail");
        }
        yaml.push_str("preset:\n  id: deep\n  version: 1\n  kind: creator\n  description: test\n  requires_capabilities: []\n  initial: a\n  terminal: b\nstates:\n  - id: a\n    enter: []\n    exit_when: { kind: manual }\n    next: b\n  - id: b\n    terminal: true\n");

        let caps = test_capability_registry();
        let err = load_preset_from_str_with_limits(
            &yaml,
            &caps,
            DEFAULT_MAX_YAML_SIZE,
            DEFAULT_MAX_YAML_DEPTH,
        )
        .unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlDepthExceeded { actual, limit } if *actual > *limit),
            "expected YamlDepthExceeded error: {err:?}"
        );
        let msg = format!("{err}");
        assert!(
            msg.contains("Flatten"),
            "error should suggest flattening: {msg}"
        );
    }

    #[test]
    fn normal_yaml_passes_size_and_depth_limits() {
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(minimal_valid_yaml(), &caps);
        assert!(loaded.is_ok(), "normal preset should load: {loaded:?}");
    }

    /// Oversize input must be rejected before YAML parsing, so invalid YAML
    /// still reports the size error rather than a parse error.
    #[test]
    fn oversize_rejected_before_yaml_parse() {
        let caps = test_capability_registry();
        let invalid_yaml = "a: [".repeat(20);
        let err =
            load_preset_from_str_with_limits(&invalid_yaml, &caps, 10, DEFAULT_MAX_YAML_DEPTH)
                .unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlSizeExceeded { actual, limit } if *actual == invalid_yaml.len() && *limit == 10),
            "expected YamlSizeExceeded before parse: {err:?}"
        );
        assert!(
            format!("{err}").contains("limit is 10 bytes"),
            "public size message must be unchanged: {err}"
        );
    }

    /// Bundle entry point must enforce the default size bound before parsing.
    #[test]
    fn load_preset_bundle_rejects_oversize_before_yaml_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("oversize-bundle");
        std::fs::create_dir_all(&bundle_root).unwrap();
        let invalid_yaml = "a: [".repeat(DEFAULT_MAX_YAML_SIZE / 3 + 1);
        assert!(invalid_yaml.len() > DEFAULT_MAX_YAML_SIZE);
        std::fs::write(bundle_root.join("preset.yaml"), &invalid_yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlSizeExceeded { actual, limit } if *actual > *limit && *limit == DEFAULT_MAX_YAML_SIZE),
            "expected YamlSizeExceeded from bundle path: {err:?}"
        );
        assert!(format!("{err}").contains("Simplify"));
    }

    /// Bundle entry point must reject over-deep documents before typed
    /// `PresetManifest` deserialization. The fixture has a matching bundle ID
    /// and a known wrong-typed field (`preset.version`), so typed-first
    /// ordering yields `YamlParse` while the guard yields `YamlDepthExceeded`.
    #[test]
    fn load_preset_bundle_rejects_overdeep_before_typed_parse() {
        use std::fmt::Write as _;

        let mut yaml = String::from("root:\n");
        for i in 1..=15 {
            let indent = "  ".repeat(i);
            writeln!(yaml, "{indent}level{i}:").expect("writing to String should not fail");
        }
        yaml.push_str(
            r#"preset:
  id: deep-bundle
  version: not-a-number
  kind: creator
  description: deep
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#,
        );

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("deep-bundle");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlDepthExceeded { actual, limit } if *actual > *limit && *limit == DEFAULT_MAX_YAML_DEPTH),
            "expected YamlDepthExceeded before typed parse: {err:?}"
        );
        assert!(
            format!("{err}").contains("Flatten"),
            "public depth message must be unchanged: {err}"
        );
    }

    /// The source pass coerces an unquoted integer into a string field while
    /// the strict value pass rejects it, so the bundle reports a structured
    /// problem naming the field instead of loading.
    #[test]
    fn load_preset_bundle_rejects_scalar_in_string_field() {
        let yaml = r#"preset:
  id: scalar-description
  version: 1
  kind: creator
  description: 42
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;

        assert!(
            serde_yaml::from_str::<PresetManifest>(yaml).is_ok(),
            "source pass is expected to coerce the unquoted integer"
        );
        let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        assert!(
            serde_yaml::from_value::<PresetManifest>(value).is_err(),
            "strict value pass is expected to reject the integer"
        );

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("scalar-description");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::Validation { .. }),
            "expected a structured problem for the strict-only rejection: {err:?}"
        );
        let problems = err.problems();
        assert_eq!(problems.len(), 1, "expected one problem: {problems:?}");
        assert_eq!(problems[0].path, "preset.description");
        assert!(
            problems[0].error.contains("expected a string"),
            "problem must keep the strict type error: {}",
            problems[0].error
        );
    }

    /// The real `(Ok strict, Err source)` trigger: an explicit null for a `Vec`
    /// field. The value pass defaults it; the source pass rejects it with a
    /// field path and line/column, which the bundle returns.
    #[test]
    fn load_preset_bundle_rejects_null_vec_field_with_location() {
        let yaml = r#"preset:
  id: null-caps
  version: 1
  kind: creator
  description: null caps
  requires_capabilities: null
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;

        let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        assert!(
            serde_yaml::from_value::<PresetManifest>(value).is_ok(),
            "strict value pass is expected to accept the explicit null"
        );
        assert!(
            serde_yaml::from_str::<PresetManifest>(yaml).is_err(),
            "source pass is expected to reject the explicit null"
        );

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("null-caps");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlParse(_)),
            "explicit null for a Vec field must be rejected: {err:?}"
        );
        let msg = format!("{err}");
        assert!(
            msg.contains("requires_capabilities"),
            "source error must name the field: {msg}"
        );
        assert!(
            msg.contains("at line") && msg.contains("column"),
            "source error must carry the location: {msg}"
        );
    }

    /// Duplicate mapping keys never reach the acceptance arms: the guard's
    /// `Value` parse rejects them first, so the bundle still reports the
    /// duplicate with its source location.
    #[test]
    fn load_preset_bundle_rejects_duplicate_description_with_location() {
        let yaml = r#"preset:
  id: dup-description
  version: 1
  kind: creator
  description: first
  description: second
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;

        assert!(
            serde_yaml::from_str::<serde_yaml::Value>(yaml).is_err(),
            "the guarded Value parse is expected to reject duplicate keys"
        );
        assert!(
            serde_yaml::from_str::<PresetManifest>(yaml).is_err(),
            "the source pass is expected to reject duplicate keys"
        );

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("dup-description");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlParse(_)),
            "duplicate mapping keys must be rejected: {err:?}"
        );
        let msg = format!("{err}");
        assert!(
            msg.contains("duplicate") && msg.contains("line"),
            "duplicate rejection must carry its location: {msg}"
        );
    }

    /// When the strict pass rejects but the source pass succeeds, A3
    /// diagnostics (ID vs directory) take precedence over the schema error.
    #[test]
    fn load_preset_bundle_prefers_id_mismatch_over_scalar_description() {
        let yaml = r#"preset:
  id: scalar-description
  version: 1
  kind: creator
  description: 42
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("other-dir");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("does not match bundle directory name")),
            "expected structured ID mismatch from A3: {problems:?}"
        );
    }

    /// In-limit bundles must keep the source-backed typed error: the field path
    /// and line/column of a schema mismatch stay in the public message.
    #[test]
    fn load_preset_bundle_type_error_keeps_source_location() {
        let yaml = r#"preset:
  id: bad-version
  version: not-a-number
  kind: creator
  description: bad version
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;

        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("bad-version");
        std::fs::create_dir_all(&bundle_root).unwrap();
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        assert!(
            matches!(&err, PresetLoadError::YamlParse(_)),
            "expected YamlParse for an in-limit schema error: {err:?}"
        );
        let msg = format!("{err}");
        assert!(
            msg.contains("preset.version"),
            "typed error must name the field path: {msg}"
        );
        assert!(
            msg.contains("at line") && msg.contains("column"),
            "typed error must carry the source location: {msg}"
        );
    }

    #[test]
    fn yaml_value_depth_flat_scalar_is_1() {
        let val: serde_yaml::Value = serde_yaml::from_str("hello").unwrap();
        assert_eq!(yaml_value_depth(&val), 1);
    }

    #[test]
    fn yaml_value_depth_nested_mapping() {
        let val: serde_yaml::Value = serde_yaml::from_str("a:\n  b:\n    c: 1").unwrap();
        assert_eq!(yaml_value_depth(&val), 4);
    }

    #[test]
    fn yaml_value_depth_sequence() {
        let val: serde_yaml::Value = serde_yaml::from_str("- a:\n    - b").unwrap();
        assert!(yaml_value_depth(&val) >= 3);
    }

    #[test]
    fn load_preset_from_str_with_limits_allows_higher_limits() {
        let yaml = minimal_valid_yaml();
        let caps = test_capability_registry();
        let loaded = load_preset_from_str_with_limits(yaml, &caps, 10 * 1024 * 1024, 50);
        assert!(
            loaded.is_ok(),
            "should pass with generous limits: {loaded:?}"
        );
    }

    #[test]
    fn a3_loader_rejects_missing_template_file_in_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("missing-asset");
        std::fs::create_dir_all(&bundle_root).unwrap();

        let yaml = r"preset:
  id: missing-asset
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: prompts/nonexistent.md
    next: b
  - id: b
    terminal: true
";
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("nonexistent.md") && p.error.contains("does not exist")),
            "expected missing asset error from A3 surface: {problems:?}"
        );
    }

    /// C-001 regression: `load_preset()` must reject a preset that uses `..`
    /// traversal in `system_prompt_file` (role definition). This exercises
    /// the `validate_path_safety()` A3 surface for `prompt/system_prompt` paths.
    #[test]
    fn a3_loader_rejects_dotdot_in_system_prompt_file() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_root = tmp.path().join("traversal-role");
        std::fs::create_dir_all(&bundle_root).unwrap();

        let yaml = r#"preset:
  id: traversal-role
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: b
roles:
  - id: writer
    description: "Primary content writer"
    recommended_skills: [novel-writing-assistant]
    system_prompt_file: "../../etc/passwd"
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
"#;
        std::fs::write(bundle_root.join("preset.yaml"), yaml).unwrap();

        let caps = test_capability_registry();
        let err = load_preset(&bundle_root, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("system_prompt_file") && p.error.contains("..")),
            "expected '..' path safety error from A3 surface on system_prompt_file: {problems:?}"
        );
    }

    fn gonogo_yaml() -> &'static str {
        r#"
preset:
  id: gonogo-test
  version: 1
  kind: creator
  description: test gonogo conditional
  requires_capabilities: []
  run_intents: [work_init]
  initial: judge_state
  terminal: end
states:
  - id: judge_state
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "judge.txt"
    next:
      go: go_state
      nogo: nogo_state
  - id: go_state
    enter: []
    exit_when: { kind: manual }
    next: end
  - id: nogo_state
    enter: []
    exit_when: { kind: manual }
    next: end
  - id: end
    terminal: true
"#
    }

    #[test]
    fn gonogo_next_loads_successfully_on_llm_judge() {
        let caps = test_capability_registry();
        let loaded = load_preset_from_str(gonogo_yaml(), &caps);
        assert!(loaded.is_ok(), "expected valid preset: {loaded:?}");
        let preset = loaded.unwrap();
        assert_eq!(preset.id, "gonogo-test");
    }

    #[test]
    fn reject_gonogo_on_non_llm_judge_state() {
        let yaml = r"
preset:
  id: bad-gonogo
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next:
      go: b
      nogo: c
  - id: b
    enter: []
    exit_when: { kind: manual }
    next: c
  - id: c
    terminal: true
";
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.error.contains("go/nogo") && p.error.contains("llm_judge")),
            "expected 'go/nogo only valid on llm_judge' problem: {problems:?}"
        );
    }

    #[test]
    fn reject_gonogo_with_unknown_go_target() {
        let yaml = r#"
preset:
  id: bad-gonogo-go
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "judge.txt"
    next:
      go: nonexistent
      nogo: c
  - id: c
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("next.go") && p.error.contains("unknown state")),
            "expected 'unknown state' on next.go: {problems:?}"
        );
    }

    #[test]
    fn reject_gonogo_with_unknown_nogo_target() {
        let yaml = r#"
preset:
  id: bad-gonogo-nogo
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
      template_file: "judge.txt"
    next:
      go: c
      nogo: nonexistent
  - id: c
    terminal: true
"#;
        let caps = test_capability_registry();
        let err = load_preset_from_str(yaml, &caps).unwrap_err();
        let problems = err.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.path.contains("next.nogo") && p.error.contains("unknown state")),
            "expected 'unknown state' on next.nogo: {problems:?}"
        );
    }

    #[test]
    fn expression_conditional_still_rejected() {
        let yaml = r#"
preset:
  id: expr-cond
  version: 1
  kind: creator
  description: test
  requires_capabilities: []
  initial: a
  terminal: c
states:
  - id: a
    enter: []
    exit_when:
      kind: llm_judge
    next:
      kind: conditional
      rules:
        - when: "true"
          target: b
      default: c
  - id: b
    enter: []
    exit_when: { kind: manual }
    next: c
  - id: c
    terminal: true
"#;
        let caps = test_capability_registry();
        let result = load_preset_from_str(yaml, &caps);
        assert!(
            result.is_ok(),
            "V1.56 P2: expression conditional should be accepted; got: {result:?}"
        );
    }

    #[test]
    fn warn_unknown_top_level_keys_detects_misplaced_gates() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct CaptureLayer {
            messages: Arc<Mutex<Vec<String>>>,
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _ctx: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if event.metadata().level() == &tracing::Level::WARN {
                    let mut visitor = CaptureVisitor(String::new());
                    event.record(&mut visitor);
                    let mut msgs = self.messages.lock().unwrap();
                    msgs.push(visitor.0);
                }
            }
        }
        struct CaptureVisitor(String);
        impl tracing::field::Visit for CaptureVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={:?} ", field.name(), value);
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={} ", field.name(), value);
            }
        }

        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let layer = CaptureLayer {
            messages: captured.clone(),
        };
        let subscriber =
            <tracing_subscriber::Registry as tracing_subscriber::layer::SubscriberExt>::with(
                tracing_subscriber::registry::Registry::default(),
                layer,
            );

        tracing::subscriber::with_default(subscriber, || {
            let yaml = r"
preset:
  id: stray-keys-test
  version: 1
  kind: creator
  description: test
  initial: start
  terminal: done
states:
  - id: start
    next: done
  - id: done
    terminal: true
gates:
  - kind: file_exists
    path: Works/{{work_ref}}/README.md
";
            let caps = test_capability_registry();
            let loaded = load_preset_from_str(yaml, &caps).unwrap();
            assert_eq!(loaded.id, "stray-keys-test");

            let yaml_value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
            super::warn_unknown_top_level_keys(&yaml_value);
        });

        {
            let messages = captured.lock().unwrap();
            assert!(
                messages.iter().any(|m| m.contains("gates")),
                "expected tracing::warn! mentioning 'gates', got: {messages:?}"
            );
            drop(messages);
        }
    }

    /// A bundle whose single role prompt is `asset`, a `prompts/…` relative path.
    #[cfg(unix)]
    fn role_prompt_bundle_with(
        asset: &str,
    ) -> (tempfile::TempDir, std::path::PathBuf, PresetManifest) {
        let tmp = tempfile::tempdir().unwrap();
        let bundle = tmp.path().join("swapped");
        std::fs::create_dir_all(bundle.join("prompts")).unwrap();
        std::fs::write(bundle.join(asset), "in bundle").unwrap();
        let manifest: PresetManifest = serde_yaml::from_str(&format!(
            r"
preset:
  id: swapped
  version: 1
  kind: creator
  description: swapped asset
  initial: a
  terminal: b
states:
  - id: a
    exit_when: {{ kind: manual }}
    next: b
  - id: b
    terminal: true
roles:
  - id: writer
    description: Writer
    system_prompt_file: {asset}
"
        ))
        .unwrap();
        (tmp, bundle, manifest)
    }

    #[cfg(unix)]
    fn role_prompt_bundle() -> (tempfile::TempDir, std::path::PathBuf, PresetManifest) {
        role_prompt_bundle_with("prompts/writer.md")
    }

    /// An in-bundle symlink is an ordinary bundle layout: the read follows it —
    /// exactly as `validate_assets_in_bundle` accepts it — and hands back the
    /// linked target's bytes. The link here is relative, which every arm resolves
    /// inside the root; an absolute in-bundle target takes the same verdict (see
    /// `identity_read_accepts_an_absolute_in_bundle_symlink`), while an absolute
    /// target outside the root is refused.
    #[test]
    #[cfg(unix)]
    fn identity_read_accepts_an_in_bundle_symlink() {
        use crate::workflow_ir::AssetSource as _;

        let (_tmp, bundle, manifest) = role_prompt_bundle();
        std::fs::write(bundle.join("prompts/real.md"), "linked bytes").unwrap();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::os::unix::fs::symlink("real.md", bundle.join("prompts/writer.md")).unwrap();
        assert_eq!(
            crate::validation::validate_assets_in_bundle(&manifest, &bundle)
                .errors()
                .count(),
            0
        );

        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();
        assert_eq!(
            source.read_asset("prompts/writer.md").unwrap().unwrap(),
            b"linked bytes"
        );
        preset_source_identity(&manifest, Some(&bundle), None).unwrap();
    }

    /// An absolute link target that resolves inside the bundle is accepted — the
    /// shape `validate_assets_in_bundle` accepts. macOS (`F_GETPATH`) and Windows
    /// (`GetFinalPathNameByHandleW`) judge it natively by the descriptor's own
    /// path; on Linux the kernel's `BENEATH` declines absolute targets with
    /// `EXDEV`, so `BundleRoot::read` takes the descriptor-path route
    /// (`/proc/self/fd` plus the `st_nlink` rule) and reaches the same verdict.
    /// An absolute target outside the root is refused on every arm. This host
    /// exercises the macOS arm.
    #[test]
    #[cfg(unix)]
    fn identity_read_accepts_an_absolute_in_bundle_symlink() {
        use crate::workflow_ir::AssetSource as _;

        let (_tmp, bundle, manifest) = role_prompt_bundle();
        std::fs::write(bundle.join("prompts/real.md"), "linked bytes").unwrap();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::os::unix::fs::symlink(
            bundle.join("prompts/real.md"),
            bundle.join("prompts/writer.md"),
        )
        .unwrap();
        assert_eq!(
            crate::validation::validate_assets_in_bundle(&manifest, &bundle)
                .errors()
                .count(),
            0
        );

        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();
        assert_eq!(
            source.read_asset("prompts/writer.md").unwrap().unwrap(),
            b"linked bytes"
        );
        preset_source_identity(&manifest, Some(&bundle), None).unwrap();
    }

    /// A root removed after it was opened has no directory entry left, so its old
    /// path may name another directory: the identity step refuses instead of
    /// recording it.
    #[test]
    #[cfg(unix)]
    fn identity_refuses_a_bundle_root_removed_after_open() {
        let (_tmp, bundle, _manifest) = role_prompt_bundle();
        let root = crate::bundle_root::BundleRoot::open(&bundle).unwrap();

        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::fs::remove_dir(bundle.join("prompts")).unwrap();
        std::fs::remove_dir(&bundle).unwrap();

        let error = root.path().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(
            error.to_string().contains("bundle root"),
            "unexpected refusal: {error}"
        );
    }

    /// macOS proves containment by descriptor ancestry: the walk from the
    /// asset's containing directory reaches the root's `(st_dev, st_ino)` via
    /// real `..` links, and the reopened leaf carries the same identity.
    #[test]
    #[cfg(target_os = "macos")]
    fn macos_ancestry_walk_accepts_an_in_bundle_link() {
        use crate::workflow_ir::AssetSource as _;

        let (_tmp, bundle, _manifest) = role_prompt_bundle();
        std::fs::write(bundle.join("prompts/real.md"), "linked bytes").unwrap();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::os::unix::fs::symlink("real.md", bundle.join("prompts/writer.md")).unwrap();

        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();
        assert_eq!(
            source.read_asset("prompts/writer.md").unwrap().unwrap(),
            b"linked bytes"
        );
    }

    /// A link that leaves the bundle is refused by the ancestry walk, not by a
    /// path comparison: the diagnostic names the descriptor ancestry.
    #[test]
    #[cfg(target_os = "macos")]
    fn macos_ancestry_walk_refuses_an_outside_link() {
        use crate::workflow_ir::AssetSource as _;

        let (tmp, bundle, _manifest) = role_prompt_bundle();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("writer.md"), "outside bytes").unwrap();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::os::unix::fs::symlink(outside.join("writer.md"), bundle.join("prompts/writer.md"))
            .unwrap();

        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();
        let error = source.read_asset("prompts/writer.md").unwrap_err();
        assert!(
            error.to_string().contains("descriptor ancestry"),
            "expected the ancestry refusal, got: {error}"
        );
    }

    /// A file whose own name ends with the procfs deletion marker is an ordinary
    /// bundle asset: deletion is decided from the descriptor's link count, never
    /// from the shape of its name.
    #[test]
    #[cfg(unix)]
    fn asset_named_like_a_deleted_proc_link_is_accepted() {
        use crate::workflow_ir::AssetSource as _;

        let asset = "prompts/note (deleted)";
        let (_tmp, bundle, manifest) = role_prompt_bundle_with(asset);
        assert_eq!(
            crate::validation::validate_assets_in_bundle(&manifest, &bundle)
                .errors()
                .count(),
            0
        );

        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();
        assert_eq!(source.read_asset(asset).unwrap().unwrap(), b"in bundle");
        preset_source_identity(&manifest, Some(&bundle), None).unwrap();
    }

    /// A link that leaves the bundle is refused, and what is judged is the
    /// descriptor the open captured: the deterministic form of the check/read
    /// race is this hand-placed link, and whichever object the open captures is
    /// either under the root (its own bytes are what the read returns) or
    /// refused here — never bytes from outside.
    #[test]
    #[cfg(unix)]
    fn identity_read_refuses_an_asset_swapped_for_an_escaping_symlink() {
        let (tmp, bundle, manifest) = role_prompt_bundle();
        assert_eq!(
            crate::validation::validate_assets_in_bundle(&manifest, &bundle)
                .errors()
                .count(),
            0
        );

        let outside = tmp.path().join("outside.md");
        std::fs::write(&outside, "outside bytes").unwrap();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();
        std::os::unix::fs::symlink(&outside, bundle.join("prompts/writer.md")).unwrap();

        let error = preset_source_identity(&manifest, Some(&bundle), None).unwrap_err();
        assert!(
            error
                .problems()
                .iter()
                .any(|problem| problem.error.contains("outside the bundle sandbox")),
            "expected a sandbox refusal, got: {:?}",
            error.problems()
        );
    }

    /// A missing asset keeps its real IO error: the sandbox text is reserved for
    /// a descriptor that genuinely resolves outside the root.
    #[test]
    #[cfg(unix)]
    fn identity_read_reports_a_missing_asset_as_io() {
        let (_tmp, bundle, manifest) = role_prompt_bundle();
        std::fs::remove_file(bundle.join("prompts/writer.md")).unwrap();

        let error = preset_source_identity(&manifest, Some(&bundle), None).unwrap_err();
        let problems = error.problems();
        assert!(
            problems
                .iter()
                .any(|problem| problem.error.contains("failed to read referenced asset")),
            "expected the read failure to surface, got: {problems:?}"
        );
        assert!(
            !problems
                .iter()
                .any(|problem| problem.error.contains("outside the bundle sandbox")),
            "a missing asset is not a sandbox escape: {problems:?}"
        );
    }

    /// A FIFO in an asset's place is refused from the descriptor, and the open
    /// must not wait for a writer: `O_NONBLOCK` is what keeps this from hanging.
    /// The timeout turns a regression into a fast failure instead of a hung run.
    #[test]
    #[cfg(unix)]
    fn fifo_asset_is_refused_without_blocking() {
        let (_tmp, bundle, _manifest) = role_prompt_bundle();
        let fifo = bundle.join("prompts/writer.md");
        std::fs::remove_file(&fifo).unwrap();
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();

        let root = crate::bundle_root::BundleRoot::open(&bundle).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            sender.send(root.read("prompts/writer.md")).ok();
        });
        let error = receiver
            .recv_timeout(std::time::Duration::from_secs(8))
            .expect("a FIFO asset must not block the read")
            .expect_err("a FIFO is not a readable asset");
        assert!(
            error.to_string().contains("not a regular file"),
            "unexpected refusal: {error}"
        );
    }

    /// A bundle root that is only searchable still imports: resolution needs
    /// execute permission on each component, never a directory listing. The
    /// `0111` modes leave the owner without read (a `0711` fixture would keep it
    /// and prove nothing); `O_PATH` on Linux and `O_SEARCH` on macOS open such a
    /// root, `openat`/`openat2` from it resolves, and the asset itself is `0644`.
    #[test]
    #[cfg(unix)]
    fn import_accepts_a_search_only_bundle_root() {
        use crate::workflow_ir::AssetSource as _;
        use std::os::unix::fs::PermissionsExt as _;

        let (_tmp, bundle, manifest) = role_prompt_bundle();
        let prompts = bundle.join("prompts");
        std::fs::set_permissions(&bundle, std::fs::Permissions::from_mode(0o111)).unwrap();
        std::fs::set_permissions(&prompts, std::fs::Permissions::from_mode(0o111)).unwrap();
        std::fs::set_permissions(
            prompts.join("writer.md"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();

        let read = crate::workflow_ir::FsAssetSource::new(&bundle)
            .unwrap()
            .read_asset("prompts/writer.md");
        // Restore before asserting so the temporary tree stays removable.
        std::fs::set_permissions(&bundle, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&prompts, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(read.unwrap().unwrap(), b"in bundle");
        preset_source_identity(&manifest, Some(&bundle), None).unwrap();
    }

    /// The read boundary is the opened root directory, not the pathname: a
    /// bundle path replaced after the root is opened must never yield the
    /// replacement's bytes.
    #[test]
    #[cfg(unix)]
    fn asset_read_keeps_the_opened_root_when_the_bundle_path_is_replaced() {
        use crate::workflow_ir::AssetSource as _;

        let (tmp, bundle, _manifest) = role_prompt_bundle();
        let source = crate::workflow_ir::FsAssetSource::new(&bundle).unwrap();

        let replacement = tmp.path().join("replacement");
        std::fs::create_dir_all(replacement.join("prompts")).unwrap();
        std::fs::write(replacement.join("prompts/writer.md"), "replacement bytes").unwrap();

        let moved = tmp.path().join("swapped-original");
        std::fs::rename(&bundle, &moved).unwrap();
        std::os::unix::fs::symlink(&replacement, &bundle).unwrap();

        assert_eq!(
            source.read_asset("prompts/writer.md").unwrap().unwrap(),
            b"in bundle",
            "the read must follow the opened root, not the replacement path"
        );
    }
}

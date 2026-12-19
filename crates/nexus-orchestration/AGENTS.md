# nexus-orchestration AGENTS.md

## Embedded Presets

Presets (implemented in `crates/nexus-preset/`) are orchestration strategies — state machines with transitions, prompt templates, and capability bindings — compiled into the binary at build time via `include_dir!` (`crates/nexus-preset/src/lib.rs`). Any subdirectory under `crates/nexus-preset/embedded-presets/` containing a `preset.yaml` is automatically discovered. No Rust code changes needed to add a preset.

## Validation Rules (`crates/nexus-preset/src/loader.rs`)

The loader enforces these constraints at load time:

- All `requires_capabilities` must exist in the `CapabilityRegistry`
- `initial` and `terminal` must reference valid `states[].id` values
- `next` must reference a valid state ID (legacy `kind: conditional` and `branches` forms are accepted and target-validated)
- Terminal states cannot have `next`
- Inner graphs must be cycle-free
- Inner graph `depends_on` must reference valid node IDs within the same graph
- Context update hooks only allow `append` and `struct_merge` ops (`replace`/`struct_remove` rejected)
- Source hash is computed via blake3 of raw YAML content (identity across restarts)

## User-Installed Presets

User-installed presets are fully supported. The composable search order (highest priority first):

1. **User presets** — `~/.nexus42/presets/<id>/` — overrides embedded presets with same ID
2. **System presets** — `~/.nexus42/presets/_system/<id>/` — qualified as `_system.<id>`
3. **Embedded presets** — compiled into the binary at build time

### Preset Resolution

`resolve_preset()` (`crates/nexus-preset/src/lib.rs`) implements the composable search order:
- `scan_user_presets()` (`crates/nexus-preset/src/user_preset_dir.rs`) discovers and loads user presets from `~/.nexus42/presets/`
- `find_user_preset()` (same file) provides O(1) lookup via a `HashMap` index built at scan time
- Cache invalidation is based on file modification time (mtime) — `is_scan_cache_fresh()` (same file)

### YAML Hardening (`crates/nexus-preset/src/loader.rs`)

`load_preset_from_str_with_limits()` enforces:
- Maximum file size (default 1 MiB, `DEFAULT_MAX_YAML_SIZE`)
- Maximum nesting depth (default 10, `DEFAULT_MAX_YAML_DEPTH`)
- Violations produce `PresetLoadError::YamlSizeExceeded` / `PresetLoadError::YamlDepthExceeded`

### Validation Surfaces

Preset validation is available locally through the hidden top-level `preset` group: `nexus42 preset validate <path>` (`apps/nexus42/src/commands/preset/mod.rs`, hidden from root `--help` — same posture as `capability`/`ops`, `docs/specs/cli/cli-spec.md` §6.3A). It is also available through the Daemon API (`POST /v1/daemon/presets:validate`, `apps/nexus-service/src/presets.ts`) and through the `nexus-preset` loader/validation tests (also exercised by `nexus-orchestration` tests).

The validation path should check a preset YAML/bundle for:
- Valid YAML syntax
- Size and depth limit compliance
- Structural correctness (required fields, valid state references)

## Design Reference

Full design: `docs/specs/orchestration/orchestration-engine.md` (sections 7–8 cover presets, loader, validation).

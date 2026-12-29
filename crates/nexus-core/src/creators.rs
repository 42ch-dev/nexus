//! Creator identity family (list/create/status/patch/use/logout) owned by
//! `CoreHomeService` (v1.190 P2-T1).
//!
//! Extracted from the daemon `creators` HTTP handlers: profile-membership
//! SSOT scanning (`<nexus_home>/creators/<id>/`), the creator identity cache
//! and credential auth store, the workspace `creators` SQL enrichment, and
//! the active-creator selection write. The daemon handlers keep only
//! auth/DTO/status translation, so HTTP status and response envelopes are
//! unchanged (responses now come from the generated creator DTOs, the single
//! schema-derived shape).
//!
//! Home-level operations hold no workspace pool; the workspace `creators`
//! table is touched through a transient pool on the resolved active
//! workspace state DB only where the daemon used its attached pool
//! (list backfill, create insert, patch upsert).

use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nexus_contracts::generated::daemon_api::creators::{
    active_creator_response::ActiveCreatorResponse,
    list_creators_query::ListCreatorsQuery,
    list_creators_response::{ListCreatorsResponse, NexusCreatorInfo, NexusPaginationInfo},
    logout_response::LogoutResponse,
    set_active_creator_request::SetActiveCreatorRequest,
    set_active_creator_response::SetActiveCreatorResponse,
};
use nexus_contracts::{CreatorDetail, CreatorDetailHolderEntryId};
use nexus_creator::generate_local_id;
use nexus_home_layout::active_context::{read_active_creator_id, try_resolve_state_db_path};
use nexus_home_layout::validate_creator_id_safe;

use crate::config_lock::with_config_lock;
use crate::error::{db_err, CoreError, CoreResult};
use crate::home::CoreHomeService;
use sqlx::Row;

/// Maximum creator display name length accepted by this family — parity with
/// the daemon handler rule (char count, so CJK / emoji count once).
pub const MAX_DISPLAY_NAME_CHARS: usize = 256;

/// Wire-internal code carriers this family re-sends verbatim at the adapter.
///
/// The daemon handler built `Internal { code, message }` envelopes for cache,
/// config and profile-home failures, so the core carries
/// `"{CODE}: {message}"` categories and the adapter matches each prefix
/// exactly (the `database_error:` convention from P2-T0).
pub const CREATOR_INTERNAL_CODES: &[&str] = &[
    "CONFIG_READ_ERROR",
    "CONFIG_PARSE_ERROR",
    "CONFIG_SERIALIZE_ERROR",
    "CONFIG_WRITE_ERROR",
    "CONFIG_ERROR",
    "CACHE_READ_ERROR",
    "CACHE_PARSE_ERROR",
    "CACHE_DIR_ERROR",
    "CACHE_SERIALIZE_ERROR",
    "CACHE_WRITE_ERROR",
    "CACHE_FORMAT_ERROR",
    "PROFILE_HOME_ERROR",
    "CREATOR_ID_GENERATION_ERROR",
];

fn internal(code: &str, message: impl std::fmt::Display) -> CoreError {
    CoreError::Internal {
        category: format!("{code}: {message}"),
    }
}

/// Report a failed compensation delete without swallowing either failure: the
/// category names the original cache failure, the orphaned creator id and the
/// delete failure.
fn compensation_delete_failure(
    cache_failure: &CoreError,
    creator_id: &str,
    delete_failure: impl std::fmt::Display,
) -> CoreError {
    internal(
        "CACHE_WRITE_ERROR",
        format!(
            "{cache_failure}; compensation delete failed for creator {creator_id}: {delete_failure}"
        ),
    )
}

impl CoreHomeService {
    /// List the registered creator Profiles (membership SSOT: directories
    /// under `<nexus_home>/creators/<id>/`), enriched with display metadata
    /// from the active workspace `creators` SQL rows and the identity cache.
    /// Orphan SQL/cache rows stay invisible until a matching Profile home
    /// exists on disk.
    ///
    /// # Errors
    /// Returns [`CoreError::AuthRequired`] when the config snapshot cannot
    /// be read, the mapped internal carriers when the identity cache or the
    /// workspace enrichment fails, and [`CoreError::Uninitialized`] when the
    /// SQL enrichment path cannot resolve its store.
    ///
    /// # Panics
    ///
    /// Panics only if the builder produces a pagination payload that violates
    /// its own invariants (`limit` is clamped to 1..=250 and every optional
    /// field is set here), which cannot happen for this call site.
    pub async fn list_creators(
        &self,
        query: ListCreatorsQuery,
    ) -> CoreResult<ListCreatorsResponse> {
        let limit = usize::try_from(query.limit.unwrap_or(50).clamp(1, 250)).unwrap_or(250);

        let ssot_ids = list_profile_ids_ssot(&self.nexus_home);

        let identity_cache = load_identity_cache(&self.nexus_home);
        let mut sql_by_id: HashMap<String, NexusCreatorInfo> = HashMap::new();
        if let Some(db_path) = self.active_workspace_db_path() {
            let pool = nexus_local_db::init_pool(&db_path)
                .await
                .map_err(crate::error::local_db_err)?;
            let rows = sql_creator_rows(&pool).await;
            match rows {
                Ok(rows) => {
                    for row in rows {
                        sql_by_id.insert(row.creator_id.clone(), row);
                    }
                    for creator_id in &ssot_ids {
                        if sql_by_id.contains_key(creator_id) {
                            continue;
                        }
                        let enriched = enrich_profile(creator_id, &sql_by_id, &identity_cache);
                        if let Err(err) =
                            upsert_creator_display_name(&pool, creator_id, &enriched.display_name)
                                .await
                        {
                            pool.close().await;
                            return Err(err);
                        }
                        sql_by_id.insert(creator_id.clone(), enriched);
                    }
                }
                Err(err) => {
                    pool.close().await;
                    return Err(err);
                }
            }
            pool.close().await;
        }

        let mut items: Vec<NexusCreatorInfo> = ssot_ids
            .iter()
            .map(|id| enrich_profile(id, &sql_by_id, &identity_cache))
            .collect();
        items.sort_by(|a, b| {
            b.cached_at
                .as_deref()
                .cmp(&a.cached_at.as_deref())
                .then_with(|| a.creator_id.cmp(&b.creator_id))
        });

        if let Some(ref cursor) = query.cursor {
            let pos = items.iter().position(|i| &i.creator_id == cursor);
            if let Some(idx) = pos {
                items = items.split_off(idx + 1);
            }
        }

        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|i| i.creator_id.clone())
        } else {
            None
        };

        let pagination: NexusPaginationInfo = NexusPaginationInfo::builder()
            .limit(i64::try_from(limit).unwrap_or(i64::MAX))
            .has_more(next_cursor.is_some())
            .next_cursor(next_cursor)
            .try_into()
            .expect("core pagination info is wire-valid");
        Ok(ListCreatorsResponse::builder()
            .items(items)
            .pagination(pagination)
            .try_into()
            .expect("core creator list is wire-valid"))
    }

    /// Create a new local creator profile: validate the display name, mint a
    /// `ctr_local…` id, materialize the membership-SSOT Profile home and
    /// return the detail-shaped result. The workspace `creators` row is an
    /// enrichment written into the selected workspace store; a home with no
    /// selected workspace (the first-run shell) has none yet, and the row is
    /// materialized by the first workspace selection.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for an empty/over-long display name
    /// and the mapped internal carriers when the Profile home or the row
    /// materialization fails.
    pub async fn create_creator(&self, display_name: String) -> CoreResult<CreatorDetail> {
        let display_name = validated_display_name(&display_name)?;

        let creator_id = generate_local_id();
        validate_creator_id_safe(&creator_id).map_err(|reason| CoreError::Internal {
            category: format!("CREATOR_ID_GENERATION_ERROR: {reason}"),
        })?;

        // A home with no selected workspace has no workspace store to carry the
        // creator's enrichment row: register the identity metadata first (the
        // `register_creator` carrier), so a name collision refuses before any
        // Profile home exists.
        let workspace_db = self.active_workspace_db_path();
        if workspace_db.is_none() {
            self.persist_creator_identity(&creator_id, &display_name)
                .await?;
        }
        ensure_profile_home_ssot(&self.nexus_home, &creator_id)?;

        let holder_entry_id = match workspace_db {
            Some(db_path) => {
                let pool = nexus_local_db::init_pool(&db_path)
                    .await
                    .map_err(crate::error::local_db_err)?;
                let materialized =
                    nexus_local_db::ensure_creator_row(&pool, &creator_id, &display_name)
                        .await
                        .map_err(crate::error::local_db_err);
                let holder = match materialized {
                    Ok(()) => nexus_local_db::require_creator_holder(&pool, &creator_id)
                        .await
                        .map_err(crate::error::local_db_err),
                    Err(err) => Err(err),
                };
                pool.close().await;
                Some(holder_projection(holder?))
            }
            None => None,
        };

        Ok(CreatorDetail {
            creator_id,
            holder_entry_id,
            handle: None,
            display_name: Some(display_name),
            has_api_key: false,
            has_cached_token: false,
            is_active: false,
        })
    }

    /// Persist a freshly created creator's identity metadata when no workspace
    /// store exists: the global identity row (the `register_creator` carrier,
    /// which `resolved_display_name` reads when a workspace is later selected)
    /// and the enrichment cache `list_creators` reads display names from.
    ///
    /// Contract: the cache preflight refuses a malformed cache before the
    /// identity insert; the insert then cache publication runs after it. A
    /// cache publication failure compensates by deleting the just-inserted
    /// identity so the unique display name stays reusable, and returns the
    /// original cache failure. A compensation failure is reported loudly
    /// naming both failures and the orphaned `creator_id`.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for a display-name collision with an
    /// existing persistent identity, and the mapped storage/internal carriers
    /// when the identity store or cache cannot be written.
    async fn persist_creator_identity(
        &self,
        creator_id: &str,
        display_name: &str,
    ) -> CoreResult<()> {
        std::fs::create_dir_all(&self.nexus_home)
            .map_err(|e| internal("HOME_DIR_CREATE_ERROR", e))?;

        // Preflight refuses a malformed cache before the insert; the insert
        // then cache publication follows, and a publication failure compensates
        // by deleting the inserted identity so the display name stays reusable.
        let cache_path = self.nexus_home.join("creator_identity_cache.json");
        let preflight_path = cache_path.clone();
        tokio::task::spawn_blocking(move || preflight_identity_cache(&preflight_path))
            .await
            .map_err(|join| cache_task_error(&join))??;

        let global_db = self.nexus_home.join("state.db");
        let pool = nexus_local_db::init_pool(&global_db)
            .await
            .map_err(crate::error::local_db_err)?;
        let created_at = chrono::Utc::now().to_rfc3339();
        let inserted = nexus_local_db::create_local_identity(
            &pool,
            creator_id,
            "persistent",
            Some(display_name),
            &created_at,
        )
        .await;
        pool.close().await;
        if let Err(err) = inserted {
            if let nexus_local_db::LocalDbError::Sqlx(sqlx::Error::Database(db_err)) = &err {
                if db_err.is_unique_violation() {
                    return Err(CoreError::InvalidInput {
                        field: "display_name".to_string(),
                        reason: format!(
                            "creator name collision: {display_name} is already used by a persistent identity"
                        ),
                    });
                }
            }
            return Err(crate::error::local_db_err(err));
        }

        let creator_id_owned = creator_id.to_string();
        let display_name_owned = display_name.to_string();
        let published = tokio::task::spawn_blocking(move || {
            update_identity_cache_display_name(
                &cache_path,
                &creator_id_owned,
                Some(&display_name_owned),
            )
        })
        .await
        .map_err(|join| cache_task_error(&join))
        .and_then(|result| result);

        if let Err(cache_failure) = published {
            return Err(self
                .compensate_creator_identity_insert(creator_id, cache_failure)
                .await);
        }
        Ok(())
    }

    /// Compensate a failed cache publication by deleting the identity row the
    /// insert just created. Returns the original cache failure when the row is
    /// gone; otherwise reports both failures and the orphaned creator id.
    async fn compensate_creator_identity_insert(
        &self,
        creator_id: &str,
        cache_failure: CoreError,
    ) -> CoreError {
        let global_db = self.nexus_home.join("state.db");
        let pool = match nexus_local_db::init_pool(&global_db).await {
            Ok(pool) => pool,
            Err(err) => return compensation_delete_failure(&cache_failure, creator_id, err),
        };
        let deleted = nexus_local_db::delete_local_identity(&pool, creator_id).await;
        pool.close().await;
        match deleted {
            Ok(true) => cache_failure,
            Ok(false) => compensation_delete_failure(
                &cache_failure,
                creator_id,
                "no local_identities row was deleted",
            ),
            Err(err) => compensation_delete_failure(&cache_failure, creator_id, err),
        }
    }

    /// Project the status/detail of one creator: identity-cache metadata,
    /// credential presence from the auth store, and active-selection state.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for unsafe or verb-shaped ids.
    pub fn creator_detail(&self, creator_id: &str) -> CoreResult<CreatorDetail> {
        reject_colon_verb_segment(creator_id)?;
        validate_creator_id_safe(creator_id).map_err(|reason| CoreError::InvalidInput {
            field: "creator_id".to_string(),
            reason,
        })?;
        let cache = load_identity_cache(&self.nexus_home);
        let entry = get_identity_entry(&cache, creator_id);
        let auth_store = load_auth_store(&self.nexus_home);
        let active_id = read_active_creator_id(&self.nexus_home);
        Ok(creator_detail_from_parts(
            creator_id,
            entry.as_ref(),
            &auth_store,
            active_id.as_deref(),
        ))
    }

    /// Patch a creator's display name (identity cache + workspace `creators`
    /// row), materializing the membership SSOT when missing.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for unsafe ids or an empty/
    /// over-long display name, [`CoreError::Uninitialized`] when the SQL
    /// upsert cannot resolve its store, and the mapped internal carriers
    /// otherwise.
    pub async fn patch_creator(
        &self,
        creator_id: &str,
        display_name: Option<String>,
    ) -> CoreResult<CreatorDetail> {
        reject_colon_verb_segment(creator_id)?;
        validate_creator_id_safe(creator_id).map_err(|reason| CoreError::InvalidInput {
            field: "creator_id".to_string(),
            reason,
        })?;

        ensure_profile_home_ssot(&self.nexus_home, creator_id)?;

        if let Some(ref display_name) = display_name {
            if display_name.is_empty() {
                return Err(CoreError::InvalidInput {
                    field: "display_name".to_string(),
                    reason: "display_name cannot be empty".to_string(),
                });
            }
            if display_name.chars().count() > MAX_DISPLAY_NAME_CHARS {
                return Err(CoreError::InvalidInput {
                    field: "display_name".to_string(),
                    reason: "display_name must be 256 characters or fewer".to_string(),
                });
            }
        }

        // Preflight the on-disk cache before the SQL write; the shared helper
        // reloads and saves the cache after the SQL upsert.
        let cache_path = self.nexus_home.join("creator_identity_cache.json");
        let preflight_path = cache_path.clone();
        tokio::task::spawn_blocking(move || preflight_identity_cache(&preflight_path))
            .await
            .map_err(|join| cache_task_error(&join))??;

        if let Some(ref display_name) = display_name {
            let db_path = self
                .active_workspace_db_path()
                .ok_or(CoreError::Uninitialized)?;
            let pool = nexus_local_db::init_pool(&db_path)
                .await
                .map_err(crate::error::local_db_err)?;
            let upsert = upsert_creator_display_name(&pool, creator_id, display_name).await;
            if let Err(err) = upsert {
                pool.close().await;
                return Err(err);
            }
            pool.close().await;
        }

        let creator_id_owned = creator_id.to_string();
        tokio::task::spawn_blocking(move || {
            update_identity_cache_display_name(
                &cache_path,
                &creator_id_owned,
                display_name.as_deref(),
            )
        })
        .await
        .map_err(|join| cache_task_error(&join))??;

        let cache = load_identity_cache(&self.nexus_home);
        let entry = get_identity_entry(&cache, creator_id);
        let auth_store = load_auth_store(&self.nexus_home);
        let active_id = read_active_creator_id(&self.nexus_home);
        Ok(creator_detail_from_parts(
            creator_id,
            entry.as_ref(),
            &auth_store,
            active_id.as_deref(),
        ))
    }

    /// Use (activate) a creator: verify it is a known member (auth store or
    /// identity cache), write the active-creator selection and reset its
    /// active workspace slug to `default` so the config stays
    /// self-describing.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for unsafe ids,
    /// [`CoreError::NotFound`] when the creator is unknown, and the mapped
    /// internal carriers when the config write fails.
    pub fn use_creator(
        &self,
        request: SetActiveCreatorRequest,
    ) -> CoreResult<SetActiveCreatorResponse> {
        validate_creator_id_safe(&request.creator_id).map_err(|reason| {
            CoreError::InvalidInput {
                field: "creator_id".to_string(),
                reason,
            }
        })?;

        let auth_store = load_auth_store(&self.nexus_home);
        let cache = load_identity_cache(&self.nexus_home);
        let in_auth = auth_store
            .get("creators")
            .and_then(|c| c.as_object())
            .is_some_and(|obj| obj.contains_key(&request.creator_id));
        let in_cache = get_identity_entry(&cache, &request.creator_id).is_some();
        if !in_auth && !in_cache {
            return Err(CoreError::NotFound {
                resource: format!("Creator {} not found. Register first.", request.creator_id),
            });
        }

        // Profile switch previously *removed* the slug entry and relied on
        // read-path fallback; write `"default"` explicitly so config stays
        // self-describing and older read paths that lack the fallback do not
        // surface AuthRequired.
        with_config_lock(&self.nexus_home, || {
            let mut config = read_cli_config(&self.nexus_home)?;
            apply_active_selection(&mut config, &request.creator_id)?;
            write_cli_config(&self.nexus_home, &config)
        })?;

        Ok(SetActiveCreatorResponse {
            creator_id: request.creator_id,
        })
    }

    /// Project the active creator (id + cached handle/display name).
    ///
    /// # Errors
    /// Returns [`CoreError::NotFound`] when no active creator is selected.
    pub fn active_creator(&self) -> CoreResult<ActiveCreatorResponse> {
        let creator_id =
            read_active_creator_id(&self.nexus_home).ok_or_else(|| CoreError::NotFound {
                resource: "No active creator selected".to_string(),
            })?;
        let cache = load_identity_cache(&self.nexus_home);
        let entry = get_identity_entry(&cache, &creator_id);
        Ok(ActiveCreatorResponse {
            creator_id,
            handle: entry.as_ref().and_then(|e| e.handle.clone()),
            display_name: entry.and_then(|e| e.display_name),
        })
    }

    /// Log a creator out: clear its credentials from the auth store and clear
    /// the active selection when it pointed at this creator.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidInput`] for unsafe ids and the mapped
    /// internal carriers when the auth store or config write fails.
    pub fn logout_creator(&self, creator_id: &str) -> CoreResult<LogoutResponse> {
        if creator_id.is_empty() || creator_id.contains(':') {
            return Err(CoreError::InvalidInput {
                field: "creator_id".to_string(),
                reason: "creator_id must not be empty or contain ':'".to_string(),
            });
        }
        validate_creator_id_safe(creator_id).map_err(|reason| CoreError::InvalidInput {
            field: "creator_id".to_string(),
            reason,
        })?;

        let cleared = clear_creator_credentials(&self.nexus_home, creator_id)?;

        with_config_lock(&self.nexus_home, || {
            let mut config = read_cli_config(&self.nexus_home)?;
            if config
                .get("active_creator_id")
                .and_then(toml::Value::as_str)
                == Some(creator_id)
            {
                if let Some(table) = config.as_table_mut() {
                    table.remove("active_creator_id");
                    write_cli_config(&self.nexus_home, &config)?;
                }
            }
            Ok(())
        })?;

        Ok(LogoutResponse {
            creator_id: creator_id.to_string(),
            cleared,
        })
    }

    /// Resolve the active workspace state DB for the SQL-backed creator
    /// family paths (`None` before any workspace is selected — the daemon
    /// Tier-0 shape).
    fn active_workspace_db_path(&self) -> Option<std::path::PathBuf> {
        read_active_creator_id(&self.nexus_home)?;
        try_resolve_state_db_path(&self.user_home, &self.nexus_home)
            .filter(|db_path| db_path.exists())
    }
}

/// Validate a display name for create/patch: non-empty after trim and at most
/// 256 characters (by char count, so CJK / emoji count once).
fn validated_display_name(raw: &str) -> CoreResult<String> {
    let display_name = raw.trim().to_string();
    if display_name.is_empty() {
        return Err(CoreError::InvalidInput {
            field: "display_name".to_string(),
            reason: "display_name cannot be empty".to_string(),
        });
    }
    if display_name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(CoreError::InvalidInput {
            field: "display_name".to_string(),
            reason: "display_name must be 256 characters or fewer".to_string(),
        });
    }
    Ok(display_name)
}

fn creator_detail_from_parts(
    creator_id: &str,
    entry: Option<&IdentityEntry>,
    auth_store: &serde_json::Value,
    active_id: Option<&str>,
) -> CreatorDetail {
    CreatorDetail {
        creator_id: creator_id.to_string(),
        holder_entry_id: None,
        handle: entry.and_then(|e| e.handle.clone()),
        display_name: entry.and_then(|e| e.display_name.clone()),
        has_api_key: has_creator_api_key(auth_store, creator_id),
        has_cached_token: has_cached_token(auth_store, creator_id),
        is_active: active_id == Some(creator_id),
    }
}

/// Wire holder projection for an already-authorized identity (durable §7).
///
/// The registry id is `hld_` plus the lowercase BLAKE3 digest of the subject
/// (§2.1), so it always satisfies the wire pattern; a caller with no registry
/// state to read resolves absence before calling this.
fn holder_projection(holder_entry_id: String) -> CreatorDetailHolderEntryId {
    CreatorDetailHolderEntryId::try_from(holder_entry_id)
        .expect("registry-derived holder id is wire-valid")
}

/// Reject path segments that look like Google-AIP custom verbs (`id:verb`):
/// those URLs share the `:creator_id` capture with logout; GET/PATCH must not
/// treat `ctr_x:logout` as a valid creator id (ghost 200).
pub fn reject_colon_verb_segment(creator_id: &str) -> CoreResult<()> {
    if creator_id.contains(':') {
        return Err(CoreError::InvalidInput {
            field: "creator_id".to_string(),
            reason: "creator_id must not contain ':'".to_string(),
        });
    }
    Ok(())
}

/// Profile membership SSOT: directories under `<nexus_home>/creators/<id>/`.
/// The active workspace `creators` SQL table and
/// `creator_identity_cache.json` are **enrichment only** — they never expand
/// membership.
fn list_profile_ids_ssot(nexus_home: &Path) -> Vec<String> {
    let creators_dir = nexus_home.join("creators");
    let Ok(entries) = std::fs::read_dir(&creators_dir) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(id) = name.to_str() else {
            continue;
        };
        if validate_creator_id_safe(id).is_err() {
            continue;
        }
        ids.push(id.to_string());
    }
    ids.sort();
    ids
}

/// Ensure a Profile home exists on disk (membership SSOT write).
fn ensure_profile_home_ssot(nexus_home: &Path, creator_id: &str) -> CoreResult<()> {
    validate_creator_id_safe(creator_id).map_err(|reason| CoreError::InvalidInput {
        field: "creator_id".to_string(),
        reason,
    })?;
    let profile_home = nexus_home.join("creators").join(creator_id);
    std::fs::create_dir_all(profile_home.join("workspaces").join("default"))
        .map_err(|e| internal("PROFILE_HOME_ERROR", e))?;
    Ok(())
}

/// Enrich a SSOT Profile id with display metadata from secondary sources.
/// Priority: active-pool SQL row → identity cache → creator id fallback.
/// Never invents membership.
fn enrich_profile(
    creator_id: &str,
    sql_by_id: &HashMap<String, NexusCreatorInfo>,
    identity_cache: &serde_json::Value,
) -> NexusCreatorInfo {
    if let Some(row) = sql_by_id.get(creator_id) {
        return row.clone();
    }
    let display_name = get_identity_entry(identity_cache, creator_id)
        .and_then(|entry| entry.display_name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| creator_id.to_string());
    NexusCreatorInfo::builder()
        .creator_id(creator_id)
        .display_name(display_name)
        .status("active")
        .try_into()
        .expect("core-minted creator info is wire-valid")
}

#[derive(Clone)]
pub struct IdentityEntry {
    pub(crate) handle: Option<String>,
    pub(crate) display_name: Option<String>,
}

/// Read the CLI config from `nexus_home`.
pub fn read_cli_config(nexus_home: &Path) -> CoreResult<toml::Value> {
    let config_path = nexus_home.join("config.toml");
    if !config_path.exists() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }
    let content =
        std::fs::read_to_string(&config_path).map_err(|e| internal("CONFIG_READ_ERROR", e))?;
    if content.trim().is_empty() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }
    toml::from_str(&content).map_err(|e| internal("CONFIG_PARSE_ERROR", e))
}

/// Publish the CLI config for `nexus_home`.
///
/// Every caller (`use_creator`, `logout_creator`) already holds the shared
/// writer lock; the publication replaces the whole document atomically so the
/// lock-free provider snapshot can never read a truncated file (I-000288).
pub fn write_cli_config(nexus_home: &Path, config: &toml::Value) -> CoreResult<()> {
    let toml_str =
        toml::to_string_pretty(config).map_err(|e| internal("CONFIG_SERIALIZE_ERROR", e))?;
    nexus_home_layout::config_lock::publish_document(nexus_home, &toml_str)
        .map_err(|e| internal("CONFIG_WRITE_ERROR", e))
}

/// Commit the active-creator selection and its `default` workspace slug into
/// one document, so the pair cannot be split by a second read-modify-write.
///
/// # Errors
/// Returns the `CONFIG_ERROR` internal carrier when the document root is not a
/// table, or when `active_workspace_slug_by_creator` exists but is not a
/// table — the selection cannot be stored without a partial commit, and
/// reporting success would tell the caller a change happened that never
/// reached the file (parity with `home::write_active_selection`).
fn apply_active_selection(config: &mut toml::Value, creator_id: &str) -> CoreResult<()> {
    let table = config
        .as_table_mut()
        .ok_or_else(|| internal("CONFIG_ERROR", "config root is not a table"))?;
    let mut slugs = table
        .remove("active_workspace_slug_by_creator")
        .unwrap_or_else(|| toml::Value::Table(toml::Table::new()));
    let Some(slug_table) = slugs.as_table_mut() else {
        table.insert("active_workspace_slug_by_creator".to_string(), slugs);
        return Err(internal(
            "CONFIG_ERROR",
            "active_workspace_slug_by_creator is not a table",
        ));
    };
    slug_table.insert(
        creator_id.to_string(),
        toml::Value::String("default".to_string()),
    );
    table.insert(
        "active_creator_id".to_string(),
        toml::Value::String(creator_id.to_string()),
    );
    table.insert("active_workspace_slug_by_creator".to_string(), slugs);
    Ok(())
}

/// Set a creator's `display_name` in the enrichment cache
/// (`creator_identity_cache.json`), creating the minimal entry when absent.
/// `list_creators` reads display names from this cache.
fn set_cached_display_name(cache: &mut serde_json::Value, creator_id: &str, display_name: &str) {
    let Some(creators) = cache.get_mut("creators").and_then(|v| v.as_object_mut()) else {
        return;
    };
    let entry = creators
        .entry(creator_id.to_string())
        .or_insert_with(|| serde_json::json!({}));
    if let Some(entry_obj) = entry.as_object_mut() {
        entry_obj.insert(
            "display_name".to_string(),
            serde_json::Value::String(display_name.to_string()),
        );
    }
}

/// Load the creator identity cache (`Value::Null` for missing/unparseable —
/// treated as a missing cache).
pub fn load_identity_cache(nexus_home: &Path) -> serde_json::Value {
    let cache_path = nexus_home.join("creator_identity_cache.json");
    if !cache_path.exists() {
        return serde_json::Value::Null;
    }
    let Ok(content) = std::fs::read_to_string(&cache_path) else {
        return serde_json::Value::Null;
    };
    serde_json::from_str(&content).unwrap_or(serde_json::Value::Null)
}

/// Load the identity cache from disk, reporting parse/read errors instead of
/// treating them as a missing cache.
pub fn load_identity_cache_strict(cache_path: &Path) -> CoreResult<serde_json::Value> {
    let content =
        std::fs::read_to_string(cache_path).map_err(|e| internal("CACHE_READ_ERROR", e))?;
    serde_json::from_str(&content).map_err(|e| internal("CACHE_PARSE_ERROR", e))
}

/// Crash-safe file write: write to a sibling temp file on the same
/// filesystem, fsync it, then rename it into place (`rename` is atomic on
/// POSIX) and fsync the parent directory so the rename is durable.
///
/// A directory-open or directory-fsync failure is warning-only: both stages
/// run strictly after the rename, so the new bytes are already visible and
/// the only exposure is losing that rename on a crash. The rename succeeding
/// also means the parent existed, which leaves only transient resource and
/// permission failures here.
fn atomic_write(path: &Path, contents: &str) -> std::io::Result<()> {
    // The kernel creates the temp file exclusively, so it must be a fresh
    // name: a fixed `.tmp` sibling left by a crash would otherwise fail every
    // later save.
    let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    match crate::atomic_write::atomic_write(path, &tmp, contents.as_bytes(), false) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.stage,
                crate::atomic_write::Stage::DirOpen | crate::atomic_write::Stage::DirSync
            ) =>
        {
            if let Some(parent) = path.parent() {
                tracing::warn!(
                    parent = %parent.display(),
                    stage = ?e.stage,
                    error = %e.source,
                    "identity cache: directory fsync failed"
                );
            }
            Ok(())
        }
        Err(e) => {
            // A refused exclusive open means the staging path belongs to
            // someone else; only a temp this call created may be unlinked.
            if e.temp_created {
                let _ = std::fs::remove_file(&tmp);
            }
            Err(crate::atomic_write::AtomicWriteError::into_io(e))
        }
    }
}

/// How long a cache write waits for the OS file lock before failing.
const IDENTITY_CACHE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval between non-blocking lock attempts.
const IDENTITY_CACHE_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Exclusive OS file lock on the identity cache's persistent sibling
/// `<cache>.json.lock`.
///
/// The lock file is never deleted, so in-process and cross-process writers
/// always contend on the same inode. Released on drop (and by the OS if the
/// process dies).
struct IdentityCacheLock {
    lock_file: File,
}

impl IdentityCacheLock {
    /// Lock the cache for writing, polling for up to five seconds.
    fn acquire(cache_path: &Path) -> CoreResult<Self> {
        Self::acquire_with_timeout(cache_path, IDENTITY_CACHE_LOCK_TIMEOUT)
    }

    fn acquire_with_timeout(cache_path: &Path, timeout: Duration) -> CoreResult<Self> {
        let lock_path = identity_cache_lock_path(cache_path);
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| internal("CACHE_DIR_ERROR", e))?;
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| lock_error(&lock_path, e))?;

        // The first attempt is unconditional: an uncontended writer must not pay
        // a clock read. Every retry below must still land inside the budget.
        match file.try_lock() {
            Ok(()) => return Ok(Self { lock_file: file }),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(lock_error(&lock_path, error)),
        }

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(lock_timeout_error(&lock_path, timeout));
            }
            std::thread::sleep(IDENTITY_CACHE_LOCK_POLL_INTERVAL.min(remaining));
            if judge_lock_retry(
                file.try_lock(),
                Instant::now(),
                deadline,
                &lock_path,
                timeout,
            )? {
                return Ok(Self { lock_file: file });
            }
        }
    }
}

impl Drop for IdentityCacheLock {
    fn drop(&mut self) {
        let _ = self.lock_file.unlock();
    }
}

/// `creator_identity_cache.json` -> `creator_identity_cache.json.lock`.
fn identity_cache_lock_path(cache_path: &Path) -> PathBuf {
    cache_path.with_extension("json.lock")
}

fn lock_error(lock_path: &Path, message: impl std::fmt::Display) -> CoreError {
    internal(
        "CACHE_WRITE_ERROR",
        format!("identity cache lock at {}: {message}", lock_path.display()),
    )
}

fn lock_timeout_error(lock_path: &Path, timeout: Duration) -> CoreError {
    lock_error(
        lock_path,
        format!("timed out after {timeout:?} waiting for the cache lock"),
    )
}

/// A panicked or cancelled blocking cache task: the existing internal carrier
/// (the cache errors themselves keep their own mapping).
fn cache_task_error(join: &tokio::task::JoinError) -> CoreError {
    internal(
        "CACHE_WRITE_ERROR",
        format!("cache write task failed: {join}"),
    )
}

/// Judge one contended retry: `true` means the guard was acquired inside the
/// budget; `false` means still contended. A retry that only succeeds at or
/// after `deadline` becomes the timeout error, never a late write.
fn judge_lock_retry(
    retry: Result<(), TryLockError>,
    now: Instant,
    deadline: Instant,
    lock_path: &Path,
    timeout: Duration,
) -> CoreResult<bool> {
    match retry {
        Ok(()) if now < deadline => Ok(true),
        Ok(()) => Err(lock_timeout_error(lock_path, timeout)),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(lock_error(lock_path, error)),
    }
}

/// The identity cache shape shared by the preflight read and the locked
/// reload: an object root, an object `creators` field, and an object for every
/// creator entry.
fn validate_identity_cache_shape(cache: &serde_json::Value) -> CoreResult<()> {
    if !cache.is_object() {
        return Err(internal(
            "CACHE_FORMAT_ERROR",
            "Identity cache root is not an object",
        ));
    }
    let Some(creators) = cache.get("creators").and_then(|v| v.as_object()) else {
        return Err(internal(
            "CACHE_FORMAT_ERROR",
            "Identity cache creators field is not an object",
        ));
    };
    if creators.values().any(|entry| !entry.is_object()) {
        return Err(internal(
            "CACHE_FORMAT_ERROR",
            "Identity cache creator entry is not an object",
        ));
    }
    Ok(())
}

/// Load and validate the cache before an async creator write. The strict read
/// is filesystem work, so callers run this on the blocking pool.
fn preflight_identity_cache(cache_path: &Path) -> CoreResult<()> {
    let cache = if cache_path.exists() {
        load_identity_cache_strict(cache_path)?
    } else {
        serde_json::json!({ "creators": {} })
    };
    validate_identity_cache_shape(&cache)
}

/// Update the identity cache: load (or start empty), optionally set one
/// creator's display name, and save. Shared by every core cache mutation path,
/// holding one lock across the whole sequence so no writer can interleave.
///
/// `None` still reloads and saves the cache under the guard, so a call that
/// omits the display name keeps the write-failure contract.
fn update_identity_cache_display_name(
    cache_path: &Path,
    creator_id: &str,
    display_name: Option<&str>,
) -> CoreResult<()> {
    let _lock = IdentityCacheLock::acquire(cache_path)?;
    let mut cache = if cache_path.exists() {
        load_identity_cache_strict(cache_path)?
    } else {
        serde_json::json!({ "creators": {} })
    };
    // The preflight read may be stale by the time the lock is ours: revalidate
    // the reloaded snapshot before mutating or saving it.
    validate_identity_cache_shape(&cache)?;
    if let Some(display_name) = display_name {
        set_cached_display_name(&mut cache, creator_id, display_name);
    }
    save_identity_cache_unlocked(cache_path, &cache)
}

/// Test-only seed/reset write: production mutations use the locked RMW helper.
#[cfg(test)]
fn save_identity_cache(cache_path: &Path, cache: &serde_json::Value) -> CoreResult<()> {
    let _lock = IdentityCacheLock::acquire(cache_path)?;
    save_identity_cache_unlocked(cache_path, cache)
}

/// The cache write itself. The caller must hold the cache lock.
fn save_identity_cache_unlocked(cache_path: &Path, cache: &serde_json::Value) -> CoreResult<()> {
    if let Some(parent) = cache_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| internal("CACHE_DIR_ERROR", e))?;
    }
    // The lock is ours, so no live writer owns a staged sibling: any
    // `<stem>.tmp.*` match is residue from a crashed save and can be
    // reclaimed. Best-effort only — a failed unlink must never fail the save.
    remove_stale_cache_staging_files(cache_path);
    let json =
        serde_json::to_string_pretty(cache).map_err(|e| internal("CACHE_SERIALIZE_ERROR", e))?;
    atomic_write(cache_path, &json).map_err(|e| internal("CACHE_WRITE_ERROR", e))
}

/// Best-effort unlink of staged cache siblings left by a crashed save.
///
/// Only names of the exact shape `<cache stem>.tmp.<canonical lowercase
/// hyphenated uuid>` are touched: the suffix must both parse as a UUID and
/// render back to itself in hyphenated lowercase form, so user files such as
/// `creator_identity_cache.tmp.backup`, `.tmp.<32-hex>`, `.tmp.{uuid}`, or an
/// uppercase UUID survive. The current write has not staged anything yet (the
/// caller holds the lock and calls this before opening its own temp), and a
/// same-shaped directory is left in place because `remove_file` refuses it.
fn remove_stale_cache_staging_files(cache_path: &Path) {
    let (Some(parent), Some(stem)) = (cache_path.parent(), cache_path.file_stem()) else {
        return;
    };
    let Some(stem) = stem.to_str() else {
        return;
    };
    let prefix = format!("{stem}.tmp.");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(prefix.as_str()) else {
            continue;
        };
        if uuid::Uuid::parse_str(suffix)
            .is_ok_and(|parsed| parsed.hyphenated().to_string() == suffix)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Update the SQL `creators` row for `creator_id`, inserting a minimal active
/// row if one does not exist (v1.191 P1 T4: the daemon/core creators flow
/// delegates to the one transaction-taking local-db materialization, so the
/// workspace subject and its stable holder registry row commit together, §2.1).
///
/// # Errors
///
/// Returns the retained `DATABASE_ERROR` carrier when the materialization, its
/// transaction, or the holder registration fails.
async fn upsert_creator_display_name(
    pool: &sqlx::SqlitePool,
    creator_id: &str,
    display_name: &str,
) -> CoreResult<()> {
    nexus_local_db::ensure_creator_row(pool, creator_id, display_name)
        .await
        .map_err(crate::error::local_db_err)
}

/// Active-workspace `creators` rows ordered by recency (retained list order
/// input). Failures surface as the retained `DATABASE_ERROR` carrier.
async fn sql_creator_rows(pool: &sqlx::SqlitePool) -> CoreResult<Vec<NexusCreatorInfo>> {
    let rows = sqlx::query(
        "SELECT creator_id, display_name, status, cached_at FROM creators \
         ORDER BY cached_at DESC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| db_err(&e))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let creator_id: String = row.try_get("creator_id").map_err(|e| db_err(&e))?;
        let display_name: String = row.try_get("display_name").map_err(|e| db_err(&e))?;
        let status: String = row.try_get("status").map_err(|e| db_err(&e))?;
        let cached_at: Option<String> = row.try_get("cached_at").map_err(|e| db_err(&e))?;
        items.push(
            NexusCreatorInfo::builder()
                .creator_id(creator_id)
                .display_name(display_name)
                .status(status)
                .cached_at(cached_at)
                .try_into()
                .expect("storage-backed creator info is wire-valid"),
        );
    }
    Ok(items)
}

/// Get the identity cache entry for a creator.
pub fn get_identity_entry(cache: &serde_json::Value, creator_id: &str) -> Option<IdentityEntry> {
    let creators = cache.get("creators")?.as_object()?;
    let entry = creators.get(creator_id)?;
    Some(IdentityEntry {
        handle: entry
            .get("handle")
            .and_then(|v| v.as_str())
            .map(String::from),
        display_name: entry
            .get("display_name")
            .and_then(|v| v.as_str())
            .map(String::from),
    })
}

/// Load the auth store to check credentials (`Value::Null` for
/// missing/unparseable).
pub fn load_auth_store(nexus_home: &Path) -> serde_json::Value {
    let auth_path = nexus_home.join("auth.json");
    if !auth_path.exists() {
        return serde_json::Value::Null;
    }
    let Ok(content) = std::fs::read_to_string(&auth_path) else {
        return serde_json::Value::Null;
    };
    serde_json::from_str(&content).unwrap_or(serde_json::Value::Null)
}

/// Check if a creator has an API key stored.
fn has_creator_api_key(auth_store: &serde_json::Value, creator_id: &str) -> bool {
    auth_store
        .get("creators")
        .and_then(|c| c.get(creator_id))
        .and_then(|e| e.get("creator_api_key"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

/// Check if a creator has a cached access token.
fn has_cached_token(auth_store: &serde_json::Value, creator_id: &str) -> bool {
    auth_store
        .get("creators")
        .and_then(|c| c.get(creator_id))
        .and_then(|e| e.get("access_token"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

/// Remove a creator's credentials from the auth store.
fn clear_creator_credentials(nexus_home: &Path, creator_id: &str) -> CoreResult<bool> {
    let auth_path = nexus_home.join("auth.json");
    if !auth_path.exists() {
        return Ok(false);
    }
    let content =
        std::fs::read_to_string(&auth_path).map_err(|e| internal("AUTH_READ_ERROR", e))?;
    let mut store: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| internal("AUTH_PARSE_ERROR", e))?;

    let removed = store
        .get_mut("creators")
        .and_then(|c| c.as_object_mut())
        .is_some_and(|creators| creators.remove(creator_id).is_some());

    if removed {
        let json = serde_json::to_string_pretty(&store)
            .map_err(|e| internal("AUTH_SERIALIZE_ERROR", e))?;
        std::fs::write(&auth_path, json).map_err(|e| internal("AUTH_WRITE_ERROR", e))?;
    }

    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: &str = "ctr_localusetarget0";
    const OTHER: &str = "ctr_localuseother0";

    /// Seed profile membership: `use_creator` accepts a creator present in the
    /// identity cache or the auth store.
    fn seed_creator(home: &Path, creator_id: &str) {
        let cache = serde_json::json!({
            "creators": {
                creator_id: { "creator_id": creator_id, "handle": null, "display_name": null }
            }
        });
        std::fs::write(
            home.join("creator_identity_cache.json"),
            serde_json::to_string(&cache).expect("cache json"),
        )
        .expect("seed identity cache");
    }

    fn stored_document(home: &Path) -> toml::Table {
        std::fs::read_to_string(home.join("config.toml"))
            .expect("config.toml")
            .parse()
            .expect("valid toml")
    }

    /// The cache lock path being unusable is a lock failure, not a write
    /// failure; it still surfaces the `CACHE_WRITE_ERROR` carrier.
    #[tokio::test]
    async fn patch_creator_without_display_name_fails_when_the_cache_lock_is_unavailable() {
        const CREATOR: &str = "ctr_qc2f1cachewrite0";

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        seed_creator(&nexus_home, CREATOR);
        // A directory at the cache lock path blocks every cache save before
        // it can report success.
        std::fs::create_dir(nexus_home.join("creator_identity_cache.json.lock"))
            .expect("block the cache lock path");

        let svc = CoreHomeService::open(home).expect("open home");
        let error = svc
            .patch_creator(CREATOR, None)
            .await
            .expect_err("a failed cache save must not report success");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
    }

    /// QC2-F1: the cache WRITE mapping — not lock acquisition — reports a
    /// failed final rename. A directory at the cache destination makes
    /// `rename` fail for root and non-root alike, while the cache lock (a
    /// separate sibling path) is acquired normally.
    ///
    /// `patch_creator` preflights by reading that same destination, so a
    /// directory there fails earlier as `CACHE_READ_ERROR`; this regression
    /// drives the locked save seam the patch path uses, where the write
    /// mapping is reachable.
    #[tokio::test]
    async fn save_identity_cache_reports_a_write_stage_failure() {
        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        // The destination is a directory: the temp stages fine, but the final
        // rename cannot replace a directory.
        std::fs::create_dir(&cache_path).expect("occupy the cache destination");

        let error = save_identity_cache(&cache_path, &serde_json::json!({ "creators": {} }))
            .expect_err("a failed cache write must not report success");

        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
        assert!(
            !category.contains("identity cache lock"),
            "the failure must come from the write mapping, not lock acquisition: {category}"
        );
        assert!(
            cache_path.is_dir(),
            "the failed rename leaves the destination untouched"
        );
    }

    /// AUDIT-005: crash residue at the legacy fixed temp name must not block
    /// every later cache save — each write now stages under a unique name.
    #[tokio::test]
    async fn cache_save_ignores_residue_at_the_legacy_temp_path() {
        const CREATOR: &str = "ctr_audit005residue0";

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        seed_creator(&nexus_home, CREATOR);
        // The old writer staged at this fixed sibling; a crash could leave a
        // file (or, here, a directory) that made every later save fail.
        std::fs::create_dir(nexus_home.join("creator_identity_cache.tmp"))
            .expect("seed legacy residue");

        let svc = CoreHomeService::open(home).expect("open home");
        let detail = svc
            .patch_creator(CREATOR, None)
            .await
            .expect("unique temp naming must ignore legacy residue");

        assert_eq!(detail.creator_id, CREATOR);
        let cache: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(nexus_home.join("creator_identity_cache.json"))
                .expect("read cache"),
        )
        .expect("cache is valid json");
        assert_eq!(cache["creators"][CREATOR]["creator_id"], CREATOR);
    }

    /// Inspector: staged siblings left by a crashed save are reclaimed under
    /// the cache lock, while the save succeeds and unrelated files survive.
    #[tokio::test]
    async fn cache_save_reclaims_stale_staging_siblings() {
        const CREATOR: &str = "ctr_inspectorresidue0";

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        seed_creator(&nexus_home, CREATOR);
        let stale = [
            nexus_home.join("creator_identity_cache.tmp.00000000-0000-4000-8000-000000000001"),
            nexus_home.join("creator_identity_cache.tmp.00000000-0000-4000-8000-000000000002"),
        ];
        for path in &stale {
            std::fs::write(path, "crashed writer bytes").expect("seed stale sibling");
        }
        // Not a UUID suffix: this is a user file, not our staging residue.
        let user_file = nexus_home.join("creator_identity_cache.tmp.backup");
        std::fs::write(&user_file, "user bytes").expect("seed non-UUID sibling");
        // UUID-shaped but non-canonical forms the writer never emits.
        let non_canonical = [
            nexus_home.join("creator_identity_cache.tmp.00000000000040008000000000000001"),
            nexus_home.join("creator_identity_cache.tmp.{00000000-0000-4000-8000-000000000004}"),
            nexus_home.join("creator_identity_cache.tmp.ABCDEF00-0000-4000-8000-000000000006"),
        ];
        for path in &non_canonical {
            std::fs::write(path, "user bytes").expect("seed non-canonical sibling");
        }
        // A UUID-shaped directory is also not removable staging residue.
        let uuid_directory =
            nexus_home.join("creator_identity_cache.tmp.00000000-0000-4000-8000-000000000003");
        std::fs::create_dir(&uuid_directory).expect("seed UUID-named directory");
        let unrelated = nexus_home.join("creator_identity_cache.json.bak");
        std::fs::write(&unrelated, "keep me").expect("seed unrelated file");

        let svc = CoreHomeService::open(home).expect("open home");
        svc.patch_creator(CREATOR, None)
            .await
            .expect("the save reclaims residue and succeeds");

        for path in &stale {
            assert!(
                !path.exists(),
                "stale staging sibling reclaimed: {}",
                path.display()
            );
        }
        assert_eq!(
            std::fs::read_to_string(&user_file).expect("non-UUID sibling survives"),
            "user bytes"
        );
        for path in &non_canonical {
            assert_eq!(
                std::fs::read_to_string(path).expect("non-canonical sibling survives"),
                "user bytes",
                "{}",
                path.display()
            );
        }
        assert!(
            uuid_directory.is_dir(),
            "a UUID-named directory is not staging residue"
        );
        assert_eq!(
            std::fs::read_to_string(&unrelated).expect("unrelated file survives"),
            "keep me"
        );
        let cache: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(nexus_home.join("creator_identity_cache.json"))
                .expect("read cache"),
        )
        .expect("cache is valid json");
        assert_eq!(cache["creators"][CREATOR]["creator_id"], CREATOR);
    }

    /// SEC-01: the cache RMW runs on Tokio's blocking pool, so a held cache
    /// lock leaves the async patch future pending without blocking the
    /// executor worker. A synchronous RMW here would stall the current-thread
    /// runtime until the lock timed out.
    #[tokio::test]
    async fn patch_creator_keeps_the_async_executor_responsive_while_the_cache_lock_is_held() {
        const CREATOR: &str = "ctr_sec01responsiveness0";

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        seed_creator(&nexus_home, CREATOR);
        let svc = CoreHomeService::open(home).expect("open home");

        let cache_path = nexus_home.join("creator_identity_cache.json");
        let holder = IdentityCacheLock::acquire(&cache_path).expect("hold the cache lock");
        let mut patch = std::pin::pin!(svc.patch_creator(CREATOR, None));

        tokio::select! {
            result = &mut patch => {
                panic!("patch completed while the cache lock was held: {result:?}")
            }
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }

        drop(holder);
        let detail = patch
            .await
            .expect("patch succeeds once the lock is released");
        assert_eq!(detail.creator_id, CREATOR);
    }

    /// BUG-01: a malformed cache refuses the first create before the identity
    /// insert, so the display name is never occupied; after the cache is
    /// repaired the same name creates successfully.
    #[tokio::test]
    async fn create_creator_rejects_invalid_cache_shape_before_occupying_the_name() {
        const DISPLAY_NAME: &str = "Repair Shape";
        // Container-level and entry-level shape violations.
        let invalid_documents = [r#"{"creators":42}"#, r#"{"creators":{"ctr_x":42}}"#];

        for original in invalid_documents {
            let tmp = tempfile::tempdir().expect("temp home");
            let home = tmp.path().to_path_buf();
            let nexus_home = home.join(".nexus42");
            std::fs::create_dir_all(&nexus_home).expect("nexus home");
            let cache_path = nexus_home.join("creator_identity_cache.json");
            std::fs::write(&cache_path, original).expect("seed invalid cache");

            let svc = CoreHomeService::open(home).expect("open home");
            let error = svc
                .create_creator(DISPLAY_NAME.to_string())
                .await
                .expect_err("a malformed cache must refuse the first create");
            let category = match error {
                CoreError::Internal { category } => category,
                other => panic!("expected the CACHE_FORMAT_ERROR carrier, got {other:?}"),
            };
            assert!(
                category.starts_with("CACHE_FORMAT_ERROR:"),
                "unexpected category: {category}"
            );

            std::fs::write(&cache_path, r#"{"creators":{}}"#).expect("repair cache");
            let created = svc
                .create_creator(DISPLAY_NAME.to_string())
                .await
                .expect("the same name must be creatable once the cache is repaired");
            assert_eq!(created.display_name.as_deref(), Some(DISPLAY_NAME));
        }
    }

    /// A cache publication failure after the identity insert compensates by
    /// deleting the inserted row, so the display name stays reusable; a retry
    /// after the cache fault is repaired succeeds.
    #[tokio::test]
    async fn create_creator_compensates_identity_insert_when_cache_publication_fails() {
        const DISPLAY_NAME: &str = "Compensate Me";

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        // Preflight reads the cache file, so the lock path being a directory
        // lets the insert run and fails the post-insert cache publication.
        let lock_blocker = nexus_home.join("creator_identity_cache.json.lock");
        std::fs::create_dir(&lock_blocker).expect("block the cache lock path");

        let svc = CoreHomeService::open(home).expect("open home");
        let error = svc
            .create_creator(DISPLAY_NAME.to_string())
            .await
            .expect_err("a failed cache publication must not report success");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );

        let pool = nexus_local_db::init_pool(&nexus_home.join("state.db"))
            .await
            .expect("open global state db");
        let occupied =
            sqlx::query("SELECT creator_id FROM local_identities WHERE display_name = ?")
                .bind(DISPLAY_NAME)
                .fetch_optional(&pool)
                .await
                .expect("query local_identities");
        pool.close().await;
        assert!(
            occupied.is_none(),
            "the compensated insert must not occupy the display name"
        );

        let cache = load_identity_cache(&nexus_home);
        if let Some(creators) = cache.get("creators").and_then(|c| c.as_object()) {
            assert!(
                creators.is_empty(),
                "the failed create must not publish a cache entry: {creators:?}"
            );
        }

        std::fs::remove_dir(&lock_blocker).expect("remove the cache lock blocker");
        let created = svc
            .create_creator(DISPLAY_NAME.to_string())
            .await
            .expect("the same name must be creatable after the cache fault is repaired");
        assert_eq!(created.display_name.as_deref(), Some(DISPLAY_NAME));

        let pool = nexus_local_db::init_pool(&nexus_home.join("state.db"))
            .await
            .expect("open global state db");
        let row = nexus_local_db::get_local_identity(&pool, &created.creator_id)
            .await
            .expect("get local identity");
        pool.close().await;
        let row = row.expect("the retried create inserted the identity row");
        assert_eq!(row.display_name.as_deref(), Some(DISPLAY_NAME));

        let cache = load_identity_cache(&nexus_home);
        assert_eq!(
            cache["creators"][created.creator_id.as_str()]["display_name"],
            serde_json::json!(DISPLAY_NAME)
        );
    }

    /// A compensation delete failure is reported loudly: the category keeps the
    /// original cache failure, names the orphaned creator id and carries the
    /// delete failure.
    #[test]
    fn compensation_delete_failure_names_both_failures_and_creator() {
        let cache_failure = internal("CACHE_WRITE_ERROR", "identity cache lock at /x: denied");
        let error =
            compensation_delete_failure(&cache_failure, "ctr_orphaned0", "database is locked");
        let CoreError::Internal { category } = error else {
            panic!("expected the CACHE_WRITE_ERROR carrier");
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
        assert!(category.contains("identity cache lock at /x: denied"));
        assert!(category.contains("compensation delete failed for creator ctr_orphaned0"));
        assert!(category.contains("database is locked"));
    }

    /// DEBT-01: the locked reload revalidates the cache shape, so a stale
    /// preflight cannot mutate or rewrite a malformed cache.
    #[test]
    fn locked_cache_reload_rejects_invalid_shape_without_rewriting() {
        const CREATOR: &str = "ctr_debt01shape0";
        // Noncanonical bytes the production pretty-printer would rewrite, so an
        // exact comparison catches any save after the rejection.
        let invalid_documents = [
            "[1,2,3]",
            r#"{"creators":42}"#,
            r#"{"creators":{"ctr_x":42}}"#,
        ];

        for original in invalid_documents {
            let tmp = tempfile::tempdir().expect("temp home");
            let cache_path = tmp.path().join("creator_identity_cache.json");
            std::fs::write(&cache_path, original).expect("seed invalid cache");

            let error = update_identity_cache_display_name(&cache_path, CREATOR, Some("Name"))
                .expect_err("a malformed cache must be rejected under the lock");
            let category = match error {
                CoreError::Internal { category } => category,
                other => panic!("expected the CACHE_FORMAT_ERROR carrier, got {other:?}"),
            };
            assert!(
                category.starts_with("CACHE_FORMAT_ERROR:"),
                "unexpected category: {category}"
            );
            assert_eq!(
                std::fs::read_to_string(&cache_path).expect("read cache"),
                original,
                "a rejected cache must be left untouched"
            );
        }
    }

    /// MF-1 (I-000090): the active-creator commit and the slug reset are ONE
    /// locked write. A writer interleaved between the old two epochs — it
    /// clears the target's slug entry and re-selects another creator — leaves
    /// that slug resurrected as `default` under a different active creator,
    /// which the single-epoch commit cannot produce.
    #[test]
    fn use_creator_commits_the_selection_and_the_slug_reset_together() {
        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        let nexus_home = home.join(".nexus42");
        std::fs::create_dir_all(&nexus_home).expect("nexus home");
        seed_creator(&nexus_home, TARGET);
        let svc = CoreHomeService::open(home).expect("open home");

        for round in 0..100 {
            crate::home::write_active_selection(&nexus_home, TARGET, Some("ws_target"), None)
                .expect("seed");
            crate::home::write_active_selection(&nexus_home, OTHER, Some("ws_other"), None)
                .expect("seed");

            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let racer = {
                let racer_home = nexus_home.clone();
                let stop = std::sync::Arc::clone(&stop);
                std::thread::spawn(move || {
                    let poll = || {
                        with_config_lock(&racer_home, || {
                            let mut config = read_cli_config(&racer_home)?;
                            let table = config.as_table_mut().ok_or_else(|| {
                                internal("CONFIG_ERROR", "config root is not a table")
                            })?;
                            if table.get("active_creator_id").and_then(toml::Value::as_str)
                                != Some(TARGET)
                            {
                                return Ok(false);
                            }
                            table.insert(
                                "active_creator_id".to_string(),
                                toml::Value::String(OTHER.to_string()),
                            );
                            if let Some(slugs) = table
                                .get_mut("active_workspace_slug_by_creator")
                                .and_then(toml::Value::as_table_mut)
                            {
                                slugs.remove(TARGET);
                            }
                            write_cli_config(&racer_home, &config)?;
                            Ok(true)
                        })
                        .expect("racer write")
                    };
                    loop {
                        if poll() {
                            return;
                        }
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            poll();
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                })
            };

            svc.use_creator(SetActiveCreatorRequest {
                creator_id: TARGET.to_string(),
            })
            .expect("use creator");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            racer.join().expect("racer thread");

            let document = stored_document(&nexus_home);
            let active = document
                .get("active_creator_id")
                .and_then(toml::Value::as_str)
                .unwrap_or_default();
            if active == OTHER {
                let slug = document
                    .get("active_workspace_slug_by_creator")
                    .and_then(toml::Value::as_table)
                    .and_then(|slugs| slugs.get(TARGET));
                assert!(
                    slug.is_none(),
                    "round {round}: the target's slug was re-created after the racer cleared it"
                );
            }
        }
    }

    /// BUG (I-000104): a config document whose root is not a table cannot hold
    /// the selection, so the commit must surface the wire-internal
    /// `CONFIG_ERROR` carrier instead of reporting a change it never made.
    ///
    /// `read_cli_config` parses a scalar document as a parse error, so the
    /// non-table root is driven at the mutation seam the writer uses.
    #[test]
    fn use_creator_rejects_a_non_table_config_root() {
        let mut config = toml::Value::String("corrupt".to_string());
        let error = apply_active_selection(&mut config, TARGET).expect_err("non-table root");
        match error {
            CoreError::Internal { category } => {
                assert_eq!(category, "CONFIG_ERROR: config root is not a table");
            }
            other => panic!("expected the CONFIG_ERROR carrier, got {other:?}"),
        }
        assert_eq!(
            config.as_str(),
            Some("corrupt"),
            "a rejected document is left untouched"
        );
    }

    /// BUG (I-000112): a pre-existing `active_workspace_slug_by_creator` that
    /// is not a table would silently skip the slug write while still
    /// committing `active_creator_id` — a partial commit. The writer must
    /// surface the wire-internal `CONFIG_ERROR` carrier instead, matching
    /// `home::write_active_selection`.
    #[test]
    fn use_creator_rejects_a_non_table_slug_table() {
        let mut config = toml::Value::Table(toml::Table::new());
        config.as_table_mut().expect("table root").insert(
            "active_workspace_slug_by_creator".to_string(),
            toml::Value::String("corrupt".to_string()),
        );
        let error = apply_active_selection(&mut config, TARGET).expect_err("non-table slugs");
        match error {
            CoreError::Internal { category } => {
                assert_eq!(
                    category,
                    "CONFIG_ERROR: active_workspace_slug_by_creator is not a table"
                );
            }
            other => panic!("expected the CONFIG_ERROR carrier, got {other:?}"),
        }
        assert!(
            config.get("active_creator_id").is_none(),
            "a rejected commit must not persist active_creator_id"
        );
        assert_eq!(
            config
                .get("active_workspace_slug_by_creator")
                .and_then(toml::Value::as_str),
            Some("corrupt"),
            "a rejected document is left untouched"
        );
    }

    /// I-000714: the shared cache helper's load-modify-save sequence is shared
    /// by every core mutation path, so writers racing on distinct creator ids
    /// must not lose each other's entries. Eight barrier-started writers each
    /// update one creator id; the base entry plus all eight must survive.
    ///
    /// The helper holds one OS lock across load, mutate and save, so every
    /// writer's entry must survive every round.
    #[test]
    fn concurrent_identity_cache_updates_preserve_all_entries() {
        const WRITERS: usize = 8;
        const ROUNDS: usize = 32;
        const BASE: &str = "ctr_concurrentbase0";

        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        let mut seed = serde_json::json!({ "creators": {} });
        set_cached_display_name(&mut seed, BASE, "Base");
        save_identity_cache(&cache_path, &seed).expect("seed identity cache");

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(WRITERS));
        for round in 0..ROUNDS {
            save_identity_cache(&cache_path, &seed).expect("reset identity cache");

            let mut writers = Vec::with_capacity(WRITERS);
            for writer in 0..WRITERS {
                let cache_path = cache_path.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                writers.push(std::thread::spawn(move || {
                    barrier.wait();
                    let creator_id = format!("ctr_concurrentwriter{writer}0");
                    let display_name = format!("Writer {writer}");
                    update_identity_cache_display_name(
                        &cache_path,
                        &creator_id,
                        Some(&display_name),
                    )
                }));
            }

            // Collect every writer result: an errored update is a lost entry.
            let results: Vec<_> = writers
                .into_iter()
                .map(|writer| writer.join().expect("writer thread"))
                .collect();
            let errors: Vec<_> = results
                .iter()
                .filter_map(|result| result.as_ref().err())
                .collect();

            let cache = load_identity_cache_strict(&cache_path).expect("identity cache");
            let expected: Vec<String> = std::iter::once(BASE.to_string())
                .chain((0..WRITERS).map(|writer| format!("ctr_concurrentwriter{writer}0")))
                .collect();
            let missing: Vec<_> = expected
                .iter()
                .filter(|creator_id| get_identity_entry(&cache, creator_id.as_str()).is_none())
                .collect();
            assert!(
                missing.is_empty(),
                "round {round}: concurrent cache updates lost entries {missing:?}; writer errors: {errors:?}"
            );
        }
    }

    /// I-000719: an uncreatable cache parent is the directory error, not a lock
    /// error; lock-file open and `try_lock` failures keep `CACHE_WRITE_ERROR`.
    #[test]
    fn identity_cache_lock_reports_an_uncreatable_parent_as_cache_dir_error() {
        let tmp = tempfile::tempdir().expect("temp home");
        let blocked_parent = tmp.path().join("blocked-parent");
        std::fs::write(&blocked_parent, b"not a directory").expect("block the parent path");
        let cache_path = blocked_parent.join("creator_identity_cache.json");

        let error = save_identity_cache(&cache_path, &serde_json::json!({ "creators": {} }))
            .expect_err("an uncreatable cache parent must fail");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_DIR_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_DIR_ERROR:"),
            "unexpected category: {category}"
        );
    }

    /// I-000714: the guard is an OS lock, so a separate handle cannot enter the
    /// critical section until the guard is dropped.
    #[test]
    fn identity_cache_lock_owns_os_lock_until_drop() {
        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        let lock_path = identity_cache_lock_path(&cache_path);
        let lock = IdentityCacheLock::acquire(&cache_path).expect("acquire cache lock");
        let contender = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open separate lock handle");

        assert!(
            contender.try_lock().is_err(),
            "a separate handle must not acquire a held cache lock"
        );
        drop(lock);
        contender
            .try_lock()
            .expect("the lock must be available after the guard is dropped");
    }

    /// I-000714: an unusable lock path fails the write through the visible
    /// `CACHE_WRITE_ERROR` branch and names the lock path.
    #[test]
    fn identity_cache_lock_failure_is_visible_with_lock_path() {
        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        let lock_path = identity_cache_lock_path(&cache_path);
        std::fs::create_dir(&lock_path).expect("create conflicting lock path");

        let error = save_identity_cache(&cache_path, &serde_json::json!({ "creators": {} }))
            .expect_err("save must report the unusable lock path");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
        assert!(
            category.contains(&lock_path.display().to_string()),
            "failure must name the lock path: {category}"
        );
        assert!(
            lock_path.is_dir(),
            "conflicting lock path must remain intact"
        );
    }

    /// I-000714: a held lock makes a second writer wait only for its budget,
    /// then fail with a timeout naming the lock path.
    #[test]
    #[cfg(unix)]
    fn identity_cache_lock_times_out_with_lock_path() {
        use std::sync::mpsc;
        use std::thread;

        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        let lock_path = identity_cache_lock_path(&cache_path);
        let _holder = IdentityCacheLock::acquire(&cache_path).expect("acquire cache lock");
        let (sender, receiver) = mpsc::channel();

        thread::spawn(move || {
            let started = Instant::now();
            let result =
                IdentityCacheLock::acquire_with_timeout(&cache_path, Duration::from_millis(25))
                    .map(|_| ());
            let _ = sender.send((result, started.elapsed()));
        });

        let (result, elapsed) = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("contended cache lock did not return within 1 second");
        assert!(
            elapsed >= Duration::from_millis(20),
            "timeout returned before its 25ms budget: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "timeout exceeded the independent 1s deadline: {elapsed:?}"
        );

        let error = result.expect_err("contended cache lock must time out");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
        assert!(
            category.contains("timed out"),
            "unexpected failure: {category}"
        );
        assert!(
            category.contains(&lock_path.display().to_string()),
            "timeout must name the lock path: {category}"
        );
    }

    /// I-000714 F1: after initial contention, a successful retry at or after
    /// the deadline must surface as the timeout `CACHE_WRITE_ERROR` naming the
    /// lock path instead of an acquired guard.
    #[test]
    fn identity_cache_lock_late_retry_after_deadline_is_the_timeout_error() {
        const TIMEOUT: Duration = Duration::from_millis(25);

        let tmp = tempfile::tempdir().expect("temp home");
        let cache_path = tmp.path().join("creator_identity_cache.json");
        let lock_path = identity_cache_lock_path(&cache_path);
        let holder = IdentityCacheLock::acquire(&cache_path).expect("acquire cache lock");
        let contender = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open contender handle");

        // Initial contention: the held lock refuses the retry, which the real
        // loop would keep polling.
        let still_polling = judge_lock_retry(
            contender.try_lock(),
            Instant::now(),
            Instant::now() + TIMEOUT,
            &lock_path,
            TIMEOUT,
        )
        .expect("contention is not an error");
        assert!(!still_polling, "the held lock must contend");

        // The holder releases, so the next retry succeeds — but the deadline
        // handed to the waiter has already passed.
        drop(holder);
        let deadline = Instant::now();
        let retry = contender.try_lock();
        let error = judge_lock_retry(retry, Instant::now(), deadline, &lock_path, TIMEOUT)
            .expect_err("a retry after the deadline must time out");
        let category = match error {
            CoreError::Internal { category } => category,
            other => panic!("expected the CACHE_WRITE_ERROR carrier, got {other:?}"),
        };
        assert!(
            category.starts_with("CACHE_WRITE_ERROR:"),
            "unexpected category: {category}"
        );
        assert!(
            category.contains("timed out"),
            "unexpected failure: {category}"
        );
        assert!(
            category.contains(&lock_path.display().to_string()),
            "timeout must name the lock path: {category}"
        );

        // One clock sample drives the three boundary cases explicitly.
        let now = Instant::now();
        assert!(
            judge_lock_retry(
                Ok(()),
                now,
                now + Duration::from_secs(1),
                &lock_path,
                TIMEOUT
            )
            .expect("a retry before the deadline is accepted"),
            "a success before the deadline must be accepted"
        );
        assert!(
            judge_lock_retry(Ok(()), now, now, &lock_path, TIMEOUT).is_err(),
            "a success exactly at the deadline must time out"
        );
        let past_deadline = now
            .checked_sub(Duration::from_secs(1))
            .expect("a one-second-old deadline exists");
        assert!(
            judge_lock_retry(Ok(()), now, past_deadline, &lock_path, TIMEOUT).is_err(),
            "a success after the deadline must time out"
        );
    }
}

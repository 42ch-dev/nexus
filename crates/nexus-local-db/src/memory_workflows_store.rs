//! Storage primitives for the `MindCore` settlement workflows.
//!
//! Owns the `memory_absorb_decisions`, `memory_journal`, `cognition_records`
//! and `cognition_carrier_heads` SQL the workflow binding runs on the caller's
//! transaction. Callers lend a `&mut Transaction`; this store owns the SQL.

use sqlx::{Sqlite, Transaction};

use crate::error::LocalDbError;

/// One persisted `memory_absorb_decisions` marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsorbDecisionRecord {
    /// Receipt this decision belongs to (primary key).
    pub receipt_id: String,
    /// Memory space the decision was recorded in.
    pub space_id: String,
    /// Subject the decision was recorded for.
    pub subject_id: String,
    /// Principal that requested the capture.
    pub requester_principal_id: String,
    /// Idempotency key of the capture request.
    pub idempotency_key: String,
    /// JSON array of pending candidate ids.
    pub pending_candidate_ids_json: String,
}

/// Read one absorb decision marker inside a caller-owned transaction.
///
/// # Errors
///
/// Returns [`LocalDbError::Sqlx`] on database failure.
pub async fn get_absorb_decision_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    receipt_id: &str,
) -> Result<Option<AbsorbDecisionRecord>, LocalDbError> {
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT space_id, subject_id, requester_principal_id, idempotency_key, \
         pending_candidate_ids_json FROM memory_absorb_decisions WHERE receipt_id = ?",
    )
    .bind(receipt_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(
        |(space_id, subject_id, requester_principal_id, idempotency_key, json)| {
            AbsorbDecisionRecord {
                receipt_id: receipt_id.to_owned(),
                space_id,
                subject_id,
                requester_principal_id,
                idempotency_key,
                pending_candidate_ids_json: json,
            }
        },
    ))
}

/// Insert one absorb decision marker inside a caller-owned transaction.
///
/// `created_at` and `updated_at` are stamped once from the same clock read.
///
/// # Errors
///
/// Returns [`LocalDbError::Sqlx`] on database failure.
pub async fn insert_absorb_decision_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    record: &AbsorbDecisionRecord,
) -> Result<(), LocalDbError> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT INTO memory_absorb_decisions \
         (receipt_id, space_id, subject_id, requester_principal_id, \
          idempotency_key, pending_candidate_ids_json, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&record.receipt_id)
    .bind(&record.space_id)
    .bind(&record.subject_id)
    .bind(&record.requester_principal_id)
    .bind(&record.idempotency_key)
    .bind(&record.pending_candidate_ids_json)
    .bind(&now)
    .bind(&now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Whether a `memory_journal` row for `receipt_id` in `space_id` is still
/// `pending`, inside a caller-owned transaction.
///
/// # Errors
///
/// Returns [`LocalDbError::Sqlx`] on database failure.
pub async fn memory_journal_is_pending_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    receipt_id: &str,
    space_id: &str,
) -> Result<bool, LocalDbError> {
    let pending: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM memory_journal \
         WHERE receipt_id = ? AND space_id = ? AND state = 'pending' LIMIT 1",
    )
    .bind(receipt_id)
    .bind(space_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(pending.is_some())
}

/// Whether any unsettled `memory_journal` intent exists for the subject, or
/// for the whole space when no subject is named, inside a caller-owned
/// transaction.
///
/// # Errors
///
/// Returns [`LocalDbError::Sqlx`] on database failure.
pub async fn has_unsettled_memory_journal_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    space_id: &str,
    subject_id: Option<&str>,
) -> Result<bool, LocalDbError> {
    let unsettled: Option<i64> = match subject_id {
        Some(subject_id) => {
            sqlx::query_scalar(
                "SELECT 1 FROM memory_journal \
                 WHERE space_id = ? AND subject_id = ? AND state <> 'applied' LIMIT 1",
            )
            .bind(space_id)
            .bind(subject_id)
            .fetch_optional(&mut **tx)
            .await?
        }
        None => {
            sqlx::query_scalar(
                "SELECT 1 FROM memory_journal \
                 WHERE space_id = ? AND state <> 'applied' LIMIT 1",
            )
            .bind(space_id)
            .fetch_optional(&mut **tx)
            .await?
        }
    };
    Ok(unsettled.is_some())
}

/// Append one cognition history row and advance its carrier head inside a
/// caller-owned transaction, returning the new `append_seq`.
///
/// # Errors
///
/// Returns [`LocalDbError::ConstraintViolation`] with
/// `table = "cognition_records"` when `record_id` already exists in the
/// carrier, and [`LocalDbError::Sqlx`] on any other database failure.
pub async fn append_cognition_record_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    record_id: &str,
    payload: &str,
    append_prior_shape: i64,
) -> Result<i64, LocalDbError> {
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await?;
    let max_existing: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(append_seq) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await?;
    let append_seq = head
        .unwrap_or(0)
        .max(max_existing.unwrap_or(0))
        .saturating_add(1);
    let written = sqlx::query(
        "INSERT INTO cognition_records \
         (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(append_seq)
    .bind(record_id)
    .bind(payload)
    .bind(append_prior_shape)
    .execute(&mut **tx)
    .await;
    match written {
        Ok(_) => {}
        Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
            return Err(LocalDbError::ConstraintViolation {
                table: "cognition_records".to_owned(),
                constraint: "record_id".to_owned(),
            });
        }
        Err(error) => return Err(LocalDbError::Sqlx(error)),
    }
    sqlx::query(
        "INSERT INTO cognition_carrier_heads (collection, entry_id, head_seq) \
         VALUES (?, ?, ?) \
         ON CONFLICT(collection, entry_id) DO UPDATE SET head_seq = excluded.head_seq",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(append_seq)
    .execute(&mut **tx)
    .await?;
    Ok(append_seq)
}

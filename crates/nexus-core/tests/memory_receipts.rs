//! NXM-2 memory-domain receipt tests: §6.10, §7.0.5, §7.28; MEM-R008/R010/R021.
//!
//! The receipt channel is the memory domain's sole uncertainty-resolution path
//! (MEM-R010): a same-key retry replays the stored receipt instead of re-running
//! the effect, `memory.receipts.get` serves that receipt content-free under
//! **current** authorization, and a receipt whose body has been evicted answers
//! `RECEIPT_EXPIRED` (terminal, `details.last_known_status`) rather than silently
//! re-executing. Past `dedup_retention_seconds` the namespace is new again.
//!
//! The compute consumer of the durable operation-receipt store is pinned by its
//! own existing tests (`crates/nexus-core/tests/capability_compute.rs`); this
//! target drives the memory consumer only.
//!
//! Every scenario runs on a temp nexus home.

use std::path::PathBuf;
use std::sync::Arc;

use nexus_memory_provider::LocalMemoryProvider;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use spoke_operations::spoke_schemas as schemas;
use spoke_operations::MemoryPort;
use sqlx::SqlitePool;
use tempfile::TempDir;

mod common;

use common::{error_code, error_details, receipt, retry_class, wire};

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "ctr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const STRANGER: &str = "ctr_cccccccccccccccccccccccccccccccc";
const UNKNOWN_RECEIPT_ID: &str = "rcp_00000000000000000000000000000000";
const SPACE: &str = "spc_local_default";
const SUBJECT: &str = "sbj_mira";
const TEXT: &str = "Mira promised to return before the northern gate opens at dawn.";

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
    db_path: PathBuf,
}

fn seed_env() -> Env {
    let tmp = TempDir::new().unwrap();
    let user_home = tmp.path().to_path_buf();
    let nexus_home = user_home.join(".nexus42");
    std::fs::create_dir_all(&nexus_home).unwrap();
    let db_path = nexus_home_layout::workspace_state_db_path(&user_home, CREATOR, "default");
    Env {
        _tmp: tmp,
        user_home,
        db_path,
    }
}

async fn open_provider(env: &Env) -> LocalMemoryProvider {
    LocalMemoryProvider::open(env.user_home.clone(), CREATOR, "default")
        .await
        .expect("provider open")
}

fn principal(id: &str) -> schemas::Principal {
    dto(json!({ "principal_id": id, "extensions": {} }))
}

fn dto<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

/// The receipt payload of `memory.receipts.get`.
fn read_receipt(body: &Value) -> &Value {
    let receipt = &body["receipt"];
    assert!(
        receipt.is_object(),
        "memory.receipts.get answers {{receipt: …}}, got {body}"
    );
    receipt
}

fn ensure_request(subject: &str) -> schemas::MemorySubjectsEnsureRequest {
    dto(json!({ "space_id": SPACE, "subject_id": subject }))
}

fn capture_request(key: &str, text: &str) -> schemas::MemoryCaptureRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "content": { "text": text },
        "capture_scope": { "visibility": "shared" },
        "source_context_ids": [],
        "idempotency_key": key,
    }))
}

fn candidates_list_request() -> schemas::MemoryCandidatesListRequest {
    dto(json!({ "space_id": SPACE, "subject_id": SUBJECT }))
}

fn receipts_get_request(receipt_id: &str) -> schemas::MemoryReceiptsGetRequest {
    dto(json!({ "space_id": SPACE, "receipt_id": receipt_id }))
}

fn grant_request(key: &str, capability: &str, grantee: &str) -> schemas::MemoryGrantsGrantRequest {
    dto(json!({
        "space_id": SPACE,
        "principal_id": grantee,
        "capabilities": [capability],
        "idempotency_key": key,
    }))
}

fn revoke_request(key: &str, grant_id: &str, revision: u64) -> schemas::MemoryGrantsRevokeRequest {
    dto(json!({
        "space_id": SPACE,
        "grant_id": grant_id,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
}

/// A grant that stops authorizing at `expires_at` (RFC 3339, whole seconds).
fn grant_request_until(
    key: &str,
    capability: &str,
    grantee: &str,
    expires_at: &str,
) -> schemas::MemoryGrantsGrantRequest {
    dto(json!({
        "space_id": SPACE,
        "principal_id": grantee,
        "capabilities": [capability],
        "expires_at": expires_at,
        "idempotency_key": key,
    }))
}

/// §7.1 `limits` as the provider advertises them: the retention windows the
/// receipt channel must actually enforce.
async fn retention_limits(
    provider: &LocalMemoryProvider,
    admin: &schemas::Principal,
) -> (i64, i64) {
    let described = wire(&provider.describe(admin, dto(json!({}))).await);
    let limits = &described["limits"];
    let read = |field: &str| {
        i64::try_from(
            limits[field]
                .as_u64()
                .unwrap_or_else(|| panic!("missing limits.{field}: {described}")),
        )
        .unwrap()
    };
    (
        read("receipt_retention_seconds"),
        read("dedup_retention_seconds"),
    )
}

async fn pending_candidates(provider: &LocalMemoryProvider, admin: &schemas::Principal) -> usize {
    wire(
        &provider
            .list_candidates(admin, candidates_list_request())
            .await,
    )["candidates"]
        .as_array()
        .expect("candidates page")
        .len()
}

/// One stored receipt row as retention left it — `(result_json, error_json,
/// status)` straight from `memory_receipts`. A settled row with no payload is the
/// content-free §6.10 tombstone.
async fn receipt_payloads(
    pool: &SqlitePool,
    receipt_id: &str,
) -> (Option<String>, Option<String>, String) {
    sqlx::query_as(
        "SELECT result_json, error_json, status FROM memory_receipts WHERE receipt_id = ?",
    )
    .bind(receipt_id)
    .fetch_one(pool)
    .await
    .expect("memory_receipts row")
}

/// How many rows the namespace still holds for that id: `1` while only the read
/// path has looked at it, `0` once a sweep purged an expired tombstone.
async fn receipt_rows(pool: &SqlitePool, receipt_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts WHERE receipt_id = ?")
        .bind(receipt_id)
        .fetch_one(pool)
        .await
        .expect("memory_receipts row count")
}

/// The durable §6.10 retention clock floor, as the provider persisted it.
async fn persisted_clock_floor(pool: &SqlitePool) -> i64 {
    let stored: String = sqlx::query_scalar(
        "SELECT value FROM memory_provider_meta WHERE key = 'clock_floor_micros'",
    )
    .fetch_one(pool)
    .await
    .expect("memory_provider_meta clock floor");
    stored.parse().expect("decimal clock floor")
}

/// §7.0.5/MEM-R008: a same-key same-payload capture replays the stored receipt
/// verbatim — no `IDEMPOTENCY_CONFLICT`, no second candidate.
#[tokio::test]
async fn duplicate_capture_replays_the_identical_receipt() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    let admin = principal(CREATOR);
    wire(
        &provider
            .ensure_subject(&admin, ensure_request(SUBJECT))
            .await,
    );

    let first = wire(
        &provider
            .capture(&admin, capture_request("k-receipt-replay", TEXT))
            .await,
    );
    let first = receipt(&first).clone();

    let replay = wire(
        &provider
            .capture(&admin, capture_request("k-receipt-replay", TEXT))
            .await,
    );
    assert_eq!(
        receipt(&replay),
        &first,
        "the retry returns the identical stored receipt"
    );
    assert_eq!(
        pending_candidates(&provider, &admin).await,
        1,
        "a replay never inserts a second candidate"
    );
}

/// §7.28/MEM-R018 + C-104: a requester whose only grant was revoked cannot read
/// even their own receipt; a space admin still can.
#[tokio::test]
async fn revoked_requester_cannot_read_their_receipt() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    let admin = principal(CREATOR);
    let other = principal(OTHER);
    wire(
        &provider
            .ensure_subject(&admin, ensure_request(SUBJECT))
            .await,
    );

    let granted = wire(
        &provider
            .grant(&admin, grant_request("k-receipt-grant", "capture", OTHER))
            .await,
    );
    let granted = receipt(&granted);
    let grant_id = granted["result"]["grant_id"]
        .as_str()
        .expect("grant id")
        .to_owned();

    let captured = wire(
        &provider
            .capture(&other, capture_request("k-receipt-revoked", TEXT))
            .await,
    );
    let captured = receipt(&captured).clone();
    assert_eq!(captured["requester_principal_id"], OTHER);
    let receipt_id = captured["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_owned();

    let before = wire(
        &provider
            .get_receipt(&other, receipts_get_request(&receipt_id))
            .await,
    );
    assert_eq!(read_receipt(&before), &captured);

    wire(
        &provider
            .revoke_grant(&admin, revoke_request("k-receipt-revoke", &grant_id, 1))
            .await,
    );

    let after = wire(
        &provider
            .get_receipt(&other, receipts_get_request(&receipt_id))
            .await,
    );
    assert_eq!(
        error_code(&after),
        "NOT_AUTHORIZED",
        "a revoked principal cannot read receipts (MEM-R018)"
    );
    assert_eq!(retry_class(&after), "terminal");

    let admin_read = wire(
        &provider
            .get_receipt(&admin, receipts_get_request(&receipt_id))
            .await,
    );
    assert_eq!(read_receipt(&admin_read), &captured);
}

/// §7.28/MEM-R018: receipt existence is not enumerable without current space
/// participation — an unrelated or revoked principal gets one refusal shape for
/// an unknown id and for an existing one.
#[tokio::test]
async fn receipt_existence_is_not_enumerable_without_current_participation() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    let admin = principal(CREATOR);
    let other = principal(OTHER);

    wire(
        &provider
            .ensure_subject(&admin, ensure_request(SUBJECT))
            .await,
    );
    let granted = wire(
        &provider
            .grant(
                &admin,
                grant_request("k-receipt-enum-grant", "capture", OTHER),
            )
            .await,
    );
    let grant_id = receipt(&granted)["result"]["grant_id"]
        .as_str()
        .expect("grant id")
        .to_owned();
    let captured = wire(
        &provider
            .capture(&other, capture_request("k-receipt-enum", TEXT))
            .await,
    );
    let existing_id = receipt(&captured)["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_owned();

    for id in [existing_id.as_str(), UNKNOWN_RECEIPT_ID] {
        let refused = wire(
            &provider
                .get_receipt(&principal(STRANGER), receipts_get_request(id))
                .await,
        );
        assert_eq!(
            error_code(&refused),
            "NOT_AUTHORIZED",
            "an unrelated principal cannot tell whether receipt {id} exists: {refused}"
        );
        assert_eq!(retry_class(&refused), "terminal");
    }

    wire(
        &provider
            .revoke_grant(
                &admin,
                revoke_request("k-receipt-enum-revoke", &grant_id, 1),
            )
            .await,
    );
    for id in [existing_id.as_str(), UNKNOWN_RECEIPT_ID] {
        let refused = wire(&provider.get_receipt(&other, receipts_get_request(id)).await);
        assert_eq!(
            error_code(&refused),
            "NOT_AUTHORIZED",
            "a revoked requester cannot tell whether receipt {id} exists: {refused}"
        );
        assert_eq!(retry_class(&refused), "terminal");
    }
}


//! MEM-R005 / C-062 profile admission: the three outcomes stay distinct.
//!
//! A replacement provider fails exactly one of three ways, and they are never
//! collapsed (spoke-memory §4.2, adoption plan D-12):
//!
//! * a **required** authored content kind is absent ⇒ `PROFILE_INCOMPLETE`
//!   (fail-closed, `details.missing`), never an empty success;
//! * an **optional** authored kind is absent ⇒ honest-empty success (§7.23) —
//!   the kind is simply not returned and nothing is invented;
//! * the **capability** is absent ⇒ `CAPABILITY_PORT_MISSING` at provider
//!   selection, never a profile-admission verdict.
//!
//! Profiles carry content kinds only: SOUL.md is the authored `personality`
//! profile, and no governance/transfer/reflection document is ever fabricated.

use std::path::PathBuf;
use std::sync::Arc;

use nexus_core::{CoreAccess, CoreOpenOptions, CoreService};

const SOUL_PROFILE_KIND: &str = "personality";
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use spoke_operations::spoke_schemas as schemas;
use spoke_operations::MemoryPort;
use tempfile::TempDir;

mod common;

use common::{error_code, error_details, wire};

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SPACE: &str = "spc_local_default";
const SUBJECT: &str = "sbj_mira";

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
}

fn seed_env() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home,
        ..
    } = common::seed_home(CREATOR, "default");
    Env {
        _tmp: tmp,
        user_home,
    }
}

async fn open_port(env: &Env) -> (CoreService, Arc<dyn MemoryPort + Send + Sync>) {
    let core = CoreService::open(CoreOpenOptions {
        user_home: env.user_home.clone(),
        access: CoreAccess::EngineOwner,
    })
    .await
    .expect("core open");
    let port = core.memory_port_for_test().expect("pinned port");
    (core, port)
}

fn admin() -> schemas::Principal {
    dto(json!({ "principal_id": CREATOR, "extensions": {} }))
}

fn dto<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

async fn ensure(provider: &(dyn MemoryPort + Send + Sync)) {
    wire(
        &provider
            .ensure_subject(
                &admin(),
                dto(json!({ "space_id": SPACE, "subject_id": SUBJECT })),
            )
            .await,
    );
}

/// Author one profile kind; the document is the authored content, never policy.
async fn author(
    provider: &(dyn MemoryPort + Send + Sync),
    kind: &str,
    body: &str,
    key: &str,
) -> Value {
    author_document(provider, kind, "markdown", body, None, key).await
}

/// Author one profile document in an explicit representation; a
/// `expected_revision` re-authors an existing kind (create-only when `None`).
async fn author_document(
    provider: &(dyn MemoryPort + Send + Sync),
    kind: &str,
    format: &str,
    body: &str,
    expected_revision: Option<u64>,
    key: &str,
) -> Value {
    wire(
        &provider
            .update_profile(
                &admin(),
                dto(json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "profile_kind": kind,
                    "expected_revision": expected_revision,
                    "document": { "format": format, "body": body },
                    "idempotency_key": key,
                })),
            )
            .await,
    )
}

async fn read_profiles(provider: &(dyn MemoryPort + Send + Sync), kinds: Option<&[&str]>) -> Value {
    let mut request = json!({ "space_id": SPACE, "subject_id": SUBJECT });
    if let Some(kinds) = kinds {
        request["profile_kinds"] = json!(kinds);
    }
    wire(&provider.get_profile(&admin(), dto(request)).await)
}

/// An authored empty document is stored and read back honestly, in either
/// declared representation; it is never dropped or fabricated.
#[tokio::test]
async fn empty_profile_document_is_read_back_honestly() {
    let env = seed_env();
    let (_core, provider) = open_port(&env).await;
    ensure(provider.as_ref()).await;

    let authored = author_document(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "markdown",
        "  \n\t ",
        None,
        "k-empty-markdown",
    )
    .await;
    assert_eq!(authored["status"], "committed", "{authored}");

    let authored = author_document(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "json",
        " { } ",
        Some(1),
        "k-empty-json-object",
    )
    .await;
    assert_eq!(authored["status"], "committed", "{authored}");
    let authored = author_document(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "json",
        "null",
        Some(2),
        "k-empty-json-null",
    )
    .await;
    assert_eq!(authored["status"], "committed");

    let authored = author_document(
        provider.as_ref(),
        "preferences",
        "markdown",
        "\n",
        None,
        "k-empty-preferences",
    )
    .await;
    assert_eq!(authored["status"], "committed");

    let authored = author_document(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "markdown",
        "# Mira\n\nPatient, watchful.",
        Some(3),
        "k-empty-control",
    )
    .await;
    assert_eq!(authored["status"], "committed");

    let read = read_profiles(provider.as_ref(), Some(&["preferences"])).await;
    assert_eq!(
        read["profiles"][0]["document"]["body"], "\n",
        "the stored document is read back honestly, never dropped: {read}"
    );
}

/// Outcome 2: the required kind is authored and the optional kind is absent ⇒
/// honest-empty success. Nothing is invented for the absent kind.
#[tokio::test]
async fn optional_kind_absent_is_honest_empty_success() {
    let env = seed_env();
    let (_core, provider) = open_port(&env).await;
    ensure(provider.as_ref()).await;

    let authored = author(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "# Mira\n\nPatient, watchful.",
        "k-personality",
    )
    .await;
    assert_eq!(authored["status"], "committed");

    let read = read_profiles(provider.as_ref(), Some(&[SOUL_PROFILE_KIND, "preferences"])).await;
    let profiles = read["profiles"].as_array().unwrap();
    assert_eq!(
        profiles.len(),
        1,
        "the absent optional kind is honest-empty, not fabricated: {read}"
    );
    assert_eq!(profiles[0]["profile_kind"], SOUL_PROFILE_KIND);
    assert_eq!(
        profiles[0]["document"]["body"],
        "# Mira\n\nPatient, watchful."
    );

    let optional_only = read_profiles(provider.as_ref(), Some(&["preferences"])).await;
    assert_eq!(
        optional_only["profiles"],
        json!([]),
        "an optional absence is an empty result, not an error: {optional_only}"
    );
    assert!(
        optional_only.get("error").is_none(),
        "an optional absence is never a refusal: {optional_only}"
    );
}

/// Outcome 3: the capability is absent ⇒ `CAPABILITY_PORT_MISSING` at
/// selection, and neither code ever stands in for the other. The served matrix
/// admits the reflection family and answers its own verdict (the stale-CAS
/// refusal, whose digest `details.current_state_digest` names); the
/// capability-absence verdict survives on the still-gated transfer family.
#[tokio::test]
async fn capability_absence_is_distinct_from_a_served_family() {
    let env = seed_env();
    let (_core, provider) = open_port(&env).await;
    ensure(provider.as_ref()).await;

    let describe = wire(&provider.describe(&admin(), dto(json!({}))).await);
    let capabilities = describe["capabilities"]
        .as_array()
        .expect("capabilities array");
    assert!(
        capabilities
            .iter()
            .any(|flag| flag == "spoke-memory-reflection"),
        "the served reflection family is advertised: {describe}"
    );
    assert_eq!(
        describe["required_profile_kinds"],
        json!([SOUL_PROFILE_KIND]),
        "the declared required kind is the SOUL.md content kind (D-12): {describe}"
    );

    let reflection = wire(
        &provider
            .generate_reflection(
                &admin(),
                dto(json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "expected_state_digest": "0".repeat(64),
                    "idempotency_key": "k-reflection-gated",
                })),
            )
            .await,
    );
    assert_eq!(
        error_code(&reflection),
        "REVISION_CONFLICT",
        "a served family answers its own admission verdict, never a selection failure: {reflection}"
    );
    assert!(
        error_details(&reflection)["current"].is_string(),
        "the stale-CAS refusal names the current digest: {reflection}"
    );

    let transfer = wire(
        &provider
            .get_export(
                &admin(),
                dto(json!({
                    "space_id": SPACE,
                    "export_id": "exp_1",
                    "chunk_ordinal": 0,
                })),
            )
            .await,
    );
    assert_eq!(error_code(&transfer), "CAPABILITY_PORT_MISSING");

    assert_ne!(
        error_code(&reflection),
        "PROFILE_INCOMPLETE",
        "capability absence must never be reported as missing authored content"
    );
    assert_ne!(
        error_code(&reflection),
        "CAPABILITY_PORT_MISSING",
        "a served family never answers a selection failure"
    );
}

/// Content-kind discipline: the provider fabricates no governance/transfer/
/// reflection profile documents.
#[tokio::test]
async fn no_fake_profile_documents_are_fabricated() {
    let env = seed_env();
    let (_core, provider) = open_port(&env).await;
    ensure(provider.as_ref()).await;

    let empty = read_profiles(provider.as_ref(), None).await;
    assert_eq!(
        empty["profiles"],
        json!([]),
        "an unpublished subject has no profiles, invented or otherwise: {empty}"
    );
    let _ = wire(
        &provider
            .generate_reflection(
                &admin(),
                dto(json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "expected_state_digest": "0".repeat(64),
                    "idempotency_key": "k-reflection-no-fake",
                })),
            )
            .await,
    );

    let authored = author(
        provider.as_ref(),
        SOUL_PROFILE_KIND,
        "# Mira\n\nPatient, watchful.",
        "k-personality-no-fake",
    )
    .await;
    assert_eq!(authored["status"], "committed");

    let read = read_profiles(provider.as_ref(), None).await;
    let kinds: Vec<&str> = read["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|profile| profile["profile_kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec![SOUL_PROFILE_KIND], "{read}");
    for fabricated in ["governance", "transfer", "reflection", "soul"] {
        assert!(
            !kinds.contains(&fabricated),
            "no fake `{fabricated}` profile document may exist: {read}"
        );
    }
}

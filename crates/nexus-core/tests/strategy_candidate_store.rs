//! The candidate store's CAS contract, executed through a real `CoreService`:
//! the revision-0 import fallback, the insert at `base_revision: 0`, single-step
//! revision bumps with the embedded document mirror, and the non-mutating
//! typed conflict for a stale base.

use std::path::Path;

use nexus_core::{
    CoreAccess, CoreError, CoreOpenOptions, CoreService, Principal, StrategyCandidateConflictError,
};
use nexus_workflow_ir::{WorkflowDocument, WorkflowMergeKind};
use sqlx::SqlitePool;
use tempfile::TempDir;

mod common;

use common::{seed_home, TestHome};

async fn setup() -> (TempDir, CoreService, Principal) {
    let TestHome {
        _tmp: tmp,
        user_home,
        ..
    } = seed_home("test_creator", "default");
    let core = CoreService::open(CoreOpenOptions {
        user_home: user_home.clone(),
        access: CoreAccess::DirectWriter,
        memory: None,
    })
    .await
    .unwrap();
    let principal = core.active_principal().await.unwrap();
    (tmp, core, principal)
}

/// The whole stored row, so a refusal can be proven to leave every byte alone.
type StoredRow = (String, String, i64, String, String);

async fn stored_row(pool: &SqlitePool, strategy_id: &str) -> Option<StoredRow> {
    sqlx::query_as(
        "SELECT strategy_id, document_json, revision, created_at, updated_at \
         FROM strategy_candidates WHERE strategy_id = ?",
    )
    .bind(strategy_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

fn conflict_of(error: CoreError) -> StrategyCandidateConflictError {
    match error {
        CoreError::StrategyCandidateConflict(conflict) => conflict,
        other => panic!("expected a strategy candidate conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn an_unstored_strategy_reads_the_revision_zero_import_and_persists_nothing() {
    let (_tmp, core, principal) = setup().await;
    let candidate = core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap();

    assert_eq!(candidate.revision, 0);
    assert_eq!(candidate.document.revision, 0);
    assert_eq!(candidate.document.state.to_string(), "candidate");
    assert_eq!(candidate.document.id.as_str(), "novel-writing");
    assert_ne!(candidate.content_hash, "");

    assert!(
        stored_row(core.pool(), "novel-writing").await.is_none(),
        "the canonical read must not persist the import projection"
    );
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_first_write_at_base_zero_inserts_revision_one_and_mirrors_it() {
    let (_tmp, core, principal) = setup().await;
    let committed = core
        .commit_strategy_candidate(&principal, "novel-writing", 0, |document| {
            let mut next = document.clone();
            next.meta.description = "composed".to_string();
            Ok(next)
        })
        .await
        .unwrap();

    assert_eq!(committed.revision, 1);
    assert_eq!(committed.document.revision, 1);
    assert_eq!(committed.document.meta.description, "composed");

    let (_, document_json, revision, _, _) = stored_row(core.pool(), "novel-writing")
        .await
        .expect("the first write inserts the row");
    assert_eq!(revision, 1);
    let stored: WorkflowDocument = serde_json::from_str(&document_json).unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.meta.description, "composed");
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_stale_base_is_refused_with_the_typed_conflict_and_changes_nothing() {
    let (_tmp, core, principal) = setup().await;
    core.commit_strategy_candidate(&principal, "novel-writing", 0, |document| {
        Ok(document.clone())
    })
    .await
    .unwrap();
    let before = stored_row(core.pool(), "novel-writing").await.unwrap();

    let conflict = conflict_of(
        core.commit_strategy_candidate(&principal, "novel-writing", 0, |document| {
            let mut next = document.clone();
            next.meta.description = "must not land".to_string();
            Ok(next)
        })
        .await
        .unwrap_err(),
    );

    assert_eq!(conflict.strategy_id, "novel-writing");
    assert_eq!(conflict.base_revision, 0);
    assert_eq!(conflict.current_revision, 1);
    assert_eq!(conflict.conflicting_path, "$");
    assert_eq!(
        stored_row(core.pool(), "novel-writing").await.unwrap(),
        before,
        "a refused CAS is provably non-mutating"
    );
    core.close().await.unwrap();
}

#[tokio::test]
async fn two_sequential_writes_bump_the_revision_once_each() {
    let (_tmp, core, principal) = setup().await;

    for (base, expected) in [(0_u64, 1_u64), (1, 2)] {
        let committed = core
            .commit_strategy_candidate(&principal, "novel-writing", base, |document| {
                assert_eq!(document.revision, base, "apply sees the base revision");
                Ok(document.clone())
            })
            .await
            .unwrap();
        assert_eq!(committed.revision, expected);
        assert_eq!(committed.document.revision, expected);
    }

    let (_, document_json, revision, _, _) =
        stored_row(core.pool(), "novel-writing").await.unwrap();
    assert_eq!(revision, 2);
    let stored: WorkflowDocument = serde_json::from_str(&document_json).unwrap();
    assert_eq!(stored.revision, 2);
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_second_writer_at_the_pre_bump_revision_is_refused_not_merged() {
    let (_tmp, core, principal) = setup().await;
    let read = core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap();
    core.commit_strategy_candidate(&principal, "novel-writing", read.revision, |document| {
        let mut next = document.clone();
        next.meta.description = "writer b".to_string();
        Ok(next)
    })
    .await
    .unwrap();

    let mut stale = read.document.clone();
    stale.meta.description = "writer a".to_string();
    let conflict = conflict_of(
        core.commit_strategy_candidate(&principal, "novel-writing", read.revision, move |_| {
            Ok(stale)
        })
        .await
        .unwrap_err(),
    );
    assert_eq!(conflict.current_revision, 1);

    let committed = core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap();
    assert_eq!(committed.revision, 1);
    assert_eq!(committed.document.meta.description, "writer b");
    assert_eq!(committed.document.revision, 1);
    core.close().await.unwrap();
}

// Legacy rows: a negative count on a non-quorum merge

/// Rewrite the stored document's first node merge as raw JSON — the bytes an
/// older writer could leave behind, which no fresh write can express.
async fn store_raw_merge(core: &CoreService, merge_json: &str) {
    sqlx::query(
        "UPDATE strategy_candidates \
            SET document_json = json_set(document_json, '$.nodes[0].merge', json(?)) \
          WHERE strategy_id = ?",
    )
    .bind(merge_json)
    .bind("novel-writing")
    .execute(core.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stored_all_merge_with_a_legacy_negative_count_still_reads() {
    let (_tmp, core, principal) = setup().await;
    core.commit_strategy_candidate(&principal, "novel-writing", 0, |document| {
        Ok(document.clone())
    })
    .await
    .unwrap();
    store_raw_merge(&core, r#"{"kind":"all","n":-1}"#).await;

    let candidate = core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap();
    let merge = candidate.document.nodes[0]
        .merge
        .as_ref()
        .expect("the node keeps its merge");
    assert_eq!(merge.kind, WorkflowMergeKind::All);
    assert_eq!(
        merge.n, None,
        "the unused legacy count is normalised away, not served"
    );
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_stored_quorum_merge_with_a_legacy_negative_count_is_still_refused() {
    let (_tmp, core, principal) = setup().await;
    core.commit_strategy_candidate(&principal, "novel-writing", 0, |document| {
        Ok(document.clone())
    })
    .await
    .unwrap();
    store_raw_merge(&core, r#"{"kind":"quorum","n":-1,"m":2}"#).await;

    match core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap_err()
    {
        CoreError::Internal { category } => assert!(
            category.contains("does not decode"),
            "a quorum's negative count must stay undecodable, got {category}"
        ),
        other => panic!("expected the stored-document decode refusal, got {other:?}"),
    }
    core.close().await.unwrap();
}

/// A negative count never reaches the store: the document type a write carries
/// (`commit_strategy_candidate`'s `WorkflowDocument`) refuses the payload at
/// deserialisation. The store-level refusal of an already-stored negative
/// count is `a_stored_quorum_merge_with_a_legacy_negative_count_is_still_refused`.
#[tokio::test]
async fn a_workflow_document_with_a_negative_count_does_not_deserialize() {
    let (_tmp, core, principal) = setup().await;
    let document = core
        .read_strategy_candidate(&principal, "novel-writing")
        .await
        .unwrap()
        .document;
    let mut payload = serde_json::to_value(&document).unwrap();
    payload["nodes"][0]["merge"] = serde_json::json!({"kind": "all", "n": -1});

    assert!(
        serde_json::from_value::<WorkflowDocument>(payload).is_err(),
        "the document contract keeps a merge count unsigned, so no write can carry -1"
    );
    core.close().await.unwrap();
}

// Import: an external partner bundle becomes a revision-1 candidate

/// The strategy id every import fixture declares.
const PARTNER: &str = "partner-fixture";

/// An id the host ships as an embedded preset: not a partner's to claim.
const EMBEDDED: &str = "novel-writing";

/// Write one bundle directory holding a single `preset.yaml` (the fixtures
/// reference no assets, so nothing else belongs in the partner's directory).
fn write_bundle(bundle: &Path, yaml: &str) -> Vec<(String, Vec<u8>)> {
    std::fs::create_dir_all(bundle).unwrap();
    std::fs::write(bundle.join("preset.yaml"), yaml).unwrap();
    bundle_snapshot(bundle)
}

/// Every file under `bundle`, by relative path: an import must read the source
/// and write nothing into it.
fn bundle_snapshot(bundle: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<(String, Vec<u8>)> = std::fs::read_dir(bundle)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect();
    entries.sort();
    entries
}

/// A partner bundle the loader, the shared validator and the static walk all accept.
fn partner_bundle(description: &str) -> String {
    partner_bundle_as(PARTNER, description)
}

/// [`partner_bundle`] under another id, for the id-contract refusals.
fn partner_bundle_as(id: &str, description: &str) -> String {
    format!(
        r#"preset:
  id: {id}
  version: 1
  kind: creator
  description: "{description}"
  requires_capabilities: []
  run_intents: [work_init]
  initial: draft
  terminal: done
states:
  - id: draft
    exit_when: {{ kind: rule }}
    next: review
  - id: review
    exit_when: {{ kind: manual }}
    next: done
  - id: done
    terminal: true
"#
    )
}

/// A bundle the loader accepts but the shared validator refuses: two states
/// share an id, so the imported document carries a duplicate node.
fn duplicate_state_bundle() -> String {
    format!(
        r#"preset:
  id: {PARTNER}
  version: 1
  kind: creator
  description: "duplicate state fixture"
  requires_capabilities: []
  run_intents: [work_init]
  initial: draft
  terminal: done
states:
  - id: draft
    exit_when: {{ kind: rule }}
    next: done
  - id: draft
    exit_when: {{ kind: rule }}
    next: done
  - id: done
    terminal: true
"#
    )
}

/// A bundle the loader and the shared validator accept: a judged state with two labeled
/// branches and no `default` edge. I-000416 makes it simulatable — both outcomes are entered one
/// level and reported as collapsed — so this is the now-valid shape, not a refusal fixture.
fn no_default_judge_bundle() -> String {
    format!(
        r#"preset:
  id: {PARTNER}
  version: 1
  kind: creator
  description: "unsimulatable fixture"
  requires_capabilities: []
  run_intents: [work_init]
  initial: draft
  terminal: done
states:
  - id: draft
    exit_when:
      kind: llm_judge
    next:
      - label: left
        target: left_branch
      - label: right
        target: right_branch
  - id: left_branch
    exit_when: {{ kind: rule }}
    next: done
  - id: right_branch
    exit_when: {{ kind: rule }}
    next: done
  - id: done
    terminal: true
"#
    )
}

fn import_refusal(error: CoreError) -> serde_json::Value {
    match error {
        CoreError::InputValidation { details } => details,
        other => panic!("expected an import refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn importing_a_partner_bundle_stores_revision_one_and_approves_with_its_trajectory() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join(PARTNER);
    let before = write_bundle(&bundle, &partner_bundle("original bytes"));

    let imported = core
        .import_strategy_candidate(&principal, &bundle)
        .await
        .unwrap();

    assert_eq!(imported.candidate.revision, 1);
    assert_eq!(imported.candidate.document.revision, 1);
    assert_eq!(imported.candidate.document.id.as_str(), PARTNER);
    assert_eq!(
        imported.trajectory.ir_content_hash, imported.candidate.content_hash,
        "the returned trajectory must be the walk of the stored bytes"
    );
    let (_, document_json, revision, _, _) = stored_row(core.pool(), PARTNER).await.unwrap();
    assert_eq!(revision, 1, "an import creates revision 1");
    let stored: WorkflowDocument = serde_json::from_str(&document_json).unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.id.as_str(), PARTNER);

    let content_hash = imported.candidate.content_hash.clone();
    let snapshot = core
        .approve_strategy(&principal, PARTNER, 1, Some(imported.trajectory))
        .await
        .unwrap();
    assert_eq!(snapshot.content_hash.as_str(), content_hash);
    assert_eq!(snapshot.candidate_revision, 1);
    assert!(
        snapshot.pins.is_empty(),
        "an imported preset document pins nothing"
    );

    assert_eq!(
        bundle_snapshot(&bundle),
        before,
        "the source bundle is read in place, never copied or edited"
    );
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_second_import_of_the_same_strategy_is_the_typed_conflict_and_changes_nothing() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join(PARTNER);
    write_bundle(&bundle, &partner_bundle("original bytes"));
    core.import_strategy_candidate(&principal, &bundle)
        .await
        .unwrap();
    let stored_before = stored_row(core.pool(), PARTNER).await.unwrap();

    let before = write_bundle(&bundle, &partner_bundle("different bytes"));
    let conflict = conflict_of(
        core.import_strategy_candidate(&principal, &bundle)
            .await
            .unwrap_err(),
    );

    assert_eq!(conflict.strategy_id, PARTNER);
    assert_eq!(conflict.base_revision, 0, "import always aims at base 0");
    assert_eq!(conflict.current_revision, 1);
    assert_eq!(
        stored_row(core.pool(), PARTNER).await.unwrap(),
        stored_before,
        "a refused import rewrites nothing"
    );
    assert_eq!(bundle_snapshot(&bundle), before);
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_bundle_that_does_not_load_is_refused_as_a_bundle_before_any_row_exists() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join("broken-bundle");
    let before = write_bundle(&bundle, "preset:\n  id: broken\n");

    let error = core
        .import_strategy_candidate(&principal, &bundle)
        .await
        .unwrap_err();

    match error {
        CoreError::InvalidInput { field, .. } => assert_eq!(field, "bundle"),
        other => panic!("expected a bundle input refusal, got {other:?}"),
    }
    assert!(stored_row(core.pool(), PARTNER).await.is_none());
    assert_eq!(bundle_snapshot(&bundle), before);
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_document_the_shared_validator_refuses_is_the_invalid_document_refusal() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join(PARTNER);
    let before = write_bundle(&bundle, &duplicate_state_bundle());

    let details = import_refusal(
        core.import_strategy_candidate(&principal, &bundle)
            .await
            .unwrap_err(),
    );

    assert_eq!(details["code"], "preset_import_refused");
    assert_eq!(details["reason"], "invalid_document");
    let violations = details["violations"].as_array().unwrap();
    assert!(
        violations.iter().any(|violation| violation
            .as_str()
            .is_some_and(|text| text.contains("duplicate") && text.contains("draft"))),
        "the validator's violations travel with the refusal: {violations:?}"
    );
    assert!(stored_row(core.pool(), PARTNER).await.is_none());
    assert_eq!(bundle_snapshot(&bundle), before);
    core.close().await.unwrap();
}

#[tokio::test]
async fn a_no_default_judge_bundle_imports_with_its_branches_collapsed() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join(PARTNER);
    write_bundle(&bundle, &no_default_judge_bundle());

    let imported = core
        .import_strategy_candidate(&principal, &bundle)
        .await
        .expect("a judge with declared outcomes and no default is simulatable");

    assert_eq!(imported.candidate.revision, 1);
    assert_eq!(
        imported.trajectory.collapsed_nodes,
        ["left_branch", "right_branch"],
        "both declared outcomes are entered one level"
    );
    assert_eq!(
        imported.trajectory.nodes_visited,
        ["draft"],
        "the judge has no followed default edge"
    );
    assert_eq!(imported.trajectory.stubbed_judges, ["draft"]);
    assert!(
        stored_row(core.pool(), PARTNER).await.is_some(),
        "the simulatable candidate is stored"
    );
    core.close().await.unwrap();
}

/// The walk's typed refusal survives an ambiguous judge: two walkable `default` edges. The preset
/// importer cannot project that shape (the loader validates one entry, and the adapter emits at
/// most one `default` per state), so the document is exercised directly at the walk.
#[tokio::test]
async fn a_document_the_walk_cannot_simulate_is_refused_with_its_reason() {
    let two_defaults: WorkflowDocument = serde_json::from_value(serde_json::json!({
        "ir_version": 0,
        "id": "ambiguous-judge",
        "version": 1,
        "revision": 1,
        "state": "candidate",
        "meta": {
            "description": "two walkable defaults",
            "kind": "creator",
            "run_intents": [],
            "requires_capabilities": []
        },
        "entry": "draft",
        "terminal": ["done"],
        "nodes": [
            {"id": "draft", "kind": "outer_state", "effect_class": "pure", "exit_when": {"kind": "llm_judge"}},
            {"id": "left_branch", "kind": "outer_state", "effect_class": "pure"},
            {"id": "right_branch", "kind": "outer_state", "effect_class": "pure"},
            {"id": "done", "kind": "terminal", "effect_class": "pure"}
        ],
        "edges": [
            {"id": "draft->left_branch", "from": "draft", "to": "left_branch", "kind": "default"},
            {"id": "draft->right_branch", "from": "draft", "to": "right_branch", "kind": "default"},
            {"id": "left_branch->done", "from": "left_branch", "to": "done", "kind": "linear"},
            {"id": "right_branch->done", "from": "right_branch", "to": "done", "kind": "linear"}
        ],
        "nests": [],
        "assets": [],
        "signals": [],
        "roles": [],
        "effect_summary": "pure",
        "provenance": {"source": "compose"}
    }))
    .expect("fixture is a valid document");

    let error = nexus_workflow_simulate::simulate_document(&two_defaults)
        .expect_err("two walkable defaults are ambiguous");
    assert_eq!(
        error,
        nexus_workflow_simulate::SimulationError::JudgeBranch {
            node: "draft".into(),
            count: 2
        }
    );
    assert!(
        error.to_string().contains("at most one is allowed"),
        "the walk's own refusal travels with the reason: {error}"
    );
}

#[tokio::test]
async fn a_bundle_declaring_an_embedded_preset_id_is_refused_by_name() {
    let (tmp, core, principal) = setup().await;
    let bundle = tmp.path().join(EMBEDDED);
    let before = write_bundle(&bundle, &partner_bundle_as(EMBEDDED, "shadow fixture"));

    let details = import_refusal(
        core.import_strategy_candidate(&principal, &bundle)
            .await
            .unwrap_err(),
    );

    assert_eq!(details["code"], "preset_import_refused");
    assert_eq!(details["reason"], "reserved_strategy_id");
    assert_eq!(
        details["strategy_id"], EMBEDDED,
        "the refusal names the id the bundle claimed: {details}"
    );
    assert!(stored_row(core.pool(), EMBEDDED).await.is_none());
    assert_eq!(bundle_snapshot(&bundle), before);
    core.close().await.unwrap();
}

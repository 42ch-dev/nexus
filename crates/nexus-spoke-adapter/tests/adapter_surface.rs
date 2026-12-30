// contract — docs/specs/architecture/spoke-adapter-architecture.md.
//! v1.191 P1 T8: request-bound construction at the port surface

/// `v1191_holder_ports`: the KE-bearing families are served by a *scoped*
/// adapter ([`NexusAdapter::new`]) and cannot be reached through the host
/// metadata/tools construction ([`NexusAdapter::new_host`]), whose KE ports
/// fail closed with the `read_scope_missing` marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1191_holder_ports_scoped_and_host_constructions_are_distinct() {
    use nexus_knowledge::world_kb::knowledge_entry::KnowledgeOwnerRef;
    use nexus_knowledge::world_kb::KnowledgeReadScope;
    use nexus_spoke_adapter::{
        HydrationHandle, KnowledgeEntryPort, KnowledgeHydrationPort, KnowledgeViewPort,
        NexusAdapter, Principal, Scope, SpokeRejectCode, SpokeResult,
    };
    use std::collections::HashMap;

    fn assert_read_scope_missing<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) {
        match result {
            SpokeResult::Reject(r) => {
                assert_eq!(
                    r.code,
                    SpokeRejectCode::InternalError,
                    "{context}: got {r:?}"
                );
                assert_eq!(
                    r.details
                        .as_ref()
                        .and_then(|d| d.get("read_scope_missing"))
                        .and_then(serde_json::Value::as_bool),
                    Some(true),
                    "{context}: the refusal must carry the missing-scope marker"
                );
            }
            SpokeResult::Ok(_) => {
                panic!("{context}: a host-only adapter must not read knowledge")
            }
        }
    }

    fn accepts_optional_view_ports(adapter: &(impl KnowledgeViewPort + KnowledgeHydrationPort)) {
        let _: &dyn KnowledgeViewPort = adapter;
        let _: &dyn KnowledgeHydrationPort = adapter;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("test.db");
    let pool = nexus_local_db::open_pool(&db_path).await.expect("pool");
    nexus_local_db::run_migrations(&pool)
        .await
        .expect("migrations");

    let scope = KnowledgeReadScope::creator_management(
        vec![KnowledgeOwnerRef::world("wld_surface")],
        Vec::new(),
    );
    let scoped = NexusAdapter::new(pool.clone(), scope);
    assert!(
        scoped.read_scope().is_some(),
        "the KE-capable construction keeps its bound selection"
    );
    accepts_optional_view_ports(&scoped);

    let host = NexusAdapter::new_host(pool);
    assert!(
        host.read_scope().is_none(),
        "the host construction binds no knowledge scope"
    );
    accepts_optional_view_ports(&host);

    assert_read_scope_missing(
        host.get_knowledge_entry("kb_any").await,
        "KnowledgeEntryPort::get_knowledge_entry",
    );
    assert_read_scope_missing(
        host.get_knowledge_view_section_catalog("kb_any", 1).await,
        "KnowledgeViewPort::get_knowledge_view_section_catalog",
    );

    let principal = Principal {
        display_name: None,
        extensions: HashMap::new(),
        principal_id: "principal-surface".try_into().expect("principal id"),
    };
    let wire_scope = Scope {
        cognition: None,
        entry_ids: None,
        entry_types: None,
        extensions: None,
        fork_id: None,
        scope_id: "wld_surface".into(),
        source_id: None,
        timeline_event_ids: None,
        timeline_scale: None,
        viewpoint: None,
    };
    let handle = HydrationHandle {
        entry_id: "kb_any".into(),
        revision: 1,
        section_id: "summary".to_string().try_into().expect("section id"),
        label: "Summary".to_string().try_into().expect("label"),
        byte_size: 0,
        byte_range: None,
        digest: None,
    };
    assert_read_scope_missing(
        host.read_knowledge_hydration_span(&principal, &wire_scope, &handle)
            .await,
        "KnowledgeHydrationPort::read_knowledge_hydration_span",
    );
}

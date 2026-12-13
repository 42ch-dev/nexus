//! The embedded registry snapshot must only advertise capability IDs this
//! binary can resolve.
//!
//! `nexus.registry.refresh` reports the snapshot length as `capabilityCount`.
//! A catalog-only or otherwise unbound ID in the snapshot makes that count
//! claim an executable surface the binary does not have, so each snapshot id
//! must resolve through either the core host-tool registry or the
//! orchestration capability registry.
//!
//! This target runs with the crate's maximal feature cohort (`execution` +
//! `compute` + `provider-host` + `connect-client`), so it proves resolution in
//! that cohort only; a cohort without `owner` cannot bind the host-tool half.

#[test]
fn registry_snapshot_ids_resolve() {
    let host_tools = nexus_core::owner::capabilities::host_tool_registry();
    let orchestration = nexus_capability::CapabilityRegistry::with_builtins();

    let unresolved: Vec<&str> =
        nexus_capability::builtins::registry::REGISTRY_SNAPSHOT_CAPABILITIES
            .iter()
            .copied()
            .filter(|id| host_tools.lookup(id).is_none() && orchestration.get(id).is_none())
            .collect();

    assert!(
        unresolved.is_empty(),
        "registry snapshot advertises unbound capability ids: {unresolved:?}"
    );
}

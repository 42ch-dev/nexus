# nexus-capability — Private Capability Port Contract

The single owner of the capability port and error contract: the `Capability`
trait, `CapabilityError`, `CapabilityOrigin`, `ToolPolicy`, the prompt port
(`PromptExecutor`, `PromptRequest`, `PromptResult`,
`PromptPermissionScope`), the workspace ports (`WorkspaceExecutor`,
`WorkspaceStateProvider`), `DaemonToolDispatch`, and
`resolve_session_cancellation`. The registry, builtins and admission/scan/watch
machinery live in this crate (moved from `nexus-orchestration` in v249 C2);
quality-loop scheduling still lives in `nexus-orchestration`
(`crates/nexus-orchestration/src/quality_loop.rs`).

## Key Rules

- **Private, not SDK.** `publish = false`. It is not part of any public module
  SDK or wire schema, and no consumer may re-export it as a compatibility
  shim; every consumer imports these items directly from `nexus-capability`.
- **Ports only.** No engine, WASM host or executor implementation lives here;
  the real production `PromptExecutor` remains daemon-owned. The registry,
  builtins and admission/scan/watch machinery live in this crate; only
  quality-loop scheduling remains in `nexus-orchestration`
  (`crates/nexus-orchestration/src/quality_loop.rs`).
- **Same signatures, same variants.** Port signatures and `CapabilityError`
  variants are the extraction contract; do not invent a second error type or
  widen variant sets here.
- **Fail-closed cancellation.** `resolve_session_cancellation` never mints a
  token; an unregistered run refuses with
  `CapabilityError::CancellationUnavailable`.

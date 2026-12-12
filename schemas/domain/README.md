# Domain Wire Schemas

**Wire** domain entity JSON Schemas (platform-observed via HTTP bodies and sync bundles). Aligned with platform `data-model-v1.md`.

**Not** the Rust `nexus-domain` crate (retired). Logic crates import generated types from `nexus-contracts`:

- Creator → `nexus-creator`
- User / Pairing → wire schema here; generated types in `nexus-contracts` (platform-owned logic lives in `nexus-platform`)
- Narrative / KB on wire → `nexus-narrative`, `nexus-knowledge`, etc.

**Layout:** [schemas-directory-layout.md](../../docs/specs/architecture/schemas-directory-layout.md) §3.3.

## Schemas

### DeltaBundle (`bundle.schema.json`)
Envelope for delta operations (world_sync, memory_sync, publish_metadata). 13+ required fields per bundle-envelope-schema-v1.md §5.

### Creator (`creator.schema.json`)
First-class creative agent (user-owned or agent-registered) with style profile and experience tracking. §5.2

### Pairing (`pairing.schema.json`)
Creator <-> User association record with pairing source and audit history. §5.2A

### World (`world.schema.json`)
Narrative universe with time_policy (manual/owner_driven/event_driven), visibility, and fork support. §5.3

### WorldMembership (`world-membership.schema.json`)
Creator-World bridge with role, permissions, and membership status. §5.4

### ActorRef (`actor-ref.schema.json`)
Closed Creator | Character identity sum (`actor_kind` discriminant; exact prefixed ids).

### Character (`character.schema.json`)
Durable Creator-owned Character bearer (v1.184). Distinct from KnowledgeEntry `block_type=character`.

### ActorWorldBinding (`actor-world-binding.schema.json`)
Character↔World association (1..n active bindings). Distinct from WorldMembership.

### KnowledgeOwnerRef (`knowledge-owner-ref.schema.json`)
Closed World | Character | ActorWorldBinding owner union for KnowledgeEntry wire metadata.

### TimelineEvent (`timeline-event.schema.json`)
Canonical timeline event with causality, sequence, and affected knowledge entries. §5.6

### MemoryItem (`memory.schema.json`)
Structured memory item (canon/working/experience) with embedding and source refs. §5.8

### StoryManifest (`story-manifest.schema.json`)
Platform manifest for story chapters/arcs with summary and manuscript storage info. §5.9

### ForkBranch (`fork-branch.schema.json`)
World branch fork metadata (`parent_branch_id`, `forked_from_event_id`). §5.7 — referenced by `platform/world-fork-response`.

### SyncCommand (`sync-command.schema.json`)
Business action command with audit attribution and origin tracking. §5.10

### OutboxEntry (local Rust only)

Outbox queue rows are **not** in `schemas/`; type `OutboxEntry` lives in `crates/nexus-contracts/src/local/domain/outbox_entry.rs` (platform does not observe outbox shape on wire). See [schemas-external-consumer-boundary.md](../../docs/specs/architecture/schemas-external-consumer-boundary.md).

## Common Types

All domain schemas import reusable types from `schemas/common/common.schema.json`:
- Identifiers (WorldId, CreatorId, UserId, TimelineEventId, BundleId, CommandId, WorkspaceId)
- Enums (ManuscriptPhase, TimePolicy, Visibility, BlockType, MemoryType, BundleType) — all aligned with data-model-v1.md §7
- Timestamps (ISO 8601 / RFC 3339 UTC)

## Value Objects

- `schemas/common/source-anchor.schema.json`: SourceAnchor for story provenance. §6.1
- `schemas/common/version-ref.schema.json`: VersionRef for baseline versioning. §6.2

## Validation

Run: `pnpm run validate-schemas`

# nexus-creator — Creator Aggregate + Local Identity

Creator aggregate root and local identity management. Provides the local
creator profile and identity IDs (`LocalIdentity`, `is_valid_creator_id`,
`generate_local_id`) used by the CLI. Registration challenge-response
verification lives in `nexus-cloud-sync::platform_client::verify_creator`.

## Key Rules

- **Contracts-first**: all public types come from `nexus-contracts`. Do not
  hand-write duplicate Creator or Identity DTOs.
- Local-only crate — no cloud/HTTP transport. Cloud registration lives in
  `nexus-cloud-sync::platform_client`.

## Dependencies

- `nexus-contracts` (generated types)

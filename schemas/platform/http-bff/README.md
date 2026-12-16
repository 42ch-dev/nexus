# Platform HTTP BFF Wire Schemas

Request/response JSON Schemas for **platform BFF HTTP** bodies (`nexus-platform` observes these on the wire).

- **Not** daemon API (`/v1/daemon/*`) — those DTOs are in `crates/nexus-contracts/src/local/`.
- V1.20 removed **daemon proxies** for world/explore; clients call **platform HTTP** directly. Schemas here remain wire contracts for platform.
- V1.62 (2026-06-23) moved these files from flat `schemas/platform/` into `schemas/platform/http-bff/` (consumer-scope split from `platform/sync/`).

## Files (34)

| File | Role |
| --- | --- |
| `context-assembly-v1.schema.json` | Context Assembly request/response retained for deferred direct platform cloud context assembly and CLI local in-process context assembly |
| `creator-runtime-policy-response.schema.json` | `GET /creators/:id/runtime-policy` 200 response body |
| `explore-ai-answer-request.schema.json` | Explore AI grounded Q&A request body |
| `explore-ai-answer-response.schema.json` | Explore AI grounded Q&A response with optional citations envelope |
| `explore-ai-summary-request.schema.json` | Explore AI summarization request body |
| `explore-ai-summary-response.schema.json` | Explore AI summarization response |
| `explore-browse-request.schema.json` | `POST /v1/explore/browse` read-only directory-style listing request |
| `explore-creator-card.schema.json` | Public creator projection for Explore / creator-profile read APIs |
| `explore-feed-response.schema.json` | Paginated Explore results for browse and search responses |
| `explore-hit.schema.json` | Single browse/search result row for Explore read APIs |
| `explore-search-request.schema.json` | `POST /v1/explore/search` read-only full-text style query |
| `me-entitlements-response.schema.json` | `GET /me/entitlements` 200 response body |
| `memory-web-list-request.schema.json` | Memory web read list/filter request |
| `memory-web-list-response.schema.json` | Paginated memory web read response |
| `notifications-inbox-item.schema.json` | Single inbox notification row |
| `notifications-list-request.schema.json` | Notifications list request |
| `notifications-list-response.schema.json` | Paginated notifications list response |
| `notifications-mark-read-request.schema.json` | Mark-notifications-read request (explicit ids or `mark_all`) |
| `notifications-mark-read-response.schema.json` | Mark-read mutation response |
| `official-creator-quota-response.schema.json` | `GET /official-creator/quota` 200 response body |
| `publish-chapter-request.schema.json` | `POST /v1/publish/chapters` single-chapter publish request |
| `publish-history-entry.schema.json` | Single publish history row |
| `publish-history-request.schema.json` | `POST /v1/publish/history` paginated history request |
| `publish-history-response.schema.json` | `POST /v1/publish/history` response body |
| `publish-story-request.schema.json` | `POST /v1/publish/story` publish request |
| `publish-story-response.schema.json` | `POST /v1/publish/story` response body |
| `social-graph-feed-request.schema.json` | Personalized social/activity feed request |
| `social-graph-feed-response.schema.json` | Paginated personalized social feed response |
| `social-graph-relationship-request.schema.json` | Social graph mutation request (follow/unfollow/favorite/unfavorite) |
| `social-graph-relationship-response.schema.json` | Social graph mutation response envelope |
| `world-fork-request.schema.json` | `POST /v1/worlds/fork` request body |
| `world-fork-response.schema.json` | `POST /v1/worlds/fork` response body (created `ForkBranch` record) |
| `world-snapshot-request.schema.json` | `POST /v1/worlds/snapshot` request body |
| `world-snapshot-response.schema.json` | `POST /v1/worlds/snapshot` response body (snapshot anchor and revision metadata) |

**Consumer:** `@42ch/nexus-contracts` (npm) + `nexus-cloud-sync` Rust HTTP client.

**Layout spec:** [schemas-directory-layout.md](../../../docs/specs/architecture/schemas-directory-layout.md) §3.1.

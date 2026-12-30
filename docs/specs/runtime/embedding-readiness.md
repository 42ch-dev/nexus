# Embedding Readiness Contract

## Scope

the embedding identity tuple, the fail-closed derived-index protocol, the `EmbeddingProvider` trait seam, the `NoEmbeddings` OSS posture, and the platform injection contract. Governs the `crates/nexus-embedding/` contract crate. **No OSS embedding execution.**

## Current state

> **Status:** Normative — readiness-contract form; posture user-locked 2026-09-02 (grill-me). Review-chain locks (product-manager → architect, 2026-09-02) are recorded inline as **Lock** notes.
> **Document class:** Master
> **Scope:** the embedding identity tuple, the fail-closed derived-index protocol, the `EmbeddingProvider` trait seam, the `NoEmbeddings` OSS posture, and the platform injection contract. Governs the `crates/nexus-embedding/` contract crate. **No OSS embedding execution.**
> **Coordinates with:** [local-cloud-crate-architecture.md](../../../.agents/adr/archived/architecture/2026-09-21-local-cloud-crate-architecture.md) (historical record), [world-kb-runtime-architecture.md](../architecture/world-kb-runtime-architecture.md), [spoke-adapter-architecture.md](../architecture/spoke-adapter-architecture.md)

### 0. Document Position

This spec is the durable, tracked SSOT for the embedding readiness contract. It records locked contract facts — identity semantics, fail-closed verdicts, trait shape, crate placement — not iteration archaeology. The runtime trigger ("first embedding/vector feature start") moves to the platform era (DF-78) behind this contract; this contract does **not** ship DF-78.

### 1. Posture (user-locked, 2026-09-02 grill-me)

Embeddings are a **Nexus Platform-provided advanced feature**. The OSS product ships **no embedding execution**: no provider implementation, no API-key configuration surface, no local model downloads. **Users never research embedding API wiring** — when embeddings arrive, the platform supplies them; the OSS side consumes them through the contract defined here.

**User-visible consequence: none.** No CLI flag, config key, daemon route, or docs that ask an OSS user to pick a provider, paste an API key, or download a model. When embeddings arrive, the platform supplies them; OSS consumes them through this contract.

**Who this is for**

| Audience | This spec's job |
|----------|-----------------|
| OSS lore / memory authors | Never see an embedding config surface. |
| Nexus Platform implementers | Implement `EmbeddingProvider` and inject it; own all config. |
| Future DF-78 / Creator Memory consumers | Depend on the contract; do not invent a second identity or fail-closed rule. |

### 2. Embedding identity

**Lock (architect):** the identity tuple is

```text
EmbeddingIdentity = (provider_id, model_id, model_version, dim)
```

- `provider_id` — stable identifier of the serving provider (platform-side namespace).
- `model_id` — the provider's model identifier.
- `model_version` — provider-owned opaque version token. It **MUST change whenever the served weights change** — fine-tune, quantization, truncation, or any other alteration of vector semantics. This subsumes research `research-opengameagent.md` §7 P0-2's `provider/model/weights/dim` tuple: weights identity is folded into `model_version` rather than carried as a separate component; the fail-closed semantics the research requires are unchanged.
- `dim` — declared vector dimension.

Semantics (normative):

- Every derived vector index records the identity it was built with (the **populate stamp**).
- Identity comparison is structural equality over all four components; **any** component difference invalidates the index.
- On mismatch, the verdict evidence names the changed component(s) — `IdentityComponent::{ProviderId, ModelId, ModelVersion, Dim}` — so operators see *why* a rebuild is required.
- **Serialization:** identity and protocol types are plain Rust types with **no `serde` derives this iteration** (Lock — architect): no storage or wire consumer exists yet; adding serde later is additive and breaks nothing. Index persistence schema lands with the first platform-era consumer.

Rationale (research §7 P0-2): mixing vectors from different models/versions silently corrupts similarity semantics; the only safe behavior is explicit rebuild.

### 3. Derived-index protocol (fail-closed)

A derived vector index is **rebuildable data**; the authoritative store is the World KB (lore entries) / memory fragments. Protocol:

1. **Populate**: the platform-era consumer embeds entries and writes index records, each stamped with `EmbeddingIdentity`; completing a populate pass writes the index's **populate stamp** (identity + scope-completeness marker).
2. **Verify** (before any vector read): `verify_index(expected, index) -> IndexVerdict`

   ```text
   IndexVerdict = Usable | RebuildRequired(RebuildReason) | Unavailable
   RebuildReason = IdentityMismatch(IdentityMismatch) | IncompleteScope
   ```

   - `Usable` — the populate stamp's identity equals the expected identity and the scope is complete.
   - `RebuildRequired(IdentityMismatch(..))` — any identity component differs; evidence names the changed component(s). **Fail-closed: no vector read is served from a stale index.**
   - `RebuildRequired(IncompleteScope)` — the populate stamp matches but the scope is incomplete (populate interrupted or partial).
   - `Unavailable` — no provider, or **no populate stamp at all** (index never built).
   - An absent expected identity (`None` — no provider in the composition root, e.g. `NoEmbeddings`) yields `Unavailable` regardless of the index state: an unverified store is never served.

3. **Rebuild**: explicit, consumer-driven re-embed after `RebuildRequired`. Never automatic on the read path.
4. **Lexical fallback is explicit**: when the verdict is not `Usable`, the caller decides keyword-only operation and must be able to *state* it (trace/inspector note). The protocol never silently degrades.

**Empty-index lock (architect — resolves the draft §3 open lock):** an index whose populate stamp matches the expected identity and whose scope is complete is `Usable` **even with zero vector records** — a freshly scoped world legitimately has no entries, and forcing `RebuildRequired` on empty is a liveness trap (rebuild produces the same empty index). Bare absence of records **without** a populate stamp is `Unavailable` ("no index at all"), not `RebuildRequired`. Fail-closed is preserved: the populate stamp is the verification anchor, so an unverified store is never served.

### 4. `EmbeddingProvider` trait (seam)

**Lock (architect) — trait shape:**

```rust
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn identity(&self) -> &EmbeddingIdentity;
    fn configured_identity(&self) -> Option<&EmbeddingIdentity> {
        let id = self.identity();
        id.is_configured().then_some(id)
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError>;
}
```

- **Async, object-safe.** The platform implementation is network-backed; a synchronous trait would be a stopgap the platform era would have to replace. `async_trait` is the workspace-pinned, repo-standard mechanism (used by `nexus-spoke-adapter`, `nexus-knowledge`, …), keeps the trait object-safe for `Arc<dyn EmbeddingProvider>` sharing, and adds no new external dependency. `Send + Sync` supertraits are required: the provider is shared across async daemon tasks.
- **`configured_identity()` default helper.** Returns `Some(self.identity())` when `self.identity().is_configured()` holds and `None` when unconfigured (including OSS `NoEmbeddings`), allowing readiness bridges and verifiers (`verify_stamp` / `verify_index`) to observe an absent provider without relying on sentinel fields.
- **OSS ships `NoEmbeddings`** — the only implementation in this repo — returning `None` from `configured_identity()` and `EmbeddingError::Unavailable` from `embed()`. It documents the OSS posture and lets consumers be written against the trait before the platform lands.
- **Platform injection point (no OSS config surface):** the platform constructs its provider and injects it as `Arc<dyn EmbeddingProvider>` at the **daemon composition root**, passing it into the moment-context-assembly / future memory consumers. Provider construction, credentials, endpoints, and model selection are owned **entirely platform-side**. The OSS config surface gains **nothing**: no config keys, no environment variables, no CLI flags, no docs referencing providers, API keys, provider URLs, or model downloads. When no platform injection exists, the constructed value is `NoEmbeddings`.
- `dim` is part of identity; providers must not return vectors whose length ≠ declared `dim` (the verifier treats this as corruption → `RebuildRequired`).

### 5. Contract crate placement

**Lock (architect):** new workspace crate **`crates/nexus-embedding/`** — a neutral, dependency-light contract crate confirmed over relocation into an existing seam.

Rationale (dep-graph facts): the two planned consumers are lore activation (`nexus-moment-context-assembly`, DF-78 era) and Creator Memory (`nexus-creator-memory`, which already reserves `memory_item.embedding_ref`). `nexus-creator-memory` does **not** depend on `nexus-knowledge`; hosting the contract in `nexus-knowledge` would pull that crate's weight (`tokio`, `uuid`, `spoke-schemas`, `async-trait`) into Creator Memory's graph for a pure-types contract. A dedicated zero-heavy-dep crate lets both consumers depend on the contract without cross-domain coupling.

Dependency posture (normative):

- Allowed dependencies: workspace-pinned **`async-trait`** (trait shape, §4) and **`thiserror`** (`EmbeddingError`). Both are already workspace-pinned — no new external dependency.
- **No `serde`** this iteration (§2); plain Rust types only.
- The crate compiles and tests with **zero I/O**; no daemon route, no DB migration, no runtime caller executes `embed()` in OSS. `nexus-creator-memory` depends on `nexus-embedding` solely to bridge `EmbeddingIdentity` / `IndexVerdict` into `RetrievalReadiness` and to evict stale `memory_embedding_vectors` partitions; `NoEmbeddings` remains the sole in-repo implementation and no OSS CLI, config, or environment variable configures embeddings.

### 6. Consumers

| Role | Authoritative store | Derived index | Current status |
|------|--------------------|---------------|----------------|
| Lore activation (DF-78, platform era) | World KB entries | World-scoped lore vector index | **Consumer (planned)** — contract only; no MCA / activation wiring |
| Creator Memory (`nexus-creator-memory`) | `memory_records` / `kb_key_blocks` (`embedding_ref` seam reserved in `memory_item.rs`) | `memory_embedding_vectors` | **Readiness bridge and eviction wired** — bridges `EmbeddingIdentity`/`IndexVerdict` to `RetrievalReadiness` and supports stale-partition eviction; zero OSS `embed()` execution |
| OSS `NoEmbeddings` | — | — | **Seam occupant, not a consumer** — only in-repo impl; returns `Unavailable`; `RetrievalReadiness.vector` stays `Unavailable` in OSS |

No additional consumer is in scope. OSS CLI, daemon, and MCA paths must not call `embed()`.

### 7. Non-goals

- No wire DTOs, no DB migrations, no daemon routes (storage schema lands with the first real consumer).
- No provider implementation beyond `NoEmbeddings` in this repo.
- No user-facing embedding config (API keys, provider URLs, model downloads, model-id pickers).
- No DF-78 vector lore activation and no Creator Memory embedding wiring (platform / later era).
- No similarity/search algorithm lock-in (platform-era consumer choice); the contract governs identity + lifecycle, not ANN strategy.
- No OSS-side injection/config ownership — those stay platform-side.
- No serde/serialization schema this iteration — additive when a storage consumer exists.

### 8. Roadmap close (product)

When this contract is implemented, the embedding readiness item is closeable: the Done-definition (identity invalidates the index; mismatch is fail-closed; lexical fallback is explicit) is satisfied in contract form. DF-78 stays open behind this contract; the runtime trigger moves with it to the platform era.

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `crates/nexus-embedding/`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.

# ADR: Experience Aggregation Uses an Explicit Memory-Kind List

Status: implemented — `nexus_creator_memory::experience_aggregation::EXPERIENCE_MEMORY_KINDS` is the fixed list of kinds filtered by `collect_experience_entries`.
Date: 2026-12-18
Scope: Experience aggregation filtering in nexus-creator-memory.

## Problem

Experience aggregation must include only experience-bearing memory kinds (`story_summary`, `review_note`, `character_note`, `world_building`, `plot_outline`, `theme_analysis`) and exclude `personality_core` and `research_material`. Deriving that subset from `MemoryKind` requires const generics or a macro to iterate enum variants; a runtime list of all kinds still needs an explicit exclusion rule.

## Decision

`EXPERIENCE_MEMORY_KINDS` stays a hardcoded `&[&str]` array in `experience_aggregation.rs`. `collect_experience_entries` filters long-term memories against this array. The tests `experience_kinds_includes_all_expected` and `experience_kinds_excludes_non_experience` pin the list.

## Alternatives considered

- **Derive the list from `MemoryKind` via const generics or a macro.** Rejected: variant reflection adds macro/const-generics machinery for a short, stable list and would still need a rule for which kinds count as experience.
- **Filter `MemoryKind::all_as_strings()` by excluding non-experience kinds.** Rejected: it adds a derived exclusion path for no benefit over the explicit list and can silently include a newly added kind.
- **Move the classification into a wire schema.** Rejected: the distinction is an aggregation policy in this crate, not a persisted contract field.

## Consequences

Adding or reclassifying a memory kind requires updating `EXPERIENCE_MEMORY_KINDS` and its tests. In exchange, aggregation has no macro dependency and its included kinds are directly auditable.

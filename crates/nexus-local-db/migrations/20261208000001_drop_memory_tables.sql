-- v241 S5b: Drop the ten retired memory tables.
--
-- ADR 2026-12-14-memory-retirement-before-mindcore (implemented): S5a removed the
-- last runtime code that named these tables and both drop gates read zero.
-- Only the ten retired Creator, Character and binding-metadata tables drop; the
-- ten MindCore shared tables (memory_spaces, memory_subjects, memory_grants,
-- memory_candidates, memory_records, memory_profiles, memory_receipts,
-- memory_provider_meta, memory_journal, memory_reflections) are kept for
-- mindcore-sqlite's SqliteMemoryRepository.
--
-- Restore-verified state.db backup taken before this migration:
-- .mstar/sdd/memory-mindcore-0.4/backup/state.db.pre-s5b-20261229.bak
-- (sha256 290452b73d05f98a4a3e095630e393ba2669cad5b8e6c507ecd672c2d20e8bbf).
--
-- Guarded so a host restored from an older backup replays idempotently.

-- Retired table trigger families: guard_*, outbox_* and the character revision bump.
DROP TRIGGER IF EXISTS guard_memory_fragments_insert;
DROP TRIGGER IF EXISTS guard_memory_fragments_update;
DROP TRIGGER IF EXISTS guard_memory_fragments_delete;
DROP TRIGGER IF EXISTS guard_memory_pending_review_insert;
DROP TRIGGER IF EXISTS guard_memory_pending_review_update;
DROP TRIGGER IF EXISTS guard_memory_pending_review_delete;
DROP TRIGGER IF EXISTS guard_memory_soul_narratives_insert;
DROP TRIGGER IF EXISTS guard_memory_soul_narratives_update;
DROP TRIGGER IF EXISTS guard_memory_soul_narratives_delete;
DROP TRIGGER IF EXISTS guard_soul_meta_insert;
DROP TRIGGER IF EXISTS guard_soul_meta_update;
DROP TRIGGER IF EXISTS guard_soul_meta_delete;
DROP TRIGGER IF EXISTS guard_character_memory_fragments_insert;
DROP TRIGGER IF EXISTS guard_character_memory_fragments_update;
DROP TRIGGER IF EXISTS guard_character_memory_fragments_delete;
DROP TRIGGER IF EXISTS guard_character_memory_pending_review_insert;
DROP TRIGGER IF EXISTS guard_character_memory_pending_review_update;
DROP TRIGGER IF EXISTS guard_character_memory_pending_review_delete;
DROP TRIGGER IF EXISTS guard_character_soul_narratives_insert;
DROP TRIGGER IF EXISTS guard_character_soul_narratives_update;
DROP TRIGGER IF EXISTS guard_character_soul_narratives_delete;
DROP TRIGGER IF EXISTS guard_character_soul_meta_insert;
DROP TRIGGER IF EXISTS guard_character_soul_meta_update;
DROP TRIGGER IF EXISTS guard_character_soul_meta_delete;
DROP TRIGGER IF EXISTS outbox_memory_fragments_insert;
DROP TRIGGER IF EXISTS outbox_memory_fragments_update;
DROP TRIGGER IF EXISTS outbox_memory_fragments_delete;
DROP TRIGGER IF EXISTS outbox_memory_pending_review_insert;
DROP TRIGGER IF EXISTS outbox_memory_pending_review_update;
DROP TRIGGER IF EXISTS outbox_memory_pending_review_delete;
DROP TRIGGER IF EXISTS outbox_memory_soul_narratives_insert;
DROP TRIGGER IF EXISTS outbox_memory_soul_narratives_update;
DROP TRIGGER IF EXISTS outbox_memory_soul_narratives_delete;
DROP TRIGGER IF EXISTS outbox_soul_meta_insert;
DROP TRIGGER IF EXISTS outbox_soul_meta_update;
DROP TRIGGER IF EXISTS outbox_soul_meta_delete;
DROP TRIGGER IF EXISTS outbox_character_memory_fragments_insert;
DROP TRIGGER IF EXISTS outbox_character_memory_fragments_update;
DROP TRIGGER IF EXISTS outbox_character_memory_fragments_delete;
DROP TRIGGER IF EXISTS outbox_character_memory_pending_review_insert;
DROP TRIGGER IF EXISTS outbox_character_memory_pending_review_update;
DROP TRIGGER IF EXISTS outbox_character_memory_pending_review_delete;
DROP TRIGGER IF EXISTS outbox_character_soul_narratives_insert;
DROP TRIGGER IF EXISTS outbox_character_soul_narratives_update;
DROP TRIGGER IF EXISTS outbox_character_soul_narratives_delete;
DROP TRIGGER IF EXISTS outbox_character_soul_meta_insert;
DROP TRIGGER IF EXISTS outbox_character_soul_meta_update;
DROP TRIGGER IF EXISTS outbox_character_soul_meta_delete;
DROP TRIGGER IF EXISTS bump_character_memory_fragments_revision;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_admissions_insert;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_admissions_update;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_admissions_delete;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_objects_insert;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_objects_update;
DROP TRIGGER IF EXISTS guard_remote_binding_memory_objects_delete;

-- The ten retired tables only (eight Creator/Character + two binding metadata).
DROP TABLE IF EXISTS memory_fragments;
DROP TABLE IF EXISTS memory_pending_review;
DROP TABLE IF EXISTS memory_soul_narratives;
DROP TABLE IF EXISTS soul_meta;
DROP TABLE IF EXISTS character_memory_fragments;
DROP TABLE IF EXISTS character_memory_pending_review;
DROP TABLE IF EXISTS character_soul_narratives;
DROP TABLE IF EXISTS character_soul_meta;
DROP TABLE IF EXISTS remote_binding_memory_admissions;
DROP TABLE IF EXISTS remote_binding_memory_objects;

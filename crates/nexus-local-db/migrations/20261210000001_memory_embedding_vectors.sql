-- MindCore 0.5.0 vector cache table (`mindcore-sqlite` 0001_init.sql) plus
-- its Nexus writer-protocol guard/outbox family (ADR 2026-11-21 criterion 4a).
--
-- One row per `(record_id, identity_hash)`: the stored vector for one retained
-- record at one revision under one serving embedder identity. `record_revision`
-- is a freshness field, not part of the key: a read is a hit only when the row
-- still carries the revision and serving dimension the caller asked for. The
-- blob is little-endian IEEE 754 binary32 components with no header and no
-- quantization. Nexus alone owns this DDL; the columns and constraints match
-- the published release so the shared tables stay column-identical.

CREATE TABLE IF NOT EXISTS memory_embedding_vectors (
    record_id       TEXT NOT NULL,
    identity_hash   TEXT NOT NULL,
    -- `INTEGER` affinity keeps a fractional value as REAL, so `typeof` enforces integral storage.
    record_revision INTEGER NOT NULL
                    CHECK (typeof(record_revision) = 'integer' AND record_revision > 0),
    dim             INTEGER NOT NULL CHECK (typeof(dim) = 'integer' AND dim > 0),
    -- Little-endian IEEE 754 binary32 components: no header, no quantization. `typeof` guards
    -- against a text value whose `length()` would count characters instead of bytes.
    vector          BLOB NOT NULL CHECK (typeof(vector) = 'blob' AND length(vector) = 4 * dim),
    PRIMARY KEY (record_id, identity_hash)
);

CREATE INDEX IF NOT EXISTS memory_embedding_vectors_identity
    ON memory_embedding_vectors (identity_hash);

-- ── Writer-protocol guards (cooperative core-table shape) ──

CREATE TRIGGER IF NOT EXISTS guard_memory_embedding_vectors_insert
BEFORE INSERT ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  SELECT RAISE(ABORT, 'WRITER_FENCED')
  WHERE COALESCE(nexus_writer_protocol(), 0) != 1
     OR NOT EXISTS (
         SELECT 1
         FROM core_writer_registration r
         INNER JOIN core_workspace_gate g ON g.pk = 1
         WHERE r.writer_id = nexus_writer_id()
           AND r.migration_epoch = g.migration_epoch
           AND r.migration_epoch = nexus_migration_epoch()
           AND (
             r.mode IN ('direct', 'migration')
             OR (
               r.mode = 'engine'
               AND r.engine_epoch IS NOT NULL
               AND r.engine_epoch = g.engine_epoch
               AND r.engine_epoch = nexus_engine_epoch()
             )
           )
     );
END;

CREATE TRIGGER IF NOT EXISTS guard_memory_embedding_vectors_update
BEFORE UPDATE ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  SELECT RAISE(ABORT, 'WRITER_FENCED')
  WHERE COALESCE(nexus_writer_protocol(), 0) != 1
     OR NOT EXISTS (
         SELECT 1
         FROM core_writer_registration r
         INNER JOIN core_workspace_gate g ON g.pk = 1
         WHERE r.writer_id = nexus_writer_id()
           AND r.migration_epoch = g.migration_epoch
           AND r.migration_epoch = nexus_migration_epoch()
           AND (
             r.mode IN ('direct', 'migration')
             OR (
               r.mode = 'engine'
               AND r.engine_epoch IS NOT NULL
               AND r.engine_epoch = g.engine_epoch
               AND r.engine_epoch = nexus_engine_epoch()
             )
           )
     );
END;

CREATE TRIGGER IF NOT EXISTS guard_memory_embedding_vectors_delete
BEFORE DELETE ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  SELECT RAISE(ABORT, 'WRITER_FENCED')
  WHERE COALESCE(nexus_writer_protocol(), 0) != 1
     OR NOT EXISTS (
         SELECT 1
         FROM core_writer_registration r
         INNER JOIN core_workspace_gate g ON g.pk = 1
         WHERE r.writer_id = nexus_writer_id()
           AND r.migration_epoch = g.migration_epoch
           AND r.migration_epoch = nexus_migration_epoch()
           AND (
             r.mode IN ('direct', 'migration')
             OR (
               r.mode = 'engine'
               AND r.engine_epoch IS NOT NULL
               AND r.engine_epoch = g.engine_epoch
               AND r.engine_epoch = nexus_engine_epoch()
             )
           )
     );
END;

-- ── Outbox family: one event per vector-cache mutation ──

CREATE TRIGGER IF NOT EXISTS outbox_memory_embedding_vectors_insert
AFTER INSERT ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'memory_embedding_vectors', NEW.record_id || ':' || NEW.identity_hash, CAST(NEW.record_revision AS TEXT), 'insert', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_memory_embedding_vectors_update
AFTER UPDATE ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'memory_embedding_vectors', NEW.record_id || ':' || NEW.identity_hash, CAST(NEW.record_revision AS TEXT), 'update', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_memory_embedding_vectors_delete
AFTER DELETE ON memory_embedding_vectors
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'memory_embedding_vectors', OLD.record_id || ':' || OLD.identity_hash, CAST(OLD.record_revision AS TEXT), 'delete', nexus_writer_id());
END;

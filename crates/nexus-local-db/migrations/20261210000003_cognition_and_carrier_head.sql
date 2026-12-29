-- MindCore 0.5.0 per-record cognition history and carrier head (ADR 2026-11-21
-- criteria 4c + 6).
--
-- Carrier content stays in `kb_key_blocks`: `modules.cognition.records` holds
-- the current view and `revision` is its CAS head. `cognition_records` keeps
-- every appended record in storage order (`append_seq`), matching MindCore
-- 0.5.0's shape without a `knowledge_entries` foreign key, and
-- `cognition_carrier_heads` tracks the head sequence per carrier. Nexus alone
-- owns this DDL; the cooperative core-table guard/outbox family matches
-- `memory_journal` and `memory_absorb_decisions`.

CREATE TABLE IF NOT EXISTS cognition_records (
    collection         TEXT NOT NULL,
    entry_id           TEXT NOT NULL,
    append_seq         INTEGER NOT NULL CHECK (append_seq > 0),
    record_id          TEXT NOT NULL,
    payload            TEXT NOT NULL,
    append_prior_shape INTEGER CHECK (append_prior_shape IN (0, 1, 2, 3)),
    PRIMARY KEY (collection, entry_id, append_seq),
    UNIQUE (collection, entry_id, record_id)
);

CREATE TABLE IF NOT EXISTS cognition_carrier_heads (
    collection TEXT NOT NULL,
    entry_id   TEXT NOT NULL,
    head_seq   INTEGER NOT NULL DEFAULT 0 CHECK (head_seq >= 0),
    PRIMARY KEY (collection, entry_id)
);

-- ── Writer-protocol guards (cooperative core-table shape) ──

CREATE TRIGGER IF NOT EXISTS guard_cognition_records_insert
BEFORE INSERT ON cognition_records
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

CREATE TRIGGER IF NOT EXISTS guard_cognition_records_update
BEFORE UPDATE ON cognition_records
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

CREATE TRIGGER IF NOT EXISTS guard_cognition_records_delete
BEFORE DELETE ON cognition_records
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

CREATE TRIGGER IF NOT EXISTS guard_cognition_carrier_heads_insert
BEFORE INSERT ON cognition_carrier_heads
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

CREATE TRIGGER IF NOT EXISTS guard_cognition_carrier_heads_update
BEFORE UPDATE ON cognition_carrier_heads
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

CREATE TRIGGER IF NOT EXISTS guard_cognition_carrier_heads_delete
BEFORE DELETE ON cognition_carrier_heads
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

-- ── Outbox family: one event per cognition/carrier-head mutation ──

CREATE TRIGGER IF NOT EXISTS outbox_cognition_records_insert
AFTER INSERT ON cognition_records
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_records', NEW.collection || ':' || NEW.entry_id || ':' || NEW.append_seq, NULL, 'insert', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_cognition_records_update
AFTER UPDATE ON cognition_records
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_records', NEW.collection || ':' || NEW.entry_id || ':' || NEW.append_seq, NULL, 'update', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_cognition_records_delete
AFTER DELETE ON cognition_records
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_records', OLD.collection || ':' || OLD.entry_id || ':' || OLD.append_seq, NULL, 'delete', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_cognition_carrier_heads_insert
AFTER INSERT ON cognition_carrier_heads
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_carrier_heads', NEW.collection || ':' || NEW.entry_id, NULL, 'insert', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_cognition_carrier_heads_update
AFTER UPDATE ON cognition_carrier_heads
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_carrier_heads', NEW.collection || ':' || NEW.entry_id, NULL, 'update', nexus_writer_id());
END;

CREATE TRIGGER IF NOT EXISTS outbox_cognition_carrier_heads_delete
AFTER DELETE ON cognition_carrier_heads
FOR EACH ROW
BEGIN
  INSERT INTO core_changes (world_id, resource_kind, resource_id, resource_revision, change_kind, writer_id)
  VALUES ('', 'cognition_carrier_heads', OLD.collection || ':' || OLD.entry_id, NULL, 'delete', nexus_writer_id());
END;

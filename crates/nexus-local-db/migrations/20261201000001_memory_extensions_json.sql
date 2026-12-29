-- mindcore 0.4.0 writes `extensions_json` on every candidate/record insert (0027_memory_extensions.sql).
-- Same column definition as upstream so the shared tables stay column-identical.
ALTER TABLE memory_candidates
  ADD COLUMN extensions_json TEXT NOT NULL DEFAULT '{}'
  CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object');
ALTER TABLE memory_records
  ADD COLUMN extensions_json TEXT NOT NULL DEFAULT '{}'
  CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object');

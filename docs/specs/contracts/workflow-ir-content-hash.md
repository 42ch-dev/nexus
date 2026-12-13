# Workflow IR `content_hash`

## Scope

Defines the `content_hash` of a Workflow IR document (`WorkflowDocument`): the identity that
Strategy approval and Apply bind, the bytes it covers, how those bytes are framed, and the
output encoding. It does not define hash-membership policy (which members *should*
participate) — it records the members the current implementation feeds.

This is **not** the Delta bundle digest. That one is SHA-256 over `deltas[]`, documented in
[`canonical-hash.md`](canonical-hash.md); the two pages describe different hashes that happen
to share a field name.

## Current state

**Status**: Master
**Document class**: Contract
**Coordinates with**: [`orchestration/strategy-composition.md`](../orchestration/strategy-composition.md) §1 (identity), [`canonical-hash.md`](canonical-hash.md) (different digest)

### Inputs and framing

`content_hash(document)` (`crates/nexus-workflow-ir/src/canonical.rs:45`) builds three byte
segments and feeds each one to BLAKE3 in this fixed order: `ir`, `assets`, `nests`.

1. **`ir`** — the document serialized to JSON, with the top-level `content_hash` member
   removed (`canonical.rs:49`) and every object's keys sorted recursively
   (`canonical.rs:99-114`), then written by `serde_json::to_string` as compact UTF-8 JSON
   (`canonical.rs:51`). Removing the member is what makes the hash not an input to itself.
2. **`assets`** — one hash per referenced asset: `WorkflowAssetRef.content_hash` is required;
   a missing value is [`CanonicalHashError::MissingMemberHash`] naming `assets[<id>]`, never
   an omission (`canonical.rs:54-59`, `:88-96`). The hashes are sorted ascending and joined
   with `\n` (`canonical.rs:94`, `:75`).
3. **`nests`** — one hash per nest binding whose `expansion` is `expand_in_candidate`; a
   resolved child without `content_hash` is `MissingMemberHash` naming `nests[<id>]`
   (`canonical.rs:60-71`). Sorted ascending and joined with `\n` (`canonical.rs:76`).
   Nested members themselves are covered through the document body, so no second copy of
   their IR is fed. A `defer_until_apply` child is unresolved by contract and contributes no
   identity input before Apply; whether it should enter the identity after Apply is
   **undecided** and not defined here.

An empty asset or nest set contributes a zero-length segment, framed like any other.

Each segment is length-prefixed before hashing so a member boundary cannot be forged by
concatenation (`canonical.rs:80-85`): a little-endian `u64` tag length, the tag bytes
(`b"ir"`, `b"assets"`, `b"nests"`), a little-endian `u64` payload length, then the payload
bytes.

### Output

`blake3::Hasher::finalize().to_hex()` — 64 lowercase hex characters, no algorithm prefix and
no `0x` (`canonical.rs:77`).

### Golden vector

Exactly one document, hashed with `ir` + one asset + one expanded nest:

```json
{
  "ir_version": 0,
  "id": "probe",
  "version": 1,
  "revision": 0,
  "state": "candidate",
  "meta": {
    "description": "hash probe",
    "kind": "creator",
    "run_intents": [],
    "requires_capabilities": []
  },
  "entry": "a",
  "terminal": ["b"],
  "nodes": [
    {"id": "a", "kind": "outer_state", "effect_class": "read", "exit_when": {"kind": "rule"}},
    {"id": "b", "kind": "terminal", "effect_class": "pure"}
  ],
  "edges": [{"id": "a->b", "from": "a", "to": "b", "kind": "linear"}],
  "nests": [
    {
      "id": "n1",
      "parent_node": "a",
      "expansion": "expand_in_candidate",
      "pin_policy": "exact",
      "child": {
        "kind": "pattern",
        "registry_id": "registry",
        "version": "1",
        "content_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
      }
    }
  ],
  "assets": [
    {
      "id": "templates/a.md",
      "path": "templates/a.md",
      "kind": "template",
      "content_hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    }
  ],
  "signals": [],
  "roles": [],
  "effect_summary": "read",
  "provenance": {"source": "compose"}
}
```

Golden digest: `8546966b1b7e419fae3216a171fa262ac030721b1c441bf315c9baa7411c6753`

The unit test `golden_vector_matches_documented_digest` reads this page, parses the JSON block
above, and asserts its hash equals the digest line, so the page and the implementation cannot
drift apart. `one_changed_byte_changes_the_digest` proves the digest is sensitive.

### Not decided here

Whether a `defer_until_apply` child enters the identity once Apply records its hash, and any
other membership change, is an owner decision. The schema states that a hash-membership change
requires an `ir_version` bump (`schemas/daemon-api/orchestration/workflow-document.schema.json`,
`ir_version` description).

## Invariants

- `content_hash` is never part of its own input.
- A resolved asset or expanded nest child without a hash is an error, never silently skipped.
- Object key order, asset order, and nest order do not change the digest.
- Member boundaries are length-prefixed; concatenation cannot forge them.
- A `defer_until_apply` child contributes nothing before Apply.
- The digest is BLAKE3 over the three segments above — not SHA-256, and not the Delta bundle digest.

## Where it lives

- Implementation and golden-vector test: `crates/nexus-workflow-ir/src/canonical.rs`.
- Public export: `crates/nexus-workflow-ir/src/lib.rs`.
- Field definition: `schemas/daemon-api/orchestration/workflow-document.schema.json`
  (`content_hash` and `ir_version`), generated at
  `crates/nexus-contracts/src/generated/daemon_api/orchestration/workflow_document.rs`.
- Delta bundle digest (different hash): [`canonical-hash.md`](canonical-hash.md).

## Change obligations

- Changing an input segment, its order, its framing, or the output encoding updates this page,
  the golden vector, and `crates/nexus-workflow-ir/src/canonical.rs` in the same change; a
  hash-membership change also bumps `ir_version`.
- Any independent implementation must reproduce the golden vector byte for byte.

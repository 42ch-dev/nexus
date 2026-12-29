# Memory Retirement — Retired Surface Inventory and Placeholder Record

## Scope

The memory surfaces Nexus owns today — `nexus-creator-memory`, the `nexus-core` memory module, the memory schemas, the `/v1/daemon` memory routes, the memory database tables, the web memory surface and the `creator memory` CLI family — what each one answers to, and the contract that keeps the product answering while those surfaces retire behind a MindCore-backed port. This page states the present inventory and the placeholder answer for the interval in which a surface no longer owns semantics but still has to respond. It does not describe MindCore's internal model, World KB semantics, or the Creator memory product vocabulary (see [Creator Memory SOUL Lifecycle](../creator/creator-memory-soul-lifecycle.md) and [Spoke Memory Provider Binding](spoke-memory-provider-binding.md)).

## Current state

> **Status:** Active inventory, revised for plan `memory-mindcore-0.4`: S2, S4, S5a and S5b have landed, S3 was skipped and Q1 retired, so S4 was the entry stage and the placeholder was never implemented. S5b dropped only the ten retired tables and kept the ten MindCore shared tables. All six surface kinds are inventoried below with a reproducible count.
> **Document class:** Master
> **Scope:** The Nexus-owned memory surface, its consumer counts, the retirement stages and the placeholder contract that a future stage may use to replace memory semantics.
> **Related:** [Spoke Memory Provider Binding](spoke-memory-provider-binding.md), [Rust Core Service Boundary](rust-core-service-boundary.md), [Daemon API Consumers](../contracts/daemon-api-consumers.md), [Local DB Schema](../runtime/local-db-schema.md), [Embedding Readiness](../runtime/embedding-readiness.md).

Nexus owns no memory semantics after S5b. `crates/nexus-creator-memory` is the product-facing port with five product dependents, and its implementation is `nexus_creator_memory::mindcore::MindcoreMemoryPort` over the published MindCore release. `crates/nexus-core/src/memory.rs` holds the adapter that turns provider records into memory fragments; the provider crate, the conformance crate and the binding and selection modules are deleted. The released MindCore crates are declared only by `crates/nexus-creator-memory/Cargo.toml`; the direction this page paved is recorded in `.agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md`.

The six kinds and their totals: four crates or modules, 39 schema files (38 under `schemas/daemon-api/`, one domain schema), 17 route rows reached from 16 web call sites, 10 live memory tables, one UI route with seven query hooks, and 25 CLI subcommands across three enum blocks. Each total comes from the command printed beside it in `## Surface inventory`; a number the command does not print is stale.

## Invariants

- **One direction of dependency.** Product crates depend on `nexus-creator-memory`; nothing in the product names a MindCore type. A retirement stage moves provider-ward first and product-ward last, and no stage reverses that order.
- **The HTTP layer is the only placeholder seam.** `MEMORY_ROUTES` in `apps/nexus-service/src/memory.ts` answers for every memory read, and the web surface renders what the service answers. A UI-only empty state is not a placeholder: it cannot be told apart from a healthy pipeline with no rows.
- **DDL stays Nexus-owned.** `crates/nexus-local-db/migrations/` remains the only writer of `state.db` DDL and stays append-only with its writer-registration guards; no stage hands migration authority to another repository.
- **The MindCore repository is out of bounds.** No stage edits, copies from, or vendors MindCore sources, and no page here assumes its internal model — only that a provider port can be implemented behind the product-facing pipeline.
- **A table leaves only when the drop gate reads zero.** No table is dropped while any surviving consumer names it, reads it or writes it; the gate in `### 4. Database tables` is the check, and the exit is `names=0 reads=0 writes=0` for every dropped name. A route row leaves only when its consumer count reaches zero.
- **A destructive drop needs a verified backup.** The migrations are append-only and have no down path, so dropping a table is a separate change with a restore-verified `state.db` backup as its precondition, and the migration test's expected-table list changes in that change and no earlier.
- **The placeholder status code is retired, not decided.** Q1 was closed unanswered when S3 was skipped; this page keeps the candidate answers and one recommendation, and no stage may pick a code by implementing first.
- **Every count on this page comes from the command's output.** The commands are part of the contract, not illustration.

## Where it lives

- `crates/nexus-creator-memory/`, `crates/nexus-embedding/`, `crates/nexus-knowledge/` — the crates; `crates/nexus-core/src/memory.rs` — the core memory module.
- `schemas/daemon-api/memory/`, `schemas/daemon-api/characters/{memory,soul,tom}/`, `schemas/domain/memory.schema.json` — the wire and domain schemas.
- `apps/nexus-service/src/memory.ts` — `MEMORY_ROUTES`; `docs/specs/contracts/daemon-api-consumers.md` — the endpoint-to-consumer map.
- `crates/nexus-local-db/migrations/` — the memory tables; `crates/nexus-local-db/src/` — their local consumers; `crates/nexus-local-db/tests/migrations_apply.rs` — the expected-table list.
- `apps/web/src/App.tsx`, `apps/web/src/pages/memory-page.tsx`, `apps/web/src/components/memory/`, `apps/web/src/api/queries.ts`, `apps/web/src/lib/nexus/browser-client.ts` — the web surface.
- `apps/nexus42/src/commands/creator/{memory,character,soul}.rs` — the CLI families; root `Cargo.toml` — the workspace member list; `.github/workflows/ci.yml` — the package selectors.
- `.agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md` — the direction record; `tooling/check-docs-specs.py` — the corpus guard.

## Change obligations

- **Surface change.** Adding, moving or removing a memory surface reruns its kind's command and updates the row and the total in the same change. A row for a deleted surface is deleted, never annotated.
- **Stage lands.** A stage that completes moves its rows out of this page in the same change, because the page describes the present state; the record of the decision stays in the ADR.
- **Placeholder answer changes.** A change to the answer in `## Placeholder contract` updates [Daemon API Consumers](../contracts/daemon-api-consumers.md) and [Daemon API Surface Conventions](../runtime/daemon-api-surface-conventions.md) in the same change.
- **Table retires.** Dropping a memory table takes the gate at zero for that name, a restore-verified `state.db` backup, an append-only migration, the matching edit to `crates/nexus-local-db/tests/migrations_apply.rs`, and the removal of the row here — one change, and it is not the same change that removes the code that names the table.
- **Page retires.** When S5b has landed and another page describes the port, delete this page; do not keep a history sibling. The ADR moves to `implemented/` in S5b, not later.

## Surface inventory

### 1. Crates and modules

`find` over `crates/<crate>/src` prints the source-line total per surface and the manifests naming each surface as a dependency.

```bash
cd "$(git rev-parse --show-toplevel)"
for c in nexus-creator-memory nexus-embedding nexus-knowledge; do
  printf '%-26s src=%-6s deps=%s\n' "$c" \
    "$(find "crates/$c/src" -name '*.rs' | xargs wc -l | tail -1 | awk '{print $1}')" \
    "$(git grep -lE "^$c *= *\{" -- '*/Cargo.toml' | grep -v "/$c/Cargo.toml" | wc -l)"
done
printf '%-26s src=%s\n' crates/nexus-core/src/memory.rs "$(wc -l < crates/nexus-core/src/memory.rs)"
```

| Surface | Source lines | Manifest dependents | Stage |
|---|---|---|---|
| `crates/nexus-creator-memory` | 7,952 | 5 — `nexus-core`, `nexus-capability`, `nexus-core-node`, `nexus-execution`, `nexus42` | S4 (landed) |
| `crates/nexus-core/src/memory.rs` | 4,873 | — (module of `nexus-core`) | S5a (landed) |
| `crates/nexus-embedding` | 591 | 0 — no manifest names it | not staged (S3 skipped) |
| `crates/nexus-knowledge` | 6,070 | 9 | not staged |

Two rows need their boundary stated rather than implied. `nexus-embedding` ships a contract with zero execution and zero consumer, so a placeholder is its whole lifecycle; with S3 skipped nothing answers for it and it is not staged. `nexus-knowledge` is the adjacent knowledge surface, not the memory pipeline: it keeps its nine dependents and no stage here touches it, and it is listed so a reader does not mistake "memory retired" for "knowledge retired".

### 2. Schemas

The wire schemas are split by route family, so four directories carry them; the domain schema is one file.

```bash
for d in memory characters/memory characters/soul characters/tom; do
  printf '%-38s %s\n' "schemas/daemon-api/$d" "$(find "schemas/daemon-api/$d" -name '*.json' | wc -l)"
done
printf '%-38s %s\n' daemon-api-total \
  "$(find schemas/daemon-api/{memory,characters/memory,characters/soul,characters/tom} -name '*.json' | wc -l)"
printf '%-38s %s\n' domain "$(ls schemas/domain/memory.schema.json | wc -l)"
printf '%-38s %s\n' total "$(( $(find schemas/daemon-api/{memory,characters/memory,characters/soul,characters/tom} -name '*.json' | wc -l) + 1 ))"
```

| Surface | Files | Route rows it backs | Stage |
|---|---|---|---|
| `schemas/daemon-api/memory/` | 16 | The 7 Creator-scoped memory rows | not staged |
| `schemas/daemon-api/characters/memory/` | 15 | The 7 Character-scoped memory rows | not staged |
| `schemas/daemon-api/characters/soul/` | 2 | `POST …/soul/reflect` | not staged |
| `schemas/daemon-api/characters/tom/` | 5 | `POST …/tom`, `GET …/tom` | not staged |
| `schemas/domain/memory.schema.json` | 1 | none — no route in these four directories references `MemoryItem`; it feeds the platform sync and BFF contracts | not staged |

The generated `nexus-contracts` Rust types and `@42ch/nexus-contracts` are the consumers of all 38 wire files. File counts exceed route rows because a row carries a request, a response, and often a query and a page type: `memory/` holds 16 files for 7 rows, `characters/memory/` 15 for 7.

No stage here retires a schema file, and that is a decision rather than an omission: every route row stays `keep`, the port preserves the wire contract the page's placeholder analysis depends on, and a file leaves only with the last route row naming it. The domain schema is a different object — it carries the Nexus `MemoryItem` semantics (`memory_type`, `MemoryKind`, `MemoryStatus`) into the platform sync and BFF contracts, not into any memory route, so retiring it would change platform wire shapes and needs its own decision.

### 3. HTTP endpoints

The route array is the endpoint truth; the merged consumer map already counts file hits per path, so this page cites it instead of recounting.

```bash
printf 'routes=%s map-rows=%s counted=%s deferred=%s\n' \
  "$(grep -cE "method: '(GET|POST|DELETE)'," apps/nexus-service/src/memory.ts)" \
  "$(grep -c 'family=memory' docs/specs/contracts/daemon-api-consumers.md)" \
  "$(grep 'family=memory' docs/specs/contracts/daemon-api-consumers.md | grep -c ' web=[1-9]')" \
  "$(grep 'family=memory' docs/specs/contracts/daemon-api-consumers.md | grep -c ' web=0 ')"
grep 'family=memory' docs/specs/contracts/daemon-api-consumers.md \
  | sed -E 's/^(GET|POST|DELETE) +([^ ]+) +family=memory +schema=[a-z]+ +web=([0-9]+).*/\1 \2 web=\3/'
```

| Method | Path (normalized) | Map file hits | Disposition | Stage |
|---|---|---|---|---|
| POST | `/v1/daemon/characters/{param}/memory/pending-review` | 2 | keep | S4 |
| GET | `/v1/daemon/characters/{param}/memory/pending-review` | 0 (deferred to POST) | keep | S4 |
| GET | `/v1/daemon/characters/{param}/memory/pending-review/count` | 2 | keep | S4 |
| DELETE | `/v1/daemon/characters/{param}/memory/pending-review/{param}` | 2 | keep | S4 |
| POST | `/v1/daemon/characters/{param}/memory/review` | 2 | keep | S4 |
| GET | `/v1/daemon/characters/{param}/memory/fragments` | 2 | keep | S4 |
| POST | `/v1/daemon/characters/{param}/memory/fragments/{param}:promote` | 2 | keep | S4 |
| POST | `/v1/daemon/characters/{param}/soul/reflect` | 2 | keep | S4 |
| POST | `/v1/daemon/characters/{param}/tom` | 2 | keep | S4 |
| GET | `/v1/daemon/characters/{param}/tom` | 0 (deferred to POST) | keep | S4 |
| POST | `/v1/daemon/memory/pending-review` | 5 | keep | S4 |
| GET | `/v1/daemon/memory/pending-review` | 0 (deferred to POST) | keep | S4 |
| GET | `/v1/daemon/memory/pending-review/count` | 5 | keep | S4 |
| DELETE | `/v1/daemon/memory/pending-review/{param}` | 5 | keep | S4 |
| POST | `/v1/daemon/memory/review` | 4 | keep | S4 |
| GET | `/v1/daemon/memory/fragments` | 6 | keep | S4 |
| POST | `/v1/daemon/memory/soul/reflect` | 5 | keep | S4 |

The map counts **files that mention a path**, so 14 rows carry a positive count and 3 rows are not their path's first row and defer to it; every row reports `nexus42=0`, because the CLI reaches these operations through the core rather than over `/v1/daemon`. Two rows answer `201` (`POST …/memory/pending-review`); every other row keeps the family default. The three Character `soul/reflect` and `tom` rows print `schema=characters` in the map because its prefix rule matches `/v1/daemon/characters/` first; their files sit in `characters/soul/` and `characters/tom/` per the previous section.

### 4. Database tables

Two measurements. The first counts the table names and how many have a local `nexus-local-db` reference; the second is the drop gate — per name, every surviving occurrence, every read and every write outside the migrations.

```bash
all=$(grep -rhoE 'CREATE TABLE (IF NOT EXISTS )?[a-z_]+' crates/nexus-local-db/migrations \
  | sed -E 's/CREATE TABLE (IF NOT EXISTS )?//' | sort -u | grep -iE 'memory|soul|review')
live=$(printf '%s\n' "$all" | grep -viE '(_new|_tombstone)$')
printf 'distinct CREATE names=%s live names=%s\n' \
  "$(printf '%s\n' "$all" | wc -l)" "$(printf '%s\n' "$live" | wc -l)"
local=0; none=0
for t in $live; do
  if git grep -qE "(^|[^a-z_])$t([^a-z_]|$)" -- 'crates/nexus-local-db/src' \
      ':!crates/nexus-local-db/src/version.rs'; then local=$((local+1)); else none=$((none+1)); fi
done
printf 'local-db references=%s no local-db references=%s\n' "$local" "$none"

WRITE='(INSERT[[:space:]]+INTO|UPDATE|DELETE[[:space:]]+FROM)[[:space:]]+'
EXCL=(':!crates/nexus-local-db/migrations' ':!crates/nexus-local-db/src/version.rs')
for t in $live; do
  n=$(git grep -hE "(^|[^a-z_])$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL[@]}" | wc -l)
  w=$(git grep -hE "$WRITE$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL[@]}" | wc -l)
  r=$(git grep -hE "(FROM|JOIN)[[:space:]]+$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL[@]}" \
        | grep -vE "$WRITE$t" | wc -l)
  printf '%-34s names=%-3s reads=%-3s writes=%s\n' "$t" "$n" "$r" "$w"
done
```

The three columns mean: `names` is every line mentioning the name outside the migrations and the schema-version log, including dynamic references a SQL pattern cannot see (a retained-table list, a test helper, a comment); `reads` is `FROM`/`JOIN` lines naming it; `writes` is `INSERT INTO`/`UPDATE`/`DELETE FROM` lines naming it. The observation above scans every consumer, tests included; the two gates below split that scan so a schema assertion cannot be confused with a runtime consumer.

| Table | Cohort | Local references | All consumers (n/r/w) | Runtime only (n/r/w) | Drops in |
|---|---|---|---|---|---|
| `memory_candidates` | MindCore shared | none | 23/17/0 | 0/0/0 | kept |
| `memory_records` | MindCore shared | none | 16/8/7 | 0/0/0 | kept |
| `memory_spaces` | MindCore shared | none | 2/1/0 | 0/0/0 | kept |
| `memory_subjects` | MindCore shared | none | 1/0/0 | 0/0/0 | kept |
| `memory_grants` | MindCore shared | none | 1/0/0 | 0/0/0 | kept |
| `memory_receipts` | MindCore shared | none | 1/0/0 | 0/0/0 | kept |
| `memory_profiles` | MindCore shared | none | 7/3/3 | 0/0/0 | kept |
| `memory_provider_meta` | MindCore shared | none | 4/0/0 | 0/0/0 | kept |
| `memory_journal` | MindCore shared | none | 6/5/0 | 0/0/0 | kept |
| `memory_reflections` | MindCore shared | none | 1/0/0 | 0/0/0 | kept |

The ten retired tables dropped in S5b: the eight Creator and Character tables (`memory_fragments`, `memory_pending_review`, `memory_soul_narratives`, `soul_meta`, `character_memory_fragments`, `character_memory_pending_review`, `character_soul_narratives`, `character_soul_meta`) and the two binding-metadata tables (`remote_binding_memory_admissions`, `remote_binding_memory_objects`), with their guard and outbox trigger families. The ten MindCore shared tables remain, listed above: `mindcore-sqlite`'s `SqliteMemoryRepository` reads and writes them at runtime through `MindcoreMemoryPort`, so no Nexus scan can ever read zero for them and the drop gate applies only to the ten retired names.

The command prints 22 distinct `CREATE` names and 20 created live ones: the two excluded names are rebuild artifacts, not tables — `memory_soul_narratives_new` is the temp table two column-list-copy migrations create and drop, and `memory_receipts_tombstone` is the source table of the receipt rebuild. Ten of those 20 dropped in S5b and the table above lists the ten that remain. Its second block prints the reference split as numbers, not labels: 0 tables have a reference inside `crates/nexus-local-db/src` and 20 have none.

S5a removed every runtime consumer: the retired local-db DAOs, the `creators.rs` retained-list entries, the binding-removal memory probes and the remote binding-metadata SQL. S5b rewrote the two schema-assertion fixtures and dropped the ten retired tables in the same change.

Gate A is the runtime gate. It excludes the migrations, the schema-version log and every test tree, because a test that asserts a table exists is schema evidence, not a consumer: the two assertion fixtures (`crates/nexus-local-db/tests/migrations_apply.rs`, `crates/nexus-local-db/tests/versions_roundtrip.rs`) and the behaviour tests that drive the retired DAOs must survive S5a. Both gates scan the ten retired table names only — the ten kept MindCore shared tables are legitimately referenced and are not gate targets. It exits non-zero while any retired name still has a runtime consumer. Gate A's `names` column scans code only: its post-filter strips comments and string literals before matching, so a `Forbidden` resource label or a schema description that names a retired table is not a runtime consumer. The SQL `reads`/`writes` columns stay raw pattern scans, because a table name inside SQL text is the consumer.

```bash
retired='memory_fragments
memory_pending_review
memory_soul_narratives
soul_meta
character_memory_fragments
character_memory_pending_review
character_soul_narratives
character_soul_meta
remote_binding_memory_admissions
remote_binding_memory_objects'
WRITE='(INSERT[[:space:]]+INTO|UPDATE|DELETE[[:space:]]+FROM)[[:space:]]+'
EXCL_A=(':!crates/nexus-local-db/migrations' ':!crates/nexus-local-db/src/version.rs' ':!**/tests/**')
NONSQL='FAMILY_CHARACTER_FRAGMENTS|FAMILY_CHARACTER_PENDING_REVIEW|lgc:character_memory_fragments'
code_names() {
  git grep -lE "(^|[^a-z_])$1([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_A[@]}" |
    python3 -c '
import re, sys
name, nonsql = sys.argv[1], re.compile(sys.argv[2])
hit = re.compile(r"(^|[^a-z_])" + re.escape(name) + r"([^a-z_]|$)")
total = 0
for path in sys.stdin.read().split():
    state, quote = None, ""
    rust = path.endswith(".rs")
    for raw in open(path, encoding="utf-8", errors="ignore"):
        line = raw.rstrip("\n")
        out, i = [], 0
        while i < len(line):
            c = line[i]
            if state == "block":
                if line.startswith("*/", i):
                    state = None
                    i += 2
                else:
                    i += 1
                continue
            if state == "quote":
                if c == "\\":
                    i += 2
                    continue
                if c == quote:
                    state = None
                i += 1
                continue
            if line.startswith("//", i):
                break
            if line.startswith("/*", i):
                state = "block"
                i += 2
                continue
            if c == chr(34) or c == chr(96) or (c == chr(39) and not rust):
                state, quote = "quote", c
                i += 1
                continue
            if c == chr(39):
                j = i + 1
                if j < len(line) and line[j] == "\\":
                    j += 2
                else:
                    j += 1
                if j < len(line) and line[j] == chr(39):
                    i = j + 1
                    continue
            out.append(c)
            i += 1
        if state == "quote" and quote == chr(39):
            state = None
        if not nonsql.search(line) and hit.search("".join(out)):
            total += 1
print(total)
' "$1" "$NONSQL"
}
fail=0
for t in $retired; do
  n=$(code_names "$t") || { echo "names scan failed: $t" >&2; exit 1; }
  w=$(git grep -hE "$WRITE$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_A[@]}" | wc -l)
  r=$(git grep -hE "(FROM|JOIN)[[:space:]]+$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_A[@]}" \
        | grep -vE "$WRITE$t" | wc -l)
  printf '%-34s names=%-3s reads=%-3s writes=%s\n' "$t" "$n" "$r" "$w"
  if [ "$n" -ne 0 ] || [ "$r" -ne 0 ] || [ "$w" -ne 0 ]; then fail=1; fi
done
printf 'runtime gate: %s\n' "$([ "$fail" -eq 0 ] && echo pass || echo FAIL)"
exit "$fail"
```

Gate B is the same scan with the test trees included, so it also covers the schema-assertion fixtures. It scans the ten retired table names only. It is S5b's pre-drop check and its exit, and both runs come after S5b has rewritten those two fixtures in the same change: the run before the rewrite would fail on an assertion the rewrite is about to change and therefore proves nothing, and the run after the rewrite is what admits the migration.

```bash
retired='memory_fragments
memory_pending_review
memory_soul_narratives
soul_meta
character_memory_fragments
character_memory_pending_review
character_soul_narratives
character_soul_meta
remote_binding_memory_admissions
remote_binding_memory_objects'
WRITE='(INSERT[[:space:]]+INTO|UPDATE|DELETE[[:space:]]+FROM)[[:space:]]+'
EXCL_B=(':!crates/nexus-local-db/migrations' ':!crates/nexus-local-db/src/version.rs')
NONSQL='FAMILY_CHARACTER_FRAGMENTS|FAMILY_CHARACTER_PENDING_REVIEW|lgc:character_memory_fragments|family: character_memory_fragments|"family": "character_memory_fragments"'
fail=0
for t in $retired; do
  n=$(git grep -hE "(^|[^a-z_])$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_B[@]}" | grep -vE "$NONSQL" | wc -l)
  w=$(git grep -hE "$WRITE$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_B[@]}" | wc -l)
  r=$(git grep -hE "(FROM|JOIN)[[:space:]]+$t([^a-z_]|$)" -- 'crates' 'apps' "${EXCL_B[@]}" \
        | grep -vE "$WRITE$t" | wc -l)
  printf '%-34s names=%-3s reads=%-3s writes=%s\n' "$t" "$n" "$r" "$w"
  if [ "$n" -ne 0 ] || [ "$r" -ne 0 ] || [ "$w" -ne 0 ]; then fail=1; fi
done
printf 'full gate: %s\n' "$([ "$fail" -eq 0 ] && echo pass || echo FAIL)"
exit "$fail"
```

Gate A exits 0 on this tree: S5a removed the runtime code named in the `names` column, including the `creators.rs` retained-list entry that read `soul_meta` dynamically. Its code-only `names` filter excludes string literals and comments, so restored resource labels and schema descriptions that mention a retired table do not register as consumers while real code references still do. Gate B exits 0 after S5b rewrote the two assertion fixtures and dropped the ten retired tables in the same change: the pre-drop check is the post-rewrite run, never the pre-rewrite one.

Both gates carry a registered non-SQL exclusion (`NONSQL`): the constant lines `FAMILY_CHARACTER_FRAGMENTS = "character_memory_fragments"` and `FAMILY_CHARACTER_PENDING_REVIEW = "character_memory_pending_review"` in `crates/nexus-core/src/memory.rs`, and the `lgc:character_memory_fragments` legacy external-id prefix (asserted in `crates/nexus-core/tests/memory_review_port.rs`). `FAMILY_CHARACTER_FRAGMENTS` builds legacy `memory_records` external ids (`lgc:character_memory_fragments:<id>`) so old records still resolve; `FAMILY_CHARACTER_PENDING_REVIEW` is the legacy family marker the Character pending-review capture origin writes into `memory_records` structured origin so old and new rows share one family value. Both `character_memory_fragments` and `character_memory_pending_review` tables are already dropped and no SQL reads or writes them. Those identifiers are data compatibility, not table consumers, and a review thread requires keeping them, so the gates exclude those non-SQL lines rather than the constants being obfuscated. Gate B also excludes two legacy-family test fixture literals in `crates/nexus-core/tests/memory_review_port.rs` inside `damaged_legacy_family_fragment_is_reported_not_dropped` (the `family: character_memory_fragments` comment and the JSON literal `"family": "character_memory_fragments"`): they tag legacy external-id fixture data in that test, are legacy-family fixtures rather than table consumers, and are not obfuscated. With these documented non-SQL exceptions, gate A and gate B both exit 0 on this tree.

Both gates are repo-only scans: their `git grep` reaches `crates/` and `apps/` in this repository and nothing else. SQL inside a dependency crate is invisible to them — `mindcore-sqlite`'s `SqliteMemoryRepository` reads and writes the ten shared tables from outside the tree, and no gate run can see it. For the ten retired names that blind spot is empty, because no dependency names them; for the ten shared tables it is the reason a zero from either gate would be a false reading, and why they are kept rather than dropped. The gates admit the drop of the ten retired names only; they say nothing about the shared ten.

No table was dropped before S5b. The eight Creator and Character tables lost their writers in S4 (the port) and their last runtime references in S5a. Six of them were read by the provider's legacy bridge — `memory_fragments`, `character_memory_fragments`, `memory_soul_narratives`, `character_soul_narratives`, `memory_pending_review`, `character_memory_pending_review`. S5a removed those last references: `pending_review_refusal` now answers `NotFound` only, and the Character narrative cache lives in the bearer's `soul_narrative` profile document through the port, so promotion updates that profile instead of deleting legacy rows. The two binding-metadata tables followed the same gate and dropped with the eight in S5b; the ten MindCore shared tables stay.

The pre-S5b backup recorded in the ADR (sha256 `89b4bb75e80b87f3947f0fc3089d6164118421ebb29f861117f518e77b0ca3a7`) is a schema-40 store (103 migrations applied, `db_schema_version` 40) carrying one row in each of the ten shared memory tables, copied with `sqlite3 .backup` and restore-verified (`PRAGMA integrity_check` = `ok`, per-table row counts equal across 72 tables). Applying the drop migration to a restored copy preserves every shared-table row and removes the ten retired tables and their triggers (schema 41).

### 5. UI routes

```bash
comp=$(find apps/web/src/components/memory -name '*.tsx' ! -name '*.test.tsx' | wc -l)
tst=$(find apps/web/src/components/memory -name '*.test.tsx' | wc -l)
rd=$(grep -cE '^export function use(PendingReviews|PendingReviewCount|MemoryFragments|SoulNarrative)\(' apps/web/src/api/queries.ts)
mut=$(grep -cE '^export function use(DeletePendingReview|ReviewMemory|ReflectSoulNarrative)\(' apps/web/src/api/queries.ts)
ch=$(grep -cE '^ *`/v1/daemon/characters/\$\{encodeURIComponent\(characterId\)\}/(memory/|soul/reflect|tom)' apps/web/src/lib/nexus/browser-client.ts)
cr=$(grep -cE "('/v1/daemon/memory/|\`/v1/daemon/memory/)" apps/web/src/lib/nexus/browser-client.ts)
printf 'route=%s page-lines=%s\n' \
  "$(git grep -c 'path="memory"' -- 'apps/web/src/App.tsx' | cut -d: -f2)" \
  "$(wc -l < apps/web/src/pages/memory-page.tsx)"
printf 'components=%s tests=%s components-tests=%s\n' "$comp" "$tst" "$((comp + tst))"
printf 'hooks read=%s mutation=%s hooks-total=%s\n' "$rd" "$mut" "$((rd + mut))"
printf 'client calls character=%s creator=%s client-calls-total=%s\n' "$ch" "$cr" "$((ch + cr))"
```

| Surface | Count | Reads memory data | Stage |
|---|---|---|---|
| Route `memory` in `App.tsx` → `MemoryPage` | 1 route, 70-line page | page-level `useActiveCreatorId` gate only | S4 |
| `components/memory/` | 5 source components, 2 tests, 7 files | 3 sections, each with loading / empty / error / populated states | S4 |
| `api/queries.ts` hooks | 4 reads (`usePendingReviews`, `usePendingReviewCount`, `useMemoryFragments`, `useSoulNarrative`) and 3 mutations (`useReviewMemory`, `useDeletePendingReview`, `useReflectSoulNarrative`), 7 in all | yes | S4 |
| `lib/nexus/browser-client.ts` call sites | 10 Character-scoped (`memory/*`, `soul/reflect`, `tom`) and 6 Creator-scoped, 16 in all | yes | S4 |

The web rail lock is pre-existing and out of scope. `apps/web/src/lib/app-registry.ts` declares the `memory` app with `lockReason: RAIL_LOCK_REASON.memory` (the D17 rail lock), and `apps/web/src/components/shell/app-shell.tsx` never mounts a locked app: on `main` already, navigating to `/memory` shows the lock toast and bounces to the first unlocked app of the entrance (`/works`). This plan did not add the lock and does not remove it. The S4 web check is therefore a component-level one: `MemoryPage` renders `PendingReviewsSection`, `FragmentsSection` and `SoulSection` with no placeholder, and it is not reached through the navigation rail.

The 16 client call sites cover 16 of the 17 route rows. The missing one is `POST /v1/daemon/memory/pending-review`: create is producer-only, so the SPA never issues it, and the map's 5 file hits on that row come from the shared path (the GET, count and delete calls live in the same file). The page renders three data sections plus one no-creator empty state; each section's failure mode today is `ErrorState` with a retry and each zero-row mode is `EmptyState`, which is why option 1 below cannot express a retirement.

### 6. CLI commands

```bash
for e in MemoryCommand CharacterMemoryCommand SoulCommand; do
  for f in apps/nexus42/src/commands/creator/memory.rs \
           apps/nexus42/src/commands/creator/character.rs \
           apps/nexus42/src/commands/creator/soul.rs; do
    n=$(awk "/^pub enum $e/,/^}/" "$f" | grep -cE '^    [A-Z][A-Za-z]+')
    if [ "$n" -gt 0 ]; then printf '%-24s %-16s subcommands=%s\n' "$e" "${f##*/}" "$n"; fi
  done
done
printf 'total=%s\n' "$(for e in MemoryCommand CharacterMemoryCommand SoulCommand; do
  for f in apps/nexus42/src/commands/creator/{memory,character,soul}.rs; do
    awk "/^pub enum $e/,/^}/" "$f" | grep -cE '^    [A-Z][A-Za-z]+'
  done
done | awk '{s+=$1} END {print s}')"
for e in MemoryCommand CharacterMemoryCommand SoulCommand; do
  printf '%-24s consumer-files=%s\n' "$e" \
    "$(git grep -lE "(^|[^A-Za-z])$e([^A-Za-z]|$)" -- 'apps/nexus42/src' | wc -l)"
done
```

| Family | Subcommands | Stage |
|---|---|---|
| `creator memory` | 12 — `list`, `create`, `show`, `edit`, `delete`, `review`, `fragments`, `pending-list`, `pending` (nested `count`), `pending-show`, `pending-dismiss`, `capture` | S4 (landed) |
| `creator character memory` | 7 — `capture`, `pending-list`, `pending-count`, `pending-dismiss`, `review`, `fragments`, `promote` | S4 (landed) |
| `creator soul` | 6 — `init`, `show`, `edit-personality`, `validate`, `push-personality`, `refresh-experience` | S4 (landed) |

The CLI does own memory: 25 subcommands across three enum blocks, plus the one nested `creator memory pending count`, and the three blocks cost two, one and two consumer files inside `apps/nexus42/src` — the family module that dispatches them, plus `creator/mod.rs` for two of the three. `creator/moment_directive.rs` matches the string only in a serialized `memory: None` field and owns no memory command. Every subcommand reaches the core directly and none calls `/v1/daemon`, which is why they share their writer's stage rather than the routes' stage.

## Retirement stages

The stages, ordered provider-ward first. S5 lands as two changes — `S5a` removes the code that names the tables, `S5b` drops them — because the drops are the only destructive change and may not share a commit with the code that proves them unnecessary. Each row names its files, an exit another reviewer can run, and the rollback that returns the tree to the previous stage.

| Stage | What moves | Files | Exit | Rollback |
|---|---|---|---|---|
| **S1 — record** | No runtime file. The inventory, the stage contract and the direction record land together. | `docs/specs/architecture/memory-retirement.md`, its row in `docs/specs/README.md`, `.agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md` | `git show --stat --format= <s1-commit>` lists exactly those three paths, and `git show --stat --format= <s1-commit> -- '*.rs' '*.ts' '*.tsx' '*.json' '*.yml'` prints nothing, where `<s1-commit>` is the commit that lands S1 and later review commits are not part of the check — a working-tree check is empty once committed, and a range pinned to a review point keeps drifting as the branch advances, so the check names the landing commit instead; `python3 tooling/check-docs-specs.py` exits 0; `mstar-harness lint .agents/adr/implemented/architecture/2026-12-14-memory-retirement-before-mindcore.md --type adr --profile mstar` exits 0 | Delete the two new files and revert the one index row in `docs/specs/README.md`; the README itself stays |
| **S3 — placeholder (skipped)** | Not implemented. MindCore was published on crates.io before this stage started, so the memory line entered S4 directly and Q1 (the placeholder status code) was retired unanswered. No placeholder handler, banner or status code exists. | none | none — `apps/nexus-service/src/memory.ts` holds no placeholder arm | not applicable |
| **S4 — creator memory as a port** | Turn `nexus-creator-memory` into a port whose implementation is the MindCore-backed adapter, migrate its five product dependents, retire the Creator-side DAOs the port no longer calls, so the routes answer through the port (`MindcoreMemoryPort`) and the page renders its normal sections; this is the entry stage, since S3 was skipped. No table drops. | `crates/nexus-creator-memory/`, the six dependents' call sites, `apps/nexus42/src/commands/creator/`, `crates/nexus-local-db/src/` (the Creator DAOs `memory_fragment.rs`, `pending_review.rs`, `soul_narrative.rs` and their callers), `apps/nexus-service/src/memory.ts`, `apps/web/src/pages/memory-page.tsx`, `apps/web/src/components/memory/` | `git grep -n 'nexus-creator-memory' -- '*Cargo.toml'` lists the five product dependents' manifest edges (`nexus-core`, `nexus-capability`, `nexus-core-node`, `nexus-execution`, `nexus42`; `nexus-memory-provider` was a sixth until S5a and `nexus-orchestration` has no edge), so the port keeps its import path; each dependent's tests pass; a `curl` gets a real memory body on one Creator-scoped and one Character-scoped route and the page renders its sections; gate A still returns 1 with all eight Creator and Character names nonzero, for mixed reasons — six keep the provider's legacy-bridge reads, the core adapter also touches two of those six with one statement each (the `SELECT` in `pending_review_refusal`, the `DELETE` in `invalidate_character_soul_narratives`), `character_soul_meta` keeps its DAO, and `soul_meta` is read only through the `creators.rs` retained-table loop, so no literal read is claimed for it. That is why no drop is in this stage | Revert the port, the dependents' call sites, the retired DAOs and the service/web change together; the tables are untouched, so the previous state is code-only |
| **S5a — core semantics** | Remove provider selection and the adapter from `nexus-core`, delete `nexus-memory-provider` with every manifest, workspace, lockfile, test and CI edge it still has, and remove the last runtime code that names a memory table (the provider's legacy bridge, the local-db binding-metadata SQL and the `creators.rs` retained-list entries). No table drops, and the ADR stayed `proposed/` until S5b. | `crates/nexus-core/src/memory_selection.rs`, `memory_binding.rs`, `service.rs`, `memory.rs`, `home.rs`, `crates/nexus-core/Cargo.toml` (the `nexus-memory-provider` dependency and the `"nexus-memory-provider/test-hooks"` feature), `crates/nexus-memory-provider/`, root `Cargo.toml` (the `crates/nexus-memory-provider` member), `apps/nexus42/Cargo.toml` (the dev-dependency and the `memory-remote` wiring), `apps/nexus42/tests/creator_memory_remote.rs` (the remaining local arm: the whole target), `apps/nexus42/src/commands/creator/memory.rs` (`migrate-legacy` and `provider`), `crates/nexus-local-db/src/actor_world_binding.rs` (the binding-metadata SQL) and `crates/nexus-local-db/src/creators.rs` (the retired names in `CREATOR_RETAINED_TABLES`, `soul_meta` included), `Cargo.lock`, `.github/workflows/ci.yml` (the `memory-remote` job and its remaining steps) | `git grep -n 'MemoryProviderSelection' -- 'crates/nexus-core/src'` returns nothing; `git grep -n 'nexus-memory-provider' -- '*Cargo.toml'` returns nothing, root `Cargo.toml` included; `cargo metadata --no-deps --format-version 1` lists neither deleted crate; **gate A exits 0** for all 20 names; `cargo check --workspace` and `cargo test -p nexus-local-db` pass; the ADR is still in `proposed/` | Restore the modules and the re-export, the crate and its root `Cargo.toml` membership, the `nexus-core/Cargo.toml` dependency and feature, the `nexus42` dependency edges, the removed test target and commands, the `actor_world_binding.rs` binding SQL, the `creators.rs` retained names, `Cargo.lock` and the CI selectors and steps; the database is untouched, so the previous state is code-only |
| **S5b — the drops** | Drop the ten retired tables in one change (the eight Creator and Character tables and the two binding-metadata tables), keep the ten MindCore shared tables that `mindcore-sqlite` reads and writes at runtime, migrate every schema assertion that names a dropped table, and promote the ADR. Gates A and B scan only this repository's `crates/` and `apps/`, so they cannot see dependency-crate SQL; their zero is meaningful for the ten retired names and would be a false reading for the shared ten. In order: (1) on entry run gate A, which must exit 0; (2) in the same change rewrite `migrations_apply.rs` and `versions_roundtrip.rs`; (3) run gate B, which must exit 0 — this post-rewrite run, not the pre-rewrite one, is the pre-drop check; (4) apply the migration; (5) re-run gate B as the exit. A restore-verified `state.db` backup is recorded before step 4. | a new append-only migration, `crates/nexus-local-db/tests/migrations_apply.rs` (its expected-table list drops the three Creator names it asserts today — `soul_meta`, `memory_pending_review`, `memory_fragments` — and gains absence assertions for the other nine retired names, while the ten shared tables stay asserted present), `crates/nexus-local-db/tests/versions_roundtrip.rs` (its two existence assertions), this page's database rows (the ten retired rows leave; the ten shared rows stay, marked kept), `.agents/adr/proposed/` → `.agents/adr/implemented/` | Step 1: gate A exits 0. Step 3: gate B exits 0 with the rewritten fixtures included. Step 5: gate B still exits 0, and `cargo test -p nexus-local-db --test migrations_apply` passes, asserting both directions — the ten shared tables exist and none of the ten retired names does. Then the ADR is in `implemented/` with `Proposal` rewritten as `Decision` | Restore the backup — the append-only migration has no down path — revert the migration and both assertion files together, restore the ten database rows this change removes from this page, and reverse the ADR move |

Stage 1 changes exactly this page, its index row and the ADR. No later stage may claim them, and the numbering is not a schedule.

Three facts fixed the order. `crates/nexus-core` opened `LocalMemoryProvider` from `pin_memory_provider` until S4 replaced that adapter, and the provider's own legacy bridge read six of the Creator and Character tables, so `nexus-memory-provider` could not leave before S4 and the drops could not land before S5a. The drops then followed the code by one change: gate A decides whether S5a is done, and gate B admits the migration step inside S5b — after S5b rewrote the two fixtures it scans, never before. The ADR stayed `proposed/` until S5b landed and moved to `implemented/` with it.

## Placeholder contract

While memory semantics live behind the port, the routes must answer something. This contract was written for S3 and was never implemented: S3 was skipped and Q1 retired, so the section is kept for reuse only. Three answers are viable and only one can be shipped; the contract fixes the shape, the UI consequence and the end condition, not the status code.

| Option | Answer | Wire shape | Web consequence | Cost |
|---|---|---|---|---|
| **1 — empty collection** | `200` with an empty list/array on every read route | The response schema unchanged; zero rows | Each section renders `EmptyState`, indistinguishable from a healthy pipeline that captured nothing | Hides the retirement completely; a consumer cannot tell a retired surface from an empty one, and the UI needs no change — which is the defect |
| **2 — explicit unavailable** *(recommended)* | Non-2xx on every memory route, with the service's existing `ApiErrorBody` envelope naming the missing provider | `{"success": false, "error": {"code": …, "message": …}}` via `HttpError` | One page-level unavailable banner; the three sections are not mounted | Every consumer must handle a non-2xx; the page needs one state and one branch |
| **3 — feature off** | The routes are unregistered and the SPA route is hidden or redirected | No route: the request falls through to the `route_not_migrated` `501` in `server.ts` | The navigation entry disappears; a direct URL gets a 404 from the router | Smallest code, largest client break: the client cannot distinguish "off" from "broken", and the entry lives outside the memory surface |

**Recommendation: option 2.** It is the only option whose answer cannot be read as "you have no memories yet". All four read hooks treat a successful empty page as data, so option 1 would render an empty pipeline for as long as the retirement lasts and would keep the routes looking owned after their semantics left. Option 3 removes the routes, which loses the 17 rows from the consumer map in one step and makes the first observable failure a router miss rather than a typed answer. Option 2 keeps every route registered and every row countable, so the map stays true and the S3 exit is a `curl` instead of a screenshot.

The status code was **Q1, now retired unanswered**. Both candidates were defensible and the owner never chose: `501` says the operation is not implemented and matches the service's existing `route_not_migrated` refusal and the `not_supported` class in `errors.ts`; `409` would say the request conflicts with the current state of the surface. This page records both, recommends option 2's shape, and fixes neither code. S3 was skipped and Q1 was closed with it; this section is kept for reuse only.

**End condition.** The placeholder is an interval, not a state, and in this plan the interval never ran: MindCore was published on crates.io before S3 started, so the memory line entered S4 directly and the routes went from `LocalMemoryProvider` to `MindcoreMemoryPort` with no unavailable answer in between. Had S3 run, the same change that binds the port to `nexus-creator-memory` would have restored the real answer in `apps/nexus-service/src/memory.ts` and the normal sections in `apps/web/src/pages/memory-page.tsx`. After S4 no route answers the placeholder, and an unavailable answer is a defect rather than a state.

Four consequences follow from option 2 and are part of the contract:

- **One state, not three.** The page mounts an unavailable banner in `memory-page.tsx` and skips `PendingReviewsSection`, `FragmentsSection` and `SoulSection`; the sections keep their own loading, error and empty states for the interval in which they still render, and S4 restores those states.
- **Auth and tier are unchanged.** Every row stays `tier2` with its principal check, so an unauthenticated caller still gets `401` before the placeholder answers, and no row's disposition leaves `keep` for the whole retirement.
- **The two binding-metadata tables are not part of the placeholder's end.** `remote_binding_memory_admissions` and `remote_binding_memory_objects` keep answering through S4 and retire in S5b with the eight Creator and Character tables, after their SQL and the provider records they reference are gone.
- **The CLI keeps its refusal path.** The 25 subcommands already render core refusals; the placeholder adds no CLI surface and no new subcommand.

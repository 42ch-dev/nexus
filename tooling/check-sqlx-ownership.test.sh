#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# check-sqlx-ownership.test.sh — fixture checks for the SQL ownership guard.
#
# Fixture mode scans a fixture tree mirroring crate paths; allowlist cases copy
# a fixture allowlist to a temp file and pass it via SQLX_OWNERSHIP_ALLOWLIST,
# so the tracked allowlist is never edited. The final positive control scans
# the real tree and checks the tracked snapshot.
#
# Usage (from repository root): bash tooling/check-sqlx-ownership.test.sh
# Exit codes: 0 — every fixture matched its expected result; 1 — mismatch.
# ---------------------------------------------------------------------------
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GUARD="$ROOT/tooling/check-sqlx-ownership.sh"
FIXTURES="$ROOT/tooling/fixtures/sqlx-ownership"
ALLOWLISTS="$FIXTURES/allowlists"
ALLOWLIST="$ROOT/tooling/sqlx-query-allowlist.tsv"
failures=0
tmp_allowlist="$(mktemp "${TMPDIR:-/tmp}/sqlx-ownership-allowlist.XXXXXX")"
trap 'rm -f "$tmp_allowlist"' EXIT

# expect <fixture> <exit> [required diagnostic text] [fixture allowlist]
expect() {
    local fixture="$1" want="$2" want_msg="${3:-}" allowlist="${4:-}" out got
    if [ -n "$allowlist" ]; then
        cp "$allowlist" "$tmp_allowlist"
        out="$(SQLX_OWNERSHIP_ALLOWLIST="$tmp_allowlist" bash "$GUARD" "$FIXTURES/$fixture" 2>&1)"
    else
        out="$(env -u SQLX_OWNERSHIP_ALLOWLIST bash "$GUARD" "$FIXTURES/$fixture" 2>&1)"
    fi
    got=$?
    if [ "$got" -ne "$want" ]; then
        printf 'FAIL %s: exit %s, want %s\n%s\n' "$fixture" "$got" "$want" "$out"
        failures=$((failures + 1))
        return
    fi
    if [ -n "$want_msg" ]; then
        case "$out" in
            *"$want_msg"*) ;;
            *)
                printf 'FAIL %s: missing diagnostic %s\n%s\n' "$fixture" "$want_msg" "$out"
                failures=$((failures + 1))
                return
                ;;
        esac
    fi
    printf 'ok   %s: exit %s\n' "$fixture" "$got"
}

# 1. Owner crate site needs no allowlist row.
expect allowed_local_db 0 "SQL ownership guard OK"
# 2. New plain and turbofish queries outside the owner fail and name the file.
expect disallowed_query 1 "FAILED: unmatched SQL site: crates/nexus-core/src/new_site.rs"
expect disallowed_query 1 "2 unmatched SQL site(s)"
# 3. New macro queries outside the owner fail and name the file.
expect disallowed_macro 1 "FAILED: unmatched SQL site: crates/nexus-core/src/new_macro.rs"
expect disallowed_macro 1 "2 unmatched SQL site(s)"
# 4. cfg(test) module, comments and string/raw-string literals are excluded.
expect exclusions 0 "SQL ownership guard OK"

# 5. Allowlist semantics via a temp allowlist copy.
expect allowlist_ok 0 "SQL ownership guard OK" "$ALLOWLISTS/matching.tsv"
expect allowlist_ok 1 "$tmp_allowlist:2: count mismatch for crates/nexus-core/src/site.rs run: observed 2, expected 1" "$ALLOWLISTS/count_mismatch.tsv"
expect allowlist_ok 1 "$tmp_allowlist:3: stale allowlist row (no matching SQL site): crates/nexus-core/src/gone.rs run" "$ALLOWLISTS/stale.tsv"
expect allowlist_ok 1 "$tmp_allowlist:3: duplicate allowlist row for crates/nexus-core/src/site.rs run" "$ALLOWLISTS/duplicate.tsv"

# 6. Positive control on the real tree.
out="$(bash "$GUARD" 2>&1)"
got=$?
case "$out" in
    *"SQL ownership guard OK"*)
        if [ "$got" -eq 0 ]; then
            printf 'ok   real tree: exit 0\n'
        else
            printf 'FAIL real tree: exit %s, want 0\n%s\n' "$got" "$out"
            failures=$((failures + 1))
        fi
        ;;
    *)
        printf 'FAIL real tree: missing OK summary\n%s\n' "$out"
        failures=$((failures + 1))
        ;;
esac

row_count="$(awk -F'\t' 'NF && $1 !~ /^#/' "$ALLOWLIST" | wc -l | tr -d ' ')"
if [ "$row_count" -ge 1 ]; then
    printf 'ok   tracked allowlist: %s row(s)\n' "$row_count"
else
    printf 'FAIL tracked allowlist: no data rows\n'
    failures=$((failures + 1))
fi

if awk -F'\t' '$1 ~ /^crates\/nexus-local-db\//' "$ALLOWLIST" | grep -q .; then
    printf 'FAIL tracked allowlist: owner crate rows are not allowed\n'
    failures=$((failures + 1))
else
    printf 'ok   tracked allowlist: no owner crate rows\n'
fi

if [ "$failures" -ne 0 ]; then
    printf '\n%s fixture check(s) FAILED\n' "$failures"
    exit 1
fi
echo "sqlx ownership fixture checks OK"

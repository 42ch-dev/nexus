#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# check-work-artifact-writes.test.sh — fixture checks for the Work artifact
# byte-write guard's `cfg` classification (I-000408).
#
# Each fixture is scanned through the guard's fixture mode. Only predicates
# that require `test` compilation cut a span (`cfg(test)`,
# `cfg(all(…, test))`; a trailing comma does not change them), and only for an
# item whose `{ … }` body is matchable (a `mod … { }` or a macro invocation,
# including `path::mac!`). `cfg(any(test, …))`, `cfg(not(test))`, a field
# annotation and an out-of-line `mod tests;` declaration stay scanned. Both
# body kinds close at the matching code brace from the per-file lexer — one-line
# bodies included, braces inside multi-line strings/comments ignored — and an
# unbalanced body fails closed with a named diagnostic. Every classification
# (gate, item kind, write count, symbol) reads the mask, so a gate or a
# `std::fs::write` inside a string or comment is not code. An opt-out row whose
# path matches no inventoried file fails the inventory scan with its allowlist
# line number (I-000411).
#
# Usage (from repository root): bash tooling/check-work-artifact-writes.test.sh
# Exit codes: 0 — every fixture matched its expected result; 1 — mismatch.
# ---------------------------------------------------------------------------
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GUARD="$ROOT/tooling/check-work-artifact-writes.sh"
FIXTURES="$ROOT/tooling/fixtures/work-artifact-write-cfg"
failures=0

# expect <fixture> <exit> [required diagnostic text]
expect() {
    local fixture="$1" want="$2" want_msg="${3:-}" out got
    out="$(bash "$GUARD" "$FIXTURES/$fixture" 2>&1)"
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

WRITE_MSG="work artifact direct write"
OPAQUE_MSG="test-gated attribute on an opaque body"
UNBALANCED_MSG="test-gated macro body is unbalanced"

expect cfg_test.rs 0
expect cfg_all_feature_test.rs 0
expect cfg_any_test_trailing_comma.rs 0
expect cfg_any_test_wasm.rs 1 "$WRITE_MSG"
expect cfg_not_test.rs 1 "$WRITE_MSG"
expect cfg_any_test_field.rs 1 "$WRITE_MSG"
expect mod_decl_no_span.rs 1 "$WRITE_MSG"
expect macro_path_attr.rs 0
expect macro_body_misindented.rs 0
expect macro_multiline_string_brace.rs 1 "direct write: macro_multiline_string_brace.rs production"
expect macro_multiline_string_brace.rs 1 "FAILED: 1 unexempted direct write(s)"
expect macro_raw_string_brace.rs 1 "direct write: macro_raw_string_brace.rs production"
expect macro_raw_string_brace.rs 1 "FAILED: 1 unexempted direct write(s)"
expect mod_body_one_line.rs 1 "direct write: mod_body_one_line.rs production"
expect mod_body_one_line.rs 1 "FAILED: 1 unexempted direct write(s)"
expect macro_body_one_line.rs 1 "direct write: macro_body_one_line.rs write_fixture"
expect macro_body_one_line.rs 1 "FAILED: 1 unexempted direct write(s)"
expect macro_body_unbalanced.rs 1 "$UNBALANCED_MSG"
expect mod_body_unbalanced.rs 1 "test-gated mod body is unbalanced"
expect gate_in_string.rs 1 "direct write: gate_in_string.rs production"
expect gate_in_string.rs 1 "FAILED: 1 unexempted direct write(s)"
expect gate_in_block_comment.rs 1 "direct write: gate_in_block_comment.rs production"
expect gate_in_block_comment.rs 1 "FAILED: 1 unexempted direct write(s)"
expect gate_in_raw_string.rs 1 "direct write: gate_in_raw_string.rs production"
expect gate_in_raw_string.rs 1 "FAILED: 1 unexempted direct write(s)"
expect opaque_macro_attr.rs 1 "$OPAQUE_MSG"
expect opaque_block_attr.rs 1 "$OPAQUE_MSG"

# I-000411: an opt-out row whose path matches no inventoried file must fail the
# inventory scan, naming its allowlist line and path. The scan reads a copied
# allowlist through WORK_ARTIFACT_WRITE_ALLOWLIST so the tracked file is untouched.
ALLOWLIST="$ROOT/tooling/work-artifact-write-allowlist.tsv"
STALE_PATH="crates/nexus-capability/src/builtins/nonexistent_fixture.rs"
tmp_allowlist="$(mktemp "${TMPDIR:-/tmp}/work-artifact-allowlist.XXXXXX")"
trap 'rm -f "$tmp_allowlist"' EXIT
stale_line=$(($(wc -l < "$ALLOWLIST") + 1))

# Positive control: the unmodified copy still scans clean.
cp "$ALLOWLIST" "$tmp_allowlist"
out="$(WORK_ARTIFACT_WRITE_ALLOWLIST="$tmp_allowlist" bash "$GUARD" 2>&1)"
case "$out" in
    *"Work artifact write guard OK"*) printf 'ok   stale opt-out: unmodified copy passes\n' ;;
    *)
        printf 'FAIL stale opt-out: unmodified copy\n%s\n' "$out"
        failures=$((failures + 1))
        ;;
esac

# Negative control: the stale row must fail with the row number and path.
{
    cat "$ALLOWLIST"
    printf '%s\t-\t0\tstale opt-out test row (I-000411)\n' "$STALE_PATH"
} > "$tmp_allowlist"
out="$(WORK_ARTIFACT_WRITE_ALLOWLIST="$tmp_allowlist" bash "$GUARD" 2>&1)"
got=$?
case "$out" in
    *"$tmp_allowlist:$stale_line: opt-out row matches no inventoried file: $STALE_PATH"*)
        if [ "$got" -eq 1 ]; then
            printf 'ok   stale opt-out: row %s %s fails the scan\n' "$stale_line" "$STALE_PATH"
        else
            printf 'FAIL stale opt-out: exit %s, want 1\n%s\n' "$got" "$out"
            failures=$((failures + 1))
        fi
        ;;
    *)
        printf 'FAIL stale opt-out: missing diagnostic for row %s %s\n%s\n' \
            "$stale_line" "$STALE_PATH" "$out"
        failures=$((failures + 1))
        ;;
esac

# Valid opt-out: an inventoried builtin that HAS a direct write and at least
# one exemption row. Every row for it is removed from the copy, so the file
# must violate; a single opt-out row then skips it and the scan passes. If the
# opt-out were printed but the file still scanned, that write would be an
# unexempted violation, so exit 0 pins the skip rather than the message.
VALID_OPT_OUT="$(awk -F'\t' '$1 != "" && $1 !~ /^#/ && $2 != "-" { print $1; exit }' "$ALLOWLIST")"
row_count="$(awk -F'\t' -v path="$VALID_OPT_OUT" '$1 == path' "$ALLOWLIST" | wc -l | tr -d ' ')"
if [ -z "$VALID_OPT_OUT" ] || [ "$row_count" -lt 1 ]; then
    printf 'FAIL valid opt-out: allowlist has no inventoried exemption row to exercise\n'
    failures=$((failures + 1))
else
    # Control: with that row stripped and no opt-out, the write must violate.
    awk -F'\t' -v skip="$VALID_OPT_OUT" '$1 != skip' "$ALLOWLIST" > "$tmp_allowlist"
    out="$(WORK_ARTIFACT_WRITE_ALLOWLIST="$tmp_allowlist" bash "$GUARD" 2>&1)"
    got=$?
    case "$out" in
        *"direct write: $VALID_OPT_OUT"*)
            if [ "$got" -eq 1 ]; then
                printf 'ok   valid opt-out: without the row %s is a violation\n' "$VALID_OPT_OUT"
            else
                printf 'FAIL valid opt-out: control exit %s, want 1\n%s\n' "$got" "$out"
                failures=$((failures + 1))
            fi
            ;;
        *)
            printf 'FAIL valid opt-out: control missing direct-write diagnostic for %s\n%s\n' \
                "$VALID_OPT_OUT" "$out"
            failures=$((failures + 1))
            ;;
    esac

    # The opt-out then skips that file, so the scan passes.
    {
        awk -F'\t' -v skip="$VALID_OPT_OUT" '$1 != skip' "$ALLOWLIST"
        printf '%s\t-\t0\tvalid opt-out test row (I-000411)\n' "$VALID_OPT_OUT"
    } > "$tmp_allowlist"
    out="$(WORK_ARTIFACT_WRITE_ALLOWLIST="$tmp_allowlist" bash "$GUARD" 2>&1)"
    got=$?
    case "$out" in
        *"opt-out (allowlist): $VALID_OPT_OUT"*)
            if [ "$got" -eq 0 ]; then
                printf 'ok   valid opt-out: %s is skipped and the scan passes\n' "$VALID_OPT_OUT"
            else
                printf 'FAIL valid opt-out: exit %s, want 0\n%s\n' "$got" "$out"
                failures=$((failures + 1))
            fi
            ;;
        *)
            printf 'FAIL valid opt-out: missing opt-out line for %s\n%s\n' "$VALID_OPT_OUT" "$out"
            failures=$((failures + 1))
            ;;
    esac
fi

if [ "$failures" -ne 0 ]; then
    echo "cfg fixture checks FAILED: $failures fixture(s) mismatched"
    exit 1
fi
echo "cfg fixture checks OK"

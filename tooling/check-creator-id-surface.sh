#!/usr/bin/env bash
# check-creator-id-surface.sh — creator-id rule ownership guard.
#
# `nexus-creator` owns creator-id generation and shape validation
# (crates/nexus-creator/src/lib.rs:10; entity-scope-model.md ownership table).
# This gate asserts, over tracked Rust sources:
#   1. exactly one definition of each helper, in
#      `crates/nexus-creator/src/local_identity.rs`, declared exactly `pub`;
#   2. the `ctr_local…` / `ctr_anon…` generators exist only in that owner —
#      an inline `format!("ctr_local{…}")` elsewhere is a second copy;
#   3. no file outside the owner combines `starts_with("ctr_")` with an
#      alphanumeric scan — that pair is the shape rule.
#
# `crates/nexus-cloud-sync/src/precheck.rs` checks only the `ctr_` prefix; that
# is the deliberately wider wire precheck, not this rule, so assertions 2 and 3
# do not match it.
#
# Two projections come from one lexer pass per file:
#   - declarations are counted on the projection that blanks comments AND
#     string/char contents, so a declaration-shaped comment or string neither
#     counts nor hides real code;
#   - copy detection uses a projection that blanks comments but KEEPS string
#     literals (the banned spelling lives inside a string), and tolerates
#     whitespace/newlines between `format!(` and the literal, so a
#     rustfmt-split copy is still caught while a comment that quotes the
#     spelling is not.
# The lexer is a fork of `tooling/check-kb-stub-surface.sh`'s; that script's
# fixtures remain the reference for the projection rules.
#
# The scan covers the tracked set (`git ls-files` under `crates/` and `apps/`);
# a tracked file that cannot be read aborts the run instead of being skipped.
#
# Usage (repository root):
#   bash tooling/check-creator-id-surface.sh
#   bash tooling/check-creator-id-surface.sh --selftest
#
# `SCAN_ROOT` overrides the tree under test (the self-test uses fixtures).
#
# Exit codes: 0 clean, 1 violation or self-test failure.
set -euo pipefail

SELF="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
ROOT="$(cd "$(dirname "$SELF")/.." && pwd)"
SCAN_ROOT="${SCAN_ROOT:-$ROOT}"

OWNER="crates/nexus-creator/src/local_identity.rs"
HELPERS=(generate_anonymous_id generate_local_id is_valid_creator_id)

fail() {
  echo "FAIL: $1"
  exit 1
}

# Emits `HELPER <name> <path> <line> <prefix>`, and `COPY <path>` / `PAIR <path>`
# for generation and shape-rule copies, from one lexer pass per file.
scan() {
  ( cd "$SCAN_ROOT" || exit 1
    if [ -e .git ]; then
      git ls-files -- 'crates/**/*.rs' 'apps/**/*.rs' > "$SCRATCH" || {
        echo "FAIL: git ls-files failed under $SCAN_ROOT" >&2
        exit 1
      }
    else
      find crates -type f -name '*.rs' > "$SCRATCH" || exit 1
      [ -d apps ] && find apps -type f -name '*.rs' >> "$SCRATCH"
    fi
    [ -s "$SCRATCH" ] || {
      echo "FAIL: no .rs files under crates/ or apps/ in $SCAN_ROOT" >&2
      exit 1
    }

    perl - "$SCRATCH" "${HELPERS[@]}" <<'PERL'
use strict;
use warnings;

# Non-code characters become spaces; newlines are kept so byte offsets and line
# numbers survive. With $keep_strings false, string and char contents are
# blanked too; with it true they are copied, which is how a copy hiding inside
# a string literal stays visible.
sub project_code {
  my ($src, $keep_strings) = @_;
  my $n = length $src;
  my $out = '';
  my $i = 0;
  while ($i < $n) {
    pos($src) = $i;
    if ($src =~ /\G([^\/"']+)/gc) {
      $out .= $1;
      $i = pos($src);
      next;
    }
    my $c = substr($src, $i, 1);
    my $two = substr($src, $i, 2);
    if ($two eq '//') {
      my $end = index($src, "\n", $i);
      $end = $n if $end < 0;
      $out .= ' ' x ($end - $i);
      $i = $end;
      next;
    }
    if ($two eq '/*') {
      my ($depth, $j) = (0, $i);
      while ($j < $n) {
        my $d = substr($src, $j, 2);
        if ($d eq '/*') { $depth++; $j += 2; next; }
        if ($d eq '*/') { $depth--; $j += 2; last if $depth == 0; next; }
        $j++;
      }
      my $chunk = substr($src, $i, $j - $i);
      $chunk =~ tr/\n/ /c;
      $out .= $chunk;
      $i = $j;
      next;
    }
    if ($c eq '"') {
      my $hashes = 0;
      $hashes++ while $i - $hashes - 1 >= 0 && substr($src, $i - $hashes - 1, 1) eq '#';
      my $raw = $i - $hashes - 1 >= 0 && substr($src, $i - $hashes - 1, 1) eq 'r';
      my $j = $i + 1;
      if ($raw) {
        my $term = '"' . ('#' x $hashes);
        my $k = index($src, $term, $j);
        $j = $k < 0 ? $n : $k + length($term);
      } else {
        while ($j < $n) {
          my $ch = substr($src, $j, 1);
          if ($ch eq '\\') { $j += 2; next; }
          $j++;
          last if $ch eq '"';
        }
        $j = $n if $j > $n;
      }
      my $chunk = substr($src, $i, $j - $i);
      if ($keep_strings) { $chunk =~ tr/\n/ /; } else { $chunk =~ tr/\n/ /c; }
      $out .= $chunk;
      $i = $j;
      next;
    }
    if ($c eq "'") {
      my $next = substr($src, $i + 1, 1);
      my $j;
      if ($next eq '\\') {
        my $k = index($src, "'", $i + 2);
        $j = $k < 0 ? $i + 1 : $k + 1;
      } elsif ($next ne '' && substr($src, $i + 2, 1) eq "'") {
        $j = $i + 3;
      }
      if (defined $j) {
        my $chunk = substr($src, $i, $j - $i);
        if ($keep_strings) { $chunk =~ tr/\n/ /; } else { $chunk =~ tr/\n/ /c; }
        $out .= $chunk;
        $i = $j;
        next;
      }
    }
    $out .= $c;
    $i++;
  }
  return $out;
}

my ($listfile, @names) = @ARGV;
open my $list, '<', $listfile or die "open $listfile: $!";
while (my $path = <$list>) {
  chomp $path;
  open my $fh, '<', $path or die "FAIL: cannot read $path: $!\n";
  my $src = '';
  while (1) {
    my $read = sysread $fh, my $buf, 1 << 16;
    die "FAIL: read failed for $path: $!\n" unless defined $read;
    last if $read == 0;
    $src .= $buf;
  }
  close $fh or die "FAIL: read failed for $path: $!\n";

  my $code = project_code($src);
  for my $name (@names) {
    my $decl = qr/\b((?:pub(?:\s*\([^)]*\))?\s+)?
                    (?:(?:async|unsafe|const|extern(?:\s+"[^"]*")?)\s+)*)
                 fn\s+(?:r\#)?\Q$name\E\s*[<(]/x;
    while ($code =~ /$decl/g) {
      my $line = 1 + (substr($src, 0, $-[0]) =~ tr/\n//);
      my $prefix = $1;
      $prefix =~ s/\s+/ /g;
      $prefix =~ s/^ //;
      $prefix =~ s/ $//;
      print "HELPER\t$name\t$path\t$line\t$prefix\n";
    }
  }

  my $copy_code = project_code($src, 1);
  if ($copy_code =~ /format!\s*\(\s*"ctr_(local|anon)\{/) {
    print "COPY\t$path\n";
  } elsif ($copy_code =~ /starts_with\s*\(\s*"ctr_"\s*\)/
    && $copy_code =~ /is_(?:ascii_)?alphanumeric/) {
    print "PAIR\t$path\n";
  }
}
PERL
  )
}

check() {
  local hits rows count name path line pre failed=0
  command -v perl >/dev/null 2>&1 || fail "perl is required for the code-state lexer"
  [ -d "$SCAN_ROOT/crates" ] || fail "no crates/ directory under $SCAN_ROOT"
  [ -f "$SCAN_ROOT/$OWNER" ] || fail "owner $OWNER is missing under $SCAN_ROOT"
  SCRATCH="$(mktemp "${TMPDIR:-/tmp}/creator-id-surface.XXXXXX")"
  trap 'rm -f "$SCRATCH"' EXIT
  hits="$(scan)" || { rm -f "$SCRATCH"; exit 1; }

  for name in "${HELPERS[@]}"; do
    rows="$(printf '%s\n' "$hits" | awk -F'\t' -v want="$name" '$1 == "HELPER" && $2 == want')"
    count="$(printf '%s\n' "$rows" | awk 'NF { n++ } END { print n + 0 }')"
    if [ "$count" -ne 1 ]; then
      echo "FAIL: expected exactly one definition of \`fn $name\`, found $count:"
      printf '%s\n' "$rows" | awk -F'\t' 'NF == 5 { printf "  %s:%s (prefix %s)\n", $3, $4, ($5 == "" ? "none" : $5) }'
      failed=1
      continue
    fi
    IFS=$'\t' read -r _ _ path line pre <<<"$rows"
    if [ "$path" != "$OWNER" ]; then
      echo "FAIL: \`fn $name\` belongs in $OWNER, found a definition at $path:$line"
      failed=1
    elif [ "$pre" != "pub" ]; then
      echo "FAIL: \`fn $name\` at $path:$line must be declared exactly \`pub\`; found '${pre:-none}'"
      failed=1
    else
      echo "OK: one \`pub fn $name\` in $OWNER"
    fi
  done

  rows="$(printf '%s\n' "$hits" | awk -F'\t' '$1 == "COPY" || $1 == "PAIR" { print $2 }' | sort -u)"
  if [ -n "$rows" ]; then
    for path in $rows; do
      [ "$path" = "$OWNER" ] && continue
      echo "FAIL: creator-id rule is duplicated outside $OWNER: $path"
      failed=1
    done
  fi
  [ "$failed" -eq 0 ] && echo "OK: no creator-id generation or shape rule outside $OWNER"

  rm -f "$SCRATCH"
  [ "$failed" -eq 0 ] || exit 1
  echo "PASS: creator-id rule is owned by $OWNER"
}

# --- self-test ------------------------------------------------------------
make_valid_fixture() {
  local dir="$1"
  mkdir -p "$dir/crates/nexus-creator/src" "$dir/crates/consumer/src"
  cat > "$dir/$OWNER" <<'RS'
pub fn generate_anonymous_id() -> String {
    format!("ctr_anon{random}")
}

pub fn generate_local_id() -> String {
    format!("ctr_local{random}")
}

pub fn is_valid_creator_id(s: &str) -> bool {
    s.starts_with("ctr_") && s.len() > 4 && s[4..].chars().all(|c| c.is_ascii_alphanumeric())
}
RS
  cat > "$dir/crates/consumer/src/lib.rs" <<'RS'
pub fn mints(creator_id: &str) -> bool {
    creator_id.starts_with("ctr_")
}
RS
}

selftest() {
  local work case_dir out status failures=0
  work="$(mktemp -d)"
  trap 'rm -rf "${work:-}"' EXIT

  expect() {
    local label="$1" want_exit="$2" want_text="$3" dir="$work/$1" summary
    shift 3
    status=0
    out="$(SCAN_ROOT="$dir" bash "$SELF" 2>&1)" || status=$?
    if [ "$status" -ne "$want_exit" ]; then
      echo "FAIL: self-test '$label' exited $status, expected $want_exit"
      echo "$out" | sed 's/^/  /'
      failures=$((failures + 1))
    elif [ -n "$want_text" ] && ! printf '%s' "$out" | grep -qF -- "$want_text"; then
      echo "FAIL: self-test '$label' did not report '$want_text'"
      echo "$out" | sed 's/^/  /'
      failures=$((failures + 1))
    else
      summary="$(printf '%s\n' "$out" | awk '/^FAIL/ { print; exit }')"
      echo "OK: self-test '$label' -> ${summary:-accepted}"
    fi
  }

  for case_dir in valid missing duplicate inline mention; do
    make_valid_fixture "$work/$case_dir"
  done

  sed '/^pub fn generate_local_id/,/^}/d' \
    "$work/missing/$OWNER" > "$work/missing/$OWNER.tmp"
  mv "$work/missing/$OWNER.tmp" "$work/missing/$OWNER"

  cat > "$work/duplicate/crates/consumer/src/extra.rs" <<'RS'
pub fn is_valid_creator_id(s: &str) -> bool {
    s.starts_with("ctr_") && s.len() > 4
}
RS

  # rustfmt splits the macro arguments across lines; the copy must still match.
  cat > "$work/inline/crates/consumer/src/extra.rs" <<'RS'
pub fn mint() -> String {
    format!(
        "ctr_local{random}"
    )
}
RS

  # A comment quoting the banned spelling is documentation, not a copy.
  cat > "$work/mention/crates/consumer/src/extra.rs" <<'RS'
// Mirrors format!("ctr_local{random}") in the owner; this mention is not a copy.
pub fn note() {}
RS

  expect valid 0 "PASS: creator-id rule is owned"
  expect missing 1 "found 0"
  expect duplicate 1 "found 2"
  expect inline 1 "duplicated outside"
  expect mention 0 "PASS: creator-id rule is owned"

  if [ "$failures" -ne 0 ]; then
    echo "FAIL: $failures self-test case(s) failed"
    exit 1
  fi
  echo "PASS: self-test — clean tree and comment mention accepted; missing, duplicate and rustfmt-split inline copy rejected"
}

case "${1:-}" in
  "") check ;;
  --selftest) selftest ;;
  *) fail "unknown argument '$1' (expected none or --selftest)" ;;
esac
